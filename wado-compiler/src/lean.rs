//! Monomorphized TIR as Lean 4, for `wado lean`.
//!
//! Each Wado function becomes a `def` in the monad `Wado.M` of
//! `lean/Wado/Prelude.lean`, which holds what an operation means where Lean's
//! own does not say it. A body keeps its shape: a `let mut` stays one and a
//! call is a bind. A loop is `Wado.loop`, a recursion on the fuel the caller
//! gives over the locals its body writes, so a proof about it is an induction.
//! The body is a `def` of its own, `{function}$loop_{n}`, so a proof can state
//! one pass.
//! The translation takes a subset of Wado and names what it refuses.
//!
//! A reference is translated as the value it refers to, which is sound only
//! while nothing reaches the place by another path. A `&mut T` parameter is
//! passed in and handed back: the function returns its result and the final
//! value of each, and the caller writes those back to the places it lent. A
//! referent mutated in place is read when the call runs, after the other
//! arguments, as the callee would see it. Refused are a call that lends one
//! place twice, or lends a place it also reads; one that copies a referent
//! replaced on assignment while another argument writes it; one whose later
//! argument writes the place holding a referent mutated in place, or a place an
//! earlier argument computed a `&` to; a local that is bound to, or has stored
//! in it, a `&` to a place the body writes after it; a `&mut` stored anywhere
//! but a parameter; and a `Shared<T>` of anything but a scalar. A local the
//! compiler binds to a `&mut` of a field path stands for that path
//! ([`LentPlaces`]). A cell of a scalar is an index into `Mem.cells`, so every
//! copy reads and writes one entry.

use std::cell::RefCell;
use std::fmt::{self, Write as _};

use crate::compiler_item::CompilerItem;
use crate::divergence::tir_breaks_to;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{
    FunctionId, TestExpectation, disambiguated_name, global_init_function, is_compiler_minted,
    lean_loop_body, minted_name, test_expectation,
};
use crate::optimize::sroa_variant_return::is_gc_ref;
use crate::prelower_reach::function_key;
use crate::primitive::PrimitiveType;
use crate::tir::{
    FunctionKind, FunctionRef, GlobalInit, ResolvedType, TirBinaryOp, TirBlock, TirExpr,
    TirExprKind, TirFunction, TirGlobal, TirLiteralPattern, TirMatchArm, TirPattern, TirStmt,
    TirStmtKind, TirStruct, TirUnaryOp, TypeId,
};
use crate::tir_place::{Step, local_index, step};
use crate::tir_visitor::{
    TirMutVisitor, TirRefVisitor, mentioned_locals, mentioned_locals_in_block,
};
use crate::type_table::TypeTable;

/// Why a function could not be translated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanError {
    /// The function whose body holds what the translation refuses.
    pub function: String,
    pub message: String,
}

impl fmt::Display for LeanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot translate `{}` to Lean: {}",
            self.function, self.message
        )
    }
}

/// Every function a translation refused, each for its first refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanErrors(pub Vec<LeanError>);

impl fmt::Display for LeanErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lines: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        write!(f, "{}", lines.join("\n"))
    }
}

/// `roots`, functions of the entry module, and every function and global they
/// read, as one Lean file. A definition precedes its users. Where `tests`,
/// the entry module's test blocks are roots too, each with a `#guard` that it
/// ends as the block requires; a `#[TODO]` one requires nothing, so it is left
/// out.
pub fn translate(flat: &FlatPackage, roots: &[String], tests: bool) -> Result<String, LeanErrors> {
    let type_table = flat.type_table.borrow();
    let rewritten: Vec<TirFunction> = flat
        .functions
        .iter()
        .map(|f| {
            let mut func = f.borrow().clone();
            LentPlaces::default().walk_function(&mut func);
            func
        })
        .collect();
    let functions: IndexMap<FunctionId, &TirFunction> =
        rewritten.iter().map(|f| (function_key(f), f)).collect();
    let modules = functions
        .keys()
        .map(|key| &key.module_source)
        .chain(flat.structs.iter().map(|s| &s.module_source))
        .chain(flat.enums.iter().map(|e| &e.module_source))
        .chain(flat.variants.iter().map(|v| &v.module_source))
        .chain(flat.globals.iter().map(|g| &g.module_source));
    for module in modules {
        let path = module.to_string();
        if path.contains(['«', '»']) {
            return Err(LeanErrors(vec![LeanError {
                function: path,
                message: "Lean cannot name what a module whose path holds `«` or `»` declares"
                    .to_string(),
            }]));
        }
    }
    let mut tr = Translator {
        tt: &type_table,
        flat,
        functions: &functions,
        entry: &flat.entry_module_source,
        done: IndexSet::default(),
        visiting: IndexSet::default(),
        types: IndexSet::default(),
        declaring: IndexSet::default(),
        touching_memory: IndexSet::default(),
        param_writes: RefCell::default(),
        defs: String::new(),
        type_defs: String::new(),
        initializers: Vec::new(),
        refused: Vec::new(),
    };
    for root in roots {
        let key = FunctionId::from_module_source(&flat.entry_module_source, root);
        if !functions.contains_key(&key) {
            tr.refused.push(LeanError {
                function: root.clone(),
                message: "the entry module has no such function".to_string(),
            });
            continue;
        }
        tr.function(&key);
    }
    let test_blocks: Vec<(&FunctionId, &'static str)> = functions
        .keys()
        .filter(|key| tests && key.module_source == flat.entry_module_source)
        .filter_map(|key| match test_expectation(&key.name)? {
            TestExpectation::Pass => Some((key, "passes")),
            TestExpectation::Trap => Some((key, "traps")),
            TestExpectation::Todo => None,
        })
        .collect();
    if tests && roots.is_empty() && test_blocks.is_empty() {
        tr.refused.push(LeanError {
            function: flat.entry_module_source.to_string(),
            message: "the entry module has no test block to check".to_string(),
        });
    }
    for (key, _) in &test_blocks {
        tr.function(key);
    }
    if !tr.refused.is_empty() {
        return Err(LeanErrors(tr.refused));
    }
    // A translation binds what a call hands back whether the caller reads it
    // or not. Each loop or `match` nests a `do` block, and elaborating one
    // costs some 25 levels of Lean's recursion depth, whose default of 512
    // stops near 20 nested loops; the source's nesting, which compiled,
    // bounds this depth, so the limit is only raised.
    let mut out = String::from(
        "-- Generated by `wado lean`. Do not edit.\nimport Wado.Prelude\nimport Wado.StepAttr\n\nset_option linter.unusedVariables false\nset_option maxRecDepth 65536\n\n",
    );
    // A Wado name may be one Lean declares at its root (`id`); inside a
    // namespace the definition shadows it rather than clashing.
    out.push_str("namespace Translated\n\n");
    out.push_str(&tr.type_defs);
    out.push_str(&tr.defs);
    out.push_str(
        "/-- Runs the initializers Wasm runs before an export: those of the globals\n\
         the translated functions reach. -/\ndef init : Wado.M Unit := do\n",
    );
    for statement in &tr.initializers {
        writeln!(out, "  {statement}").unwrap();
    }
    out.push_str("  return ()\n\n");
    for (key, outcome) in &test_blocks {
        writeln!(out, "#guard Wado.{outcome} (init *> {})", tr.lean_name(key)).unwrap();
    }
    if !test_blocks.is_empty() {
        out.push('\n');
    }
    out.push_str("end Translated\n");
    Ok(out)
}

struct Translator<'a> {
    tt: &'a TypeTable,
    flat: &'a FlatPackage,
    functions: &'a IndexMap<FunctionId, &'a TirFunction>,
    entry: &'a ModuleSource,
    /// Functions and globals already written out.
    done: IndexSet<FunctionId>,
    /// Functions being translated, to refuse recursion.
    visiting: IndexSet<FunctionId>,
    /// Structs, variants and enums already declared.
    types: IndexSet<TypeId>,
    /// Types being declared, to refuse one that holds itself.
    declaring: IndexSet<TypeId>,
    /// Translated functions that reach `Mem`: linear memory or a mutable
    /// global.
    touching_memory: IndexSet<FunctionId>,
    /// [`Translator::param_writes`], for each function asked.
    param_writes: RefCell<IndexMap<FunctionId, Vec<(usize, Vec<u32>)>>>,
    defs: String,
    type_defs: String,
    /// The statements of `init`: one per deferred initializer reached.
    initializers: Vec<String>,
    refused: Vec<LeanError>,
}

impl<'a> Translator<'a> {
    fn lean_name(&self, key: &FunctionId) -> String {
        ident(&self.unquoted_name(key))
    }

    /// [`Translator::lean_name`] before [`ident`] quotes it.
    fn unquoted_name(&self, key: &FunctionId) -> String {
        if &key.module_source == self.entry {
            key.name.clone()
        } else {
            key.to_string()
        }
    }

    fn lookup(&self, key: &FunctionId) -> Result<&'a TirFunction, LeanError> {
        self.functions.get(key).copied().ok_or_else(|| LeanError {
            function: key.to_string(),
            message: "the function is not in the monomorphized program".to_string(),
        })
    }

    /// Translate the function `key` names, after what it reads. A refusal is
    /// recorded, and its callers are translated on, so one run names every
    /// function the translation refuses.
    fn function(&mut self, key: &FunctionId) {
        if self.visiting.contains(key) {
            self.refused.push(LeanError {
                function: key.to_string(),
                message: "it calls itself, and recursion is not translated yet".to_string(),
            });
            return;
        }
        if !self.done.insert(key.clone()) {
            return;
        }
        let text = self.lookup(key).and_then(|func| {
            self.visiting.insert(key.clone());
            let base = self.unquoted_name(key);
            let text = FunctionWriter::new(self, func, key.to_string(), base).write();
            self.visiting.swap_remove(key);
            text
        });
        match text {
            Ok(text) => self.defs.push_str(&text),
            Err(error) => self.refused.push(error),
        }
    }

    fn declared_global(&self, module: &ModuleSource, name: &str) -> &'a TirGlobal {
        self.flat
            .globals
            .iter()
            .find(|g| &g.module_source == module && g.name == name)
            .expect("a global a body reaches is declared")
    }

    /// The Lean type of the mutable global `name` of `module`, which `function`
    /// reads or writes.
    fn mutable_global_type(
        &mut self,
        module: &ModuleSource,
        name: &str,
        function: &str,
    ) -> Result<String, LeanError> {
        let global = self.declared_global(module, name);
        if !self.tt.is_integer(global.ty) {
            return Err(self.untranslated("a mutable global of", global.ty, function));
        }
        self.ty(global.ty, function)
    }

    /// Translate the global `name` of `module`, and answer how to read it and
    /// whether it is mutable. An immutable global holds what its initializer
    /// computes, so it is that computation: Lean runs it at each read, and
    /// gets the same value where it reaches no linear memory. One that does
    /// is refused. A mutable one is that computation until it is first
    /// written; `Mem` holds what it holds after.
    fn global(
        &mut self,
        module: &ModuleSource,
        name: &str,
        reader: &str,
    ) -> Result<(String, bool), LeanError> {
        let key = FunctionId::from_module_source(module, name);
        let lean = self.lean_name(&key);
        let global = self.declared_global(module, name);
        let mutable = global.wado_mutable;
        let read = if mutable {
            format!("(Wado.global_get {} {lean})", global_key(module, name))
        } else {
            lean.clone()
        };
        if self.done.contains(&key) {
            return Ok((read, mutable));
        }
        let ty = if mutable {
            self.mutable_global_type(module, name, reader)?
        } else {
            self.ty(global.ty, reader)?
        };
        let (body, touches_memory, deferred) = match &global.init {
            GlobalInit::Direct(value) => {
                let base = self.unquoted_name(&key);
                let mut w = FunctionWriter::bare(self, reader.to_string(), base);
                let value = w.expr(value)?;
                let (touches_memory, lifted) = (w.touches_memory, w.lifted);
                self.defs.push_str(&lifted);
                (format!("do return {value}"), touches_memory, false)
            }
            GlobalInit::Deferred(_) => {
                let init = FunctionId::from_module_source(module, &global_init_function(name));
                self.function(&init);
                let touches_memory = self.touching_memory.contains(&init);
                (self.lean_name(&init), touches_memory, true)
            }
        };
        if touches_memory {
            return Err(LeanError {
                function: reader.to_string(),
                message: format!(
                    "it reaches `{name}`, whose initializer reaches linear memory or a mutable \
                     global, and only one that reaches neither is translated"
                ),
            });
        }
        writeln!(self.defs, "def {lean} : Wado.M {ty} := {body}\n").unwrap();
        // Wasm runs a deferred initializer before the entry point, where a
        // trap in it stops the call whether or not the call reads the global.
        // A direct one is a constant.
        if deferred {
            self.initializers.push(if mutable {
                format!(
                    "Wado.global_set (α := {ty}) {} (← {lean})",
                    global_key(module, name)
                )
            } else {
                format!("let _ ← {lean}")
            });
        }
        self.done.insert(key);
        Ok((read, mutable))
    }

    /// The parameters a call to `func` writes: those it takes `&mut`. A `&mut`
    /// handed to a `&` parameter, or to a builtin's type parameter
    /// (`is_moved(r)`), is read.
    fn mut_params(&self, func: &FunctionRef) -> Result<IndexSet<usize>, LeanError> {
        if func.intrinsic().is_some() {
            return Ok(self
                .flat
                .builtin_declarations
                .get(func)
                .unwrap_or_else(|| panic!("`{}` is declared", func.name))
                .mut_params
                .clone());
        }
        let key = FunctionId::from_module_source(&func.module_source, &func.name);
        Ok(self
            .lookup(&key)?
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(self.tt.get(p.type_id), ResolvedType::MutRef(_)))
            .map(|(i, _)| i)
            .collect())
    }

    /// The places a call to `func` writes, each as the argument it is lent and
    /// the field path from there: a builtin's `&mut` parameters whole, and the
    /// paths a function's body writes under its own. A function on a cycle of
    /// calls reads as writing its `&mut` parameters whole while it is asked.
    fn param_writes(&self, func: &FunctionRef) -> Result<Vec<(usize, Vec<u32>)>, LeanError> {
        let whole = |params: IndexSet<usize>| params.into_iter().map(|i| (i, Vec::new())).collect();
        if func.intrinsic().is_some() {
            return Ok(whole(self.mut_params(func)?));
        }
        let key = FunctionId::from_module_source(&func.module_source, &func.name);
        if let Some(writes) = self.param_writes.borrow().get(&key) {
            return Ok(writes.clone());
        }
        let callee = self.lookup(&key)?;
        self.param_writes
            .borrow_mut()
            .insert(key.clone(), whole(self.mut_params(func)?));
        let Some(body) = &callee.body else {
            return Ok(whole(self.mut_params(func)?));
        };
        let mut events = Events::summarizing(self);
        events.visit_block(body);
        let writes: Vec<(usize, Vec<u32>)> = callee
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(self.tt.get(p.type_id), ResolvedType::MutRef(_)))
            .flat_map(|(i, p)| {
                events
                    .writes
                    .iter()
                    .filter(move |(_, (root, _))| *root == p.local_index)
                    .map(move |(_, (_, fields))| (i, fields.clone()))
            })
            .collect();
        self.param_writes.borrow_mut().insert(key, writes.clone());
        Ok(writes)
    }

    fn untranslated(&self, what: &str, id: TypeId, function: &str) -> LeanError {
        LeanError {
            function: function.to_string(),
            message: format!("{what} `{}` is not translated yet", self.tt.name(id)),
        }
    }

    fn ty(&mut self, id: TypeId, function: &str) -> Result<String, LeanError> {
        let refuse = |what: &str| self.untranslated(what, id, function);
        match self.tt.get(id) {
            ResolvedType::Primitive(p) => primitive(*p)
                .map(str::to_string)
                .ok_or_else(|| refuse("the type")),
            ResolvedType::Unit | ResolvedType::Never => Ok("Unit".to_string()),
            ResolvedType::Ref(inner) => self.ty(*inner, function),
            ResolvedType::MutRef(_) => Err(LeanError {
                function: function.to_string(),
                message: format!(
                    "`{}` is held where it may alias, and only a parameter may hold one",
                    self.tt.name(id)
                ),
            }),
            ResolvedType::BuiltinArray(elem) => {
                Ok(format!("(Array {})", self.slot(*elem, function)?))
            }
            ResolvedType::Tuple(elems) => {
                let elems = elems.clone();
                let mut parts = Vec::new();
                for elem in elems {
                    parts.push(self.ty(elem, function)?);
                }
                Ok(match parts.len() {
                    0 => "Unit".to_string(),
                    _ => format!("({})", parts.join(" × ")),
                })
            }
            ResolvedType::Struct { .. } if let Some(held) = self.tt.cell_value(id) => {
                if !self.is_cell_value(held) {
                    return Err(self.untranslated("a `Shared` of", held, function));
                }
                Ok(format!("(Wado.Shared {})", self.ty(held, function)?))
            }
            ResolvedType::Struct { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Enum { .. } => {
                let name = ident(&self.tt.mangle_type_arg_for_generic(id));
                if !self.types.contains(&id) {
                    if !self.declaring.insert(id) {
                        return Err(self.untranslated(
                            "the type holds itself, and a recursive type",
                            id,
                            function,
                        ));
                    }
                    let text = self.type_decl(id, &name, function);
                    self.declaring.swap_remove(&id);
                    let text = text?;
                    writeln!(self.type_defs, "{text}  deriving Inhabited, BEq\n").unwrap();
                    self.types.insert(id);
                }
                Ok(name)
            }
            _ => Err(refuse("the type")),
        }
    }

    /// Whether `Mem.cells` holds a value of `held`: an integer, a `char` or a
    /// `bool`, each one integer.
    fn is_cell_value(&self, held: TypeId) -> bool {
        is_integer(self.tt, held) || held == TypeTable::CHAR || held == TypeTable::BOOL
    }

    /// What an array slot of `elem` holds. Wasm's `array.new_default` leaves a
    /// slot of a GC reference null, so that slot is an `Option`, and reading
    /// one never written traps.
    fn slot(&mut self, elem: TypeId, function: &str) -> Result<String, LeanError> {
        let ty = self.ty(elem, function)?;
        Ok(if is_gc_ref(elem, self.tt) {
            format!("(Option {ty})")
        } else {
            ty
        })
    }

    fn is_affine_struct(&self, id: TypeId) -> bool {
        matches!(
            self.tt.get(id),
            ResolvedType::Struct { def, .. } if def.decl().is_some_and(|d| self.tt.is_affine_decl(d))
        )
    }

    /// Whether a value of `id` holds a `&` to a place of a type mutated in
    /// place, as `Slice<T>` holds its array: Lean holds the value that place
    /// had when the reference was made.
    fn holds_shared_reference(&self, id: TypeId) -> bool {
        let mut seen = IndexSet::default();
        self.holds_shared_reference_in(id, &mut seen)
    }

    fn holds_shared_reference_in(&self, id: TypeId, seen: &mut IndexSet<TypeId>) -> bool {
        if !seen.insert(id) {
            return false;
        }
        match self.tt.get(id) {
            ResolvedType::Ref(referent) => {
                !self.tt.may_replace_on_assign(*referent)
                    || self.holds_shared_reference_in(*referent, seen)
            }
            ResolvedType::BuiltinArray(elem) => self.holds_shared_reference_in(*elem, seen),
            ResolvedType::Tuple(elems) => elems
                .clone()
                .into_iter()
                .any(|elem| self.holds_shared_reference_in(elem, seen)),
            ResolvedType::Struct { def, type_args } => self
                .flat
                .structs
                .iter()
                .find(|s| s.represents(*def, type_args))
                .is_some_and(|decl| {
                    decl.fields
                        .iter()
                        .any(|field| self.holds_shared_reference_in(field.type_id, seen))
                }),
            ResolvedType::Variant { def, type_args } => self
                .tt
                .variant_instance_payloads(*def, type_args)
                .is_some_and(|payloads| {
                    payloads
                        .into_iter()
                        .any(|payload| self.holds_shared_reference_in(payload, seen))
                }),
            _ => false,
        }
    }

    /// The Lean declaration of the struct, variant or enum `id`, named `name`.
    fn type_decl(&mut self, id: TypeId, name: &str, function: &str) -> Result<String, LeanError> {
        let refuse = |what: &str| self.untranslated(what, id, function);
        let mut text = String::new();
        match self.tt.get(id) {
            ResolvedType::Struct { def, type_args } => {
                let (def, type_args) = (*def, type_args.clone());
                let decl: &TirStruct = self
                    .flat
                    .structs
                    .iter()
                    .find(|s| s.represents(def, &type_args))
                    .ok_or_else(|| refuse("the struct"))?;
                writeln!(text, "structure {name} where").unwrap();
                for field in &decl.fields {
                    let field_ty = self.ty(field.type_id, function)?;
                    writeln!(text, "  {} : {field_ty}", ident(&field.name)).unwrap();
                }
                // Wasm empties a slot moved out of to null, which
                // `builtin::is_moved` tests.
                if self.is_affine_struct(id) {
                    writeln!(text, "  {MOVED} : Bool := false").unwrap();
                }
            }
            ResolvedType::Variant { def, type_args } => {
                let names: Vec<String> = self
                    .tt
                    .variant_template_cases(*def)
                    .ok_or_else(|| refuse("the variant"))?
                    .iter()
                    .map(|(case, _, _)| case.clone())
                    .collect();
                let payloads = self
                    .tt
                    .variant_instance_payloads(*def, type_args)
                    .expect("a variant with cases has payloads");
                writeln!(text, "inductive {name} where").unwrap();
                for (case, payload) in names.iter().zip(payloads) {
                    if payload == TypeTable::UNIT {
                        writeln!(text, "  | {}", ident(case)).unwrap();
                    } else {
                        let payload = self.ty(payload, function)?;
                        writeln!(text, "  | {} (payload : {payload})", ident(case)).unwrap();
                    }
                }
            }
            ResolvedType::Enum { def } => {
                let decl = self
                    .flat
                    .enums
                    .iter()
                    .find(|e| e.def == *def)
                    .ok_or_else(|| refuse("the enum"))?;
                writeln!(text, "inductive {name} where").unwrap();
                for case in &decl.cases {
                    writeln!(text, "  | {}", ident(&case.name)).unwrap();
                }
            }
            _ => unreachable!("`ty` declares only structs, variants and enums"),
        }
        Ok(text)
    }

    /// The type of a parameter as Lean holds it, and whether it is lent `&mut`.
    fn param_ty(&mut self, id: TypeId, function: &str) -> Result<(String, bool), LeanError> {
        match self.tt.get(id) {
            ResolvedType::MutRef(inner) => Ok((self.ty(*inner, function)?, true)),
            _ => Ok((self.ty(id, function)?, false)),
        }
    }
}

fn primitive(p: PrimitiveType) -> Option<&'static str> {
    Some(match p {
        PrimitiveType::I8 => "Int8",
        PrimitiveType::I16 => "Int16",
        PrimitiveType::I32 => "Int32",
        PrimitiveType::I64 => "Int64",
        PrimitiveType::U8 => "UInt8",
        PrimitiveType::U16 => "UInt16",
        PrimitiveType::U32 => "UInt32",
        PrimitiveType::U64 => "UInt64",
        PrimitiveType::Bool => "Bool",
        PrimitiveType::V128 => "Wado.V128",
        // A `char` is its scalar value; every value it holds is one.
        PrimitiveType::Char => "UInt32",
        PrimitiveType::F32 | PrimitiveType::F64 | PrimitiveType::F16 | PrimitiveType::Bf16 => {
            return None;
        }
    })
}

/// The 128-bit integer `bits` as the `{ low, high }` struct `core:prelude`
/// declares `item` as, whose `high` half is signed for `i128`.
fn wide_int_constant(item: CompilerItem, bits: u128, lean: &str) -> String {
    let low = bits as u64;
    let high = (bits >> 64) as u64;
    let high = match item {
        CompilerItem::I128 => format!("({} : Int64)", high.cast_signed()),
        CompilerItem::U128 => format!("({high} : UInt64)"),
        _ => unreachable!("`wide_int_item` names only i128 and u128"),
    };
    format!("({{ low := ({low} : UInt64), high := {high} }} : {lean})")
}

fn is_integer(tt: &TypeTable, id: TypeId) -> bool {
    matches!(tt.get(id), ResolvedType::Primitive(p) if p.int_range().is_some())
}

/// The words Lean's parser reads as tokens, one per line, which a Wado name may
/// still be. `lean/ReservedWords.lean` writes them.
const LEAN_RESERVED_WORDS: &str = include_str!("lean_reserved_words.txt");

/// The `core:builtin` functions `Wado.Builtin` defines, in its order. A test
/// holds this to `lean/Wado/Prelude.lean`.
pub const PRELUDE_BUILTINS: &[Intrinsic] = &[
    Intrinsic::ArrayGetValue,
    Intrinsic::ArrayGetRef,
    Intrinsic::ArrayLen,
    Intrinsic::ArrayNew,
    Intrinsic::ArraySet,
    Intrinsic::ArrayFill,
    Intrinsic::ArrayCopy,
    Intrinsic::ArrayMove,
    Intrinsic::Select,
    Intrinsic::ColdPath,
    Intrinsic::I32AsChar,
    Intrinsic::SizeOf,
    Intrinsic::Realloc,
    Intrinsic::HeapBase,
    Intrinsic::MemorySize,
    Intrinsic::MemoryGrow,
    Intrinsic::Load,
    Intrinsic::Store,
    Intrinsic::I32Load,
    Intrinsic::I32Store,
    Intrinsic::I64Load,
    Intrinsic::I32Load8U,
    Intrinsic::I64Store,
    Intrinsic::I32Store8,
    Intrinsic::V128Load,
    Intrinsic::V128Store,
    Intrinsic::MemoryCopy,
    Intrinsic::MemoryFill,
    Intrinsic::I32Ctz,
    Intrinsic::I32Clz,
    Intrinsic::I64Clz,
    Intrinsic::I8x16Splat,
    Intrinsic::I32x4Splat,
    Intrinsic::I16x8Splat,
    Intrinsic::I8x16ReplaceLane,
    Intrinsic::I16x8ReplaceLane,
    Intrinsic::I32x4ExtractLane,
    Intrinsic::I32x4Add,
    Intrinsic::I8x16Eq,
    Intrinsic::I8x16Bitmask,
    Intrinsic::I16x8ExtendLowI8x16U,
    Intrinsic::I16x8ExtendHighI8x16U,
    Intrinsic::I16x8ExtaddPairwiseI8x16U,
    Intrinsic::I32x4ExtaddPairwiseI16x8U,
    Intrinsic::I32x4DotI16x8S,
];

/// The builtins `Wado.Prelude` defines over `Mem`, which give another answer
/// once memory changes, so a global whose initializer reaches one cannot be
/// run at each read.
const MEMORY_BUILTINS: &[Intrinsic] = &[
    Intrinsic::I32Load,
    Intrinsic::I32Load8U,
    Intrinsic::I32Store,
    Intrinsic::I32Store8,
    Intrinsic::I64Load,
    Intrinsic::I64Store,
    Intrinsic::Load,
    Intrinsic::MemoryCopy,
    Intrinsic::MemoryFill,
    Intrinsic::MemoryGrow,
    Intrinsic::MemorySize,
    Intrinsic::Realloc,
    Intrinsic::Store,
    Intrinsic::V128Load,
    Intrinsic::V128Store,
];

/// The builtins `core:allocator` calls on memory of its own, which
/// `Wado.Allocator` defines apart from what the program wrote, in its order.
/// A test holds this to `lean/Wado/Prelude.lean`.
pub const ALLOCATOR_BUILTINS: &[Intrinsic] = &[
    Intrinsic::I32Load,
    Intrinsic::I32Store,
    Intrinsic::MemoryFill,
];

/// The names the translation reads from Lean and the prelude, which a Wado name
/// of the same spelling would shadow.
const LEAN_NAMES_READ: &[&str] = &[
    "Array", "Bool", "Int16", "Int32", "Int64", "Int8", "Nat", "Option", "UInt16", "UInt32",
    "UInt64", "UInt8", "Unit", "Wado", "decide", "default", "false", "init", "pure", "some",
    "throw", "true",
];

/// `name` as a Lean identifier: as it is where Lean reads it so, and in
/// guillemets otherwise. A name the translation reads from Lean gets a `$`,
/// which no Wado identifier holds, so it names the Wado item and nothing else.
fn ident(name: &str) -> String {
    assert!(
        !name.contains(['«', '»']),
        "`translate` refuses a module path that holds a guillemet, and no identifier can"
    );
    if LEAN_NAMES_READ.contains(&name) {
        return format!("«{}»", disambiguated_name(name, ""));
    }
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !LEAN_RESERVED_WORDS.lines().any(|word| word == name);
    if plain {
        name.to_string()
    } else {
        format!("«{name}»")
    }
}

/// A jump out of the innermost loop or labeled block.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Jump {
    Break,
    Continue,
    BreakTo(String),
    /// A `return` inside a loop, whose value is in `RETURNED`.
    Return,
}

/// Where a `return` inside a loop leaves its value until the code after the
/// outermost loop returns it.
const RETURNED: &str = "«$returned»";

/// The field of an `affine` struct that says a move emptied the place holding
/// it, as the null Wasm leaves there does.
const MOVED: &str = "«$moved»";

/// The most Lean patterns one tuple pattern expands to: Lean has no or-pattern
/// inside a tuple, so each alternative of each element multiplies the arm.
const MAX_PATTERN_ALTERNATIVES: usize = 1024;

/// A loop or labeled block being written. A jump past one is recorded in its
/// `pending`, by exit code less one, and taken after it.
enum Frame {
    /// A body passed to `Wado.loop`, carrying `state`, the tuple of locals it
    /// writes.
    Loop {
        state: String,
        pending: Vec<Jump>,
        /// Whether a `break` leaves it.
        broken: bool,
    },
    /// Lean's `for` takes the unlabeled `break`, so a labeled block a `break`
    /// names is a `for` of one pass, and its exit code is in `exit`.
    Label {
        name: String,
        exit: String,
        pending: Vec<Jump>,
    },
}

/// The exit code of `jump` in `pending`, recording it there if new.
fn exit_code(pending: &mut Vec<Jump>, jump: Jump) -> usize {
    if let Some(i) = pending.iter().position(|p| *p == jump) {
        i + 1
    } else {
        pending.push(jump);
        pending.len()
    }
}

/// The locals a `match` pattern binds.
#[derive(Default)]
struct Bound {
    /// Bound by the Lean pattern.
    by_pattern: Vec<u32>,
    /// Bound to the `()` payload of a case, which Lean's pattern has no field
    /// for.
    to_unit: Vec<u32>,
}

/// One branch of an `if` or a `match` written as statements.
struct Arm {
    /// `if c then`, `else` or `| p =>`.
    head: String,
    /// Its statements, one indent deeper than `head`.
    body: String,
    /// Its value, or `None` where it leaves by a jump.
    value: Option<String>,
}

/// A place a body writes: a local, or a field path into one.
struct Place {
    root: String,
    fields: Vec<String>,
}

impl Place {
    fn read(&self) -> String {
        let mut text = self.root.clone();
        for field in &self.fields {
            text.push('.');
            text.push_str(field);
        }
        text
    }

    /// The statement that stores `value` in the place.
    fn write(&self, value: &str) -> String {
        let mut value = value.to_string();
        for depth in (0..self.fields.len()).rev() {
            let holder = Place {
                root: self.root.clone(),
                fields: self.fields[..depth].to_vec(),
            };
            value = format!(
                "{{ {} with {} := {value} }}",
                holder.read(),
                self.fields[depth]
            );
        }
        format!("{} := {value}", self.root)
    }
}

/// Writes one function's `def`.
struct FunctionWriter<'t, 'a> {
    tr: &'t mut Translator<'a>,
    func: Option<&'a TirFunction>,
    name: String,
    /// The Lean name of each local, by index.
    locals: Vec<String>,
    /// The `&mut` parameters, which every `return` hands back.
    lent: Vec<String>,
    out: String,
    indent: usize,
    frames: Vec<Frame>,
    serial: usize,
    /// The locals the body writes, which Lean declares `mut` whatever Wado
    /// does: moving a value out writes its slot.
    written: IndexSet<u32>,
    /// Whether what it writes reads or writes `Mem`: linear memory or a
    /// mutable global.
    touches_memory: bool,
    /// The definition's name before quoting, which its loop bodies extend.
    base: String,
    /// How many loop bodies it has lifted.
    loops: usize,
    /// The definitions of its loop bodies, inner ones first, which precede it.
    lifted: String,
}

impl<'t, 'a> FunctionWriter<'t, 'a> {
    fn new(tr: &'t mut Translator<'a>, func: &'a TirFunction, name: String, base: String) -> Self {
        let mut seen: IndexMap<&str, usize> = IndexMap::default();
        for local in &func.locals {
            *seen.entry(local.name.as_str()).or_default() += 1;
        }
        let locals = func
            .locals
            .iter()
            .enumerate()
            .map(|(i, local)| {
                if seen[local.name.as_str()] == 1 {
                    ident(&local.name)
                } else {
                    ident(&disambiguated_name(&local.name, i))
                }
            })
            .collect();
        let written = func
            .body
            .as_ref()
            .map(|body| writes(body, tr).0)
            .unwrap_or_default();
        Self {
            func: Some(func),
            locals,
            written,
            ..Self::bare(tr, name, base)
        }
    }

    /// A writer with no function around it, for a global's initializer.
    fn bare(tr: &'t mut Translator<'a>, name: String, base: String) -> Self {
        Self {
            tr,
            func: None,
            name,
            locals: Vec::new(),
            lent: Vec::new(),
            out: String::new(),
            indent: 1,
            frames: Vec::new(),
            serial: 0,
            written: IndexSet::default(),
            touches_memory: false,
            base,
            loops: 0,
            lifted: String::new(),
        }
    }

    /// Whether Lean declares the local `mut`: Wado does, or the body writes it.
    fn mutable(&self, index: u32) -> bool {
        let func = self.func.expect("a local is in a function");
        func.locals[index as usize].is_mut || self.written.contains(&index)
    }

    fn binder(&self, index: u32) -> &'static str {
        if self.mutable(index) {
            "let mut"
        } else {
            "let"
        }
    }

    fn refuse(&self, message: impl Into<String>) -> LeanError {
        LeanError {
            function: self.name.clone(),
            message: message.into(),
        }
    }

    fn ty(&mut self, id: TypeId) -> Result<String, LeanError> {
        self.tr.ty(id, &self.name)
    }

    fn fresh(&mut self, stem: &str) -> String {
        self.serial += 1;
        ident(&minted_name(stem, self.serial))
    }

    fn write(mut self) -> Result<String, LeanError> {
        let func = self.func.expect("a function writer writes a function");
        let Some(body) = &func.body else {
            return Err(self.refuse("it has no body, and no builtin of this name is known"));
        };
        let key = function_key(func);
        // A holder's name records where its default is written, so a proof
        // unfolds every holder through these sets rather than naming one.
        let attributes = if matches!(func.kind, FunctionKind::DefaultHolder { .. }) {
            "@[wado_step, wado_default] "
        } else {
            ""
        };
        let mut head = format!("{attributes}def {}", self.tr.lean_name(&key));
        let mut lent_types = Vec::new();
        for param in &func.params {
            let (ty, lent) = self.tr.param_ty(param.type_id, &self.name)?;
            let name = self.locals[param.local_index as usize].clone();
            write!(head, " ({name} : {ty})").unwrap();
            if lent {
                self.lent.push(name);
                lent_types.push(ty);
            }
        }
        let ret = self.ty(func.return_type)?;
        let ret = std::iter::once(ret)
            .chain(lent_types)
            .collect::<Vec<_>>()
            .join(" × ");
        writeln!(head, " : Wado.M ({ret}) := do").unwrap();
        for param in &func.params {
            let name = self.locals[param.local_index as usize].clone();
            if self.mutable(param.local_index) || self.lent.contains(&name) {
                self.line(&format!("let mut {name} := {name}"));
            }
        }
        if let Some(index) = stale_reference(func, body, self.tr) {
            return Err(self.refuse(format!(
                "`{}` holds a `&` to a place the body writes",
                func.locals[index as usize].name
            )));
        }
        if returns_from_loop(body) {
            let ty = self.ty(func.return_type)?;
            self.line(&format!("let mut {RETURNED} : {ty} := default"));
        }
        self.block(body)?;
        if func.return_type == TypeTable::UNIT && !ends_in_jump(body) {
            let done = self.returned("()");
            self.line(&done);
        }
        if self.touches_memory {
            self.tr.touching_memory.insert(key);
        }
        Ok(format!("{}{head}{}\n", self.lifted, self.out))
    }

    /// `return value`, handing back what the function was lent.
    fn returned(&self, value: &str) -> String {
        if self.lent.is_empty() {
            format!("return {value}")
        } else {
            format!("return ({value}, {})", self.lent.join(", "))
        }
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn block(&mut self, block: &TirBlock) -> Result<(), LeanError> {
        if let Some(trap) = self.message_then_trap(block) {
            self.line(&format!("throw .{trap}"));
            return Ok(());
        }
        for stmt in &block.stmts {
            self.stmt(&stmt.kind)?;
        }
        Ok(())
    }

    /// The trap `block` ends in where all it does before is bind locals, as
    /// an `assert` binds the text of each value it captured. Those locals are
    /// the block's own and feed only the trap's message, which a trap here
    /// does not carry, so the block is the trap.
    fn message_then_trap(&self, block: &TirBlock) -> Option<&'static str> {
        let (last, init) = block.stmts.split_last()?;
        let TirStmtKind::Expr(call) = &last.kind else {
            return None;
        };
        let TirExprKind::Call { func, .. } = &call.kind else {
            return None;
        };
        let trap = self.trap_of(func)?;
        let func = self.func?;
        init.iter()
            .all(|stmt| match &stmt.kind {
                // Only a binding the compiler minted for the message: one
                // the source wrote may trap first.
                TirStmtKind::Let { local_index, .. } => {
                    is_compiler_minted(&func.locals[*local_index as usize].name)
                }
                TirStmtKind::Expr(expr) => matches!(
                    &expr.kind,
                    TirExprKind::Call { func, .. } if func.is_intrinsic(Intrinsic::ColdPath)
                ),
                _ => false,
            })
            .then_some(trap)
    }

    /// `block` as the body of an `if` arm or a loop: a statement Lean accepts
    /// however empty the block is.
    fn nested(&mut self, block: &TirBlock) -> Result<(), LeanError> {
        self.indent += 1;
        self.block(block)?;
        if !ends_in_jump(block) {
            self.line("pure ()");
        }
        self.indent -= 1;
        Ok(())
    }

    fn stmt(&mut self, stmt: &TirStmtKind) -> Result<(), LeanError> {
        match stmt {
            TirStmtKind::Let {
                local_index,
                type_id,
                value,
                ..
            } => {
                // A local declared without a value is written before any read.
                let value = match value {
                    Some(value) => self.expr(value)?,
                    None => "default".to_string(),
                };
                self.bind(*local_index, *type_id, &value)?;
            }
            TirStmtKind::Expr(expr) => self.expr_stmt(expr)?,
            TirStmtKind::Return { value } => {
                let value = match value {
                    Some(value) => self.expr(value)?,
                    None => "()".to_string(),
                };
                if self.frames.iter().any(|f| matches!(f, Frame::Loop { .. })) {
                    self.line(&format!("{RETURNED} := {value}"));
                    self.jump(Jump::Return, self.frames.len())?;
                } else {
                    let text = self.returned(&value);
                    self.line(&text);
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.if_stmt(condition, then_block, else_block.as_deref())?,
            TirStmtKind::Loop { body } => self.loop_stmt(body)?,
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block)?,
            TirStmtKind::Break { label, value: None } => {
                let jump = match label {
                    Some(label) => Jump::BreakTo(label.clone()),
                    None => Jump::Break,
                };
                self.jump(jump, self.frames.len())?;
            }
            TirStmtKind::Continue => self.jump(Jump::Continue, self.frames.len())?,
            TirStmtKind::Break { value: Some(_), .. } => {
                return Err(self.refuse("a `break` with a value is not translated yet"));
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                let whole = self.expr(value)?;
                self.destructure(pattern, &whole, value.type_id)?;
            }
            TirStmtKind::Yield { .. } => {
                return Err(self.refuse("a projection is not translated yet"));
            }
            TirStmtKind::TaskReturn { .. } => {
                return Err(self.refuse("`task return` is not translated yet"));
            }
            TirStmtKind::VariadicForOf { .. } => {
                return Err(self.refuse("a `for` over a tuple is not translated yet"));
            }
            TirStmtKind::WalkLoop { .. } | TirStmtKind::LeaveWalk { .. } => {
                unreachable!("`walk` runs before this phase")
            }
        }
        Ok(())
    }

    fn bind(&mut self, local_index: u32, type_id: TypeId, value: &str) -> Result<(), LeanError> {
        let ty = self.ty(type_id)?;
        let keyword = self.binder(local_index);
        let name = &self.locals[local_index as usize];
        let line = format!("{keyword} {name} : {ty} := {value}");
        self.line(&line);
        Ok(())
    }

    /// Bind what `pattern` names in `value`, a Lean term of type `ty`.
    fn destructure(
        &mut self,
        pattern: &TirPattern,
        value: &str,
        ty: TypeId,
    ) -> Result<(), LeanError> {
        match pattern {
            TirPattern::Wildcard => {}
            TirPattern::Binding {
                local_index,
                type_id,
                ..
            } => self.bind(*local_index, *type_id, value)?,
            TirPattern::Tuple(elements, false) => {
                let ResolvedType::Tuple(types) = self.tr.tt.get(self.tr.tt.peel_refs(ty)).clone()
                else {
                    return Err(self.refuse("a tuple pattern over a value that is no tuple"));
                };
                let whole = self.fresh("tuple");
                self.line(&format!("let {whole} := {value}"));
                for (index, (element, element_ty)) in elements.iter().zip(&types).enumerate() {
                    let field = tuple_field(&whole, index, types.len());
                    self.destructure(element, &field, *element_ty)?;
                }
            }
            _ => return Err(self.refuse("this pattern is not translated yet")),
        }
        Ok(())
    }

    /// A labeled block. One no `break` names is its statements; one a `break`
    /// names is a `for` of one pass.
    fn labeled(&mut self, label: &str, block: &TirBlock) -> Result<(), LeanError> {
        if !tir_breaks_to(block, label) {
            return self.block(block);
        }
        let exit = self.fresh("exit");
        let start = self.out.len();
        self.line("for _ in [()] do");
        self.frames.push(Frame::Label {
            name: label.to_string(),
            exit: exit.clone(),
            pending: Vec::new(),
        });
        self.nested(block)?;
        let Some(Frame::Label { pending, .. }) = self.frames.pop() else {
            unreachable!("the frame pushed for the block is on top");
        };
        if !pending.is_empty() {
            let indent = "  ".repeat(self.indent);
            self.out
                .insert_str(start, &format!("{indent}let mut {exit} : Nat := 0\n"));
        }
        self.dispatch(&exit, pending)
    }

    /// The type Lean holds the local `index` at: a `&mut` parameter as its
    /// referent.
    fn local_ty(&mut self, index: u32) -> Result<String, LeanError> {
        let func = self.func.expect("a local is in a function");
        Ok(self
            .tr
            .param_ty(func.locals[index as usize].type_id, &self.name)?
            .0)
    }

    /// A loop, as `Wado.loop` over the locals its body writes. The body's
    /// `def` takes the locals it reads but does not write, rebinds those it
    /// writes `mut`, and hands them back in a `Wado.Step` each pass.
    fn loop_stmt(&mut self, body: &TirBlock) -> Result<(), LeanError> {
        let written = written_outside(body, self.tr);
        let declared = writes(body, self.tr).1;
        let mut captured: Vec<u32> = mentioned_locals_in_block(body)
            .into_iter()
            .filter(|index| !declared.contains(index) && !written.contains(index))
            .collect();
        captured.sort_unstable();
        let mut carried: Vec<String> = Vec::new();
        let mut carried_types: Vec<String> = Vec::new();
        for &index in &written {
            carried.push(self.locals[index as usize].clone());
            carried_types.push(self.local_ty(index)?);
        }
        if contains_return(body) {
            let func = self.func.expect("a `return` is in a function");
            carried.push(RETURNED.to_string());
            carried_types.push(self.ty(func.return_type)?);
        }
        let (state, state_ty) = if carried.is_empty() {
            ("()".to_string(), "Unit".to_string())
        } else {
            (
                format!("({})", carried.join(", ")),
                carried_types.join(" × "),
            )
        };
        self.loops += 1;
        let lifted = ident(&lean_loop_body(&self.base, self.loops));
        let mut head = format!("def {lifted}");
        let mut call = lifted;
        for &index in &captured {
            let name = self.locals[index as usize].clone();
            write!(head, " ({name} : {})", self.local_ty(index)?).unwrap();
            write!(call, " {name}").unwrap();
        }
        writeln!(
            head,
            " : {state_ty} → Wado.M (Wado.Step ({state_ty})) := fun {state} => do"
        )
        .unwrap();
        let outer = std::mem::take(&mut self.out);
        let outer_indent = std::mem::replace(&mut self.indent, 1);
        for name in &carried {
            self.line(&format!("let mut {name} := {name}"));
        }
        self.frames.push(Frame::Loop {
            state: state.clone(),
            pending: Vec::new(),
            broken: false,
        });
        self.block(body)?;
        if !ends_in_jump(body) {
            self.line(&format!("return .next {state}"));
        }
        let Some(Frame::Loop {
            pending, broken, ..
        }) = self.frames.pop()
        else {
            unreachable!("the frame pushed for the loop is on top");
        };
        let body_text = std::mem::replace(&mut self.out, outer);
        self.indent = outer_indent;
        writeln!(self.lifted, "{head}{body_text}").unwrap();
        let exit = if pending.is_empty() {
            "_".to_string()
        } else {
            self.fresh("exit")
        };
        let after = if carried.is_empty() {
            "_".to_string()
        } else {
            self.fresh("state")
        };
        self.line(&format!(
            "let ({exit}, {after}) ← Wado.loop {state} ({call})"
        ));
        if !carried.is_empty() {
            self.line(&format!("{state} := {after}"));
        }
        self.dispatch(&exit, pending)?;
        // Lean cannot see that what follows a loop no `break` leaves is dead,
        // so the function would end there without its value.
        if !broken {
            self.line("throw .unreachable");
        }
        Ok(())
    }

    /// After a loop or labeled block, take the jump past it whose code `exit`
    /// holds.
    fn dispatch(&mut self, exit: &str, pending: Vec<Jump>) -> Result<(), LeanError> {
        for (code, jump) in pending.into_iter().enumerate() {
            self.line(&format!("if {exit} == {} then", code + 1));
            self.indent += 1;
            self.jump(jump, self.frames.len())?;
            self.indent -= 1;
        }
        Ok(())
    }

    /// Take `jump` from inside the first `depth` frames.
    fn jump(&mut self, jump: Jump, depth: usize) -> Result<(), LeanError> {
        let Some(top) = depth.checked_sub(1) else {
            assert_eq!(
                jump,
                Jump::Return,
                "the checker leaves no `break` or `continue` outside its target"
            );
            let text = self.returned(RETURNED);
            self.line(&text);
            return Ok(());
        };
        let text = match &mut self.frames[top] {
            Frame::Loop {
                state,
                pending,
                broken,
            } => match jump {
                Jump::Break => {
                    *broken = true;
                    format!("return .done 0 {state}")
                }
                Jump::Continue => format!("return .next {state}"),
                Jump::BreakTo(_) | Jump::Return => {
                    format!("return .done {} {state}", exit_code(pending, jump))
                }
            },
            Frame::Label {
                name,
                exit,
                pending,
            } => {
                if jump != Jump::BreakTo(name.clone()) {
                    let set = format!("{exit} := {}", exit_code(pending, jump));
                    self.line(&set);
                }
                "break".to_string()
            }
        };
        self.line(&text);
        Ok(())
    }

    fn if_stmt(
        &mut self,
        condition: &TirExpr,
        then_block: &TirBlock,
        else_block: Option<&TirBlock>,
    ) -> Result<(), LeanError> {
        let condition = self.expr(condition)?;
        self.line(&format!("if {condition} then"));
        self.nested(then_block)?;
        if let Some(else_block) = else_block {
            self.line("else");
            self.nested(else_block)?;
        }
        Ok(())
    }

    fn expr_stmt(&mut self, expr: &TirExpr) -> Result<(), LeanError> {
        if self.lending_call(expr)?.is_some() {
            return Ok(());
        }
        match &expr.kind {
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } => {
                self.global(module_source, name)?;
                let ty = self
                    .tr
                    .mutable_global_type(module_source, name, &self.name)?;
                let key = global_key(module_source, name);
                let value = self.expr(value)?;
                self.line(&format!("Wado.global_set (α := {ty}) {key} {value}"));
            }
            TirExprKind::Assign { target, value } => {
                if let Some(cell) = cell_read(self.tr.tt, target) {
                    let [cell, value]: [String; 2] = self
                        .exprs([cell, &**value])?
                        .try_into()
                        .expect("two operands give two terms");
                    self.touches_memory = true;
                    self.line(&format!("Wado.shared_set {cell} {value}"));
                    return Ok(());
                }
                let Some(place) = self.place(target) else {
                    return Err(self.refuse(
                        "an assignment to anything but a local's field path is not translated yet",
                    ));
                };
                // The translation writes a `&mut` back to the place it was
                // given, so it cannot follow one pointed elsewhere.
                if self.tr.tt.is_mut_ref(target.type_id) {
                    return Err(self.refuse(format!(
                        "`{}`, a `&mut`, is given another place",
                        place.read()
                    )));
                }
                let value = self.expr(value)?;
                self.line(&place.write(&value));
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.if_stmt(condition, then_branch, else_branch.as_deref())?,
            TirExprKind::Block(block) => self.block(block)?,
            TirExprKind::Unit => {}
            TirExprKind::Call { func, .. } if func.is_intrinsic(Intrinsic::ColdPath) => {}
            TirExprKind::Call { func, .. } if self.trap_of(func).is_some() => {
                let trap = self.trap_of(func).expect("tested by the guard");
                self.line(&format!("throw .{trap}"));
            }
            _ => {
                let value = self.expr(expr)?;
                // A term with no action in it computes a value and nothing else.
                if value.contains('←') {
                    self.line(&format!("let _ := {value}"));
                }
            }
        }
        Ok(())
    }

    /// The trap a call to `func` is, for the functions that log a message and
    /// trap. A trap carries no message, so the call throws without
    /// evaluating its argument, which only formats one.
    fn trap_of(&self, func: &FunctionRef) -> Option<&'static str> {
        let items = self.tr.tt.compiler_items();
        let calls = |item| func.instantiates(&items.require_template(item));
        if calls(CompilerItem::AssertFailed) {
            Some("assertFailed")
        } else if calls(CompilerItem::Panic) {
            Some("panic")
        } else if func.is_intrinsic(Intrinsic::Unreachable) || calls(CompilerItem::Unreachable) {
            Some("unreachable")
        } else {
            None
        }
    }

    /// The value of `block`, after writing its statements; `None` where it
    /// leaves by a jump.
    fn block_value(&mut self, block: &TirBlock) -> Result<Option<String>, LeanError> {
        if self.message_then_trap(block).is_some() {
            self.block(block)?;
            return Ok(None);
        }
        let Some((last, init)) = block.stmts.split_last() else {
            return Ok(Some("()".to_string()));
        };
        for stmt in init {
            self.stmt(&stmt.kind)?;
        }
        match &last.kind {
            TirStmtKind::Expr(tail)
                if tail.type_id != TypeTable::NEVER && !is_if_without_else(tail) =>
            {
                Ok(Some(self.expr(tail)?))
            }
            kind => {
                self.stmt(kind)?;
                Ok((!ends_in_jump(block)).then(|| "()".to_string()))
            }
        }
    }

    /// The value of a branch's `body`, after writing its statements; `None`
    /// where it leaves by a jump.
    fn branch_value(&mut self, body: &TirExpr) -> Result<Option<String>, LeanError> {
        match &body.kind {
            TirExprKind::Block(block) => self.block_value(block),
            _ if body.type_id == TypeTable::NEVER => {
                self.expr_stmt(body)?;
                Ok(None)
            }
            _ => Ok(Some(self.expr(body)?)),
        }
    }

    /// What `write` writes, taken out of the body, at one indent deeper, and
    /// what it answers.
    fn capture<T>(
        &mut self,
        write: impl FnOnce(&mut Self) -> Result<T, LeanError>,
    ) -> Result<(String, T), LeanError> {
        let start = self.out.len();
        self.indent += 1;
        let result = write(self);
        self.indent -= 1;
        Ok((self.out.split_off(start), result?))
    }

    /// Branches as statements: `head` (`match … with`), then each arm's head,
    /// its statements and its value. A value of a type other than `()` goes in
    /// a `mut` local, which is the answer.
    fn branches(
        &mut self,
        type_id: TypeId,
        head: Option<String>,
        arms: Vec<Arm>,
    ) -> Result<String, LeanError> {
        let result = if type_id == TypeTable::UNIT || type_id == TypeTable::NEVER {
            None
        } else {
            let name = self.fresh("value");
            let ty = self.ty(type_id)?;
            self.line(&format!("let mut {name} : {ty} := default"));
            Some(name)
        };
        if let Some(head) = head {
            self.line(&head);
        }
        for arm in arms {
            self.line(&arm.head);
            let wrote = !arm.body.is_empty();
            self.out.push_str(&arm.body);
            self.indent += 1;
            match (&result, arm.value) {
                (Some(result), Some(value)) => self.line(&format!("{result} := {value}")),
                (None, Some(value)) if value != "()" => self.line(&format!("let _ := {value}")),
                _ if !wrote => self.line("pure ()"),
                _ => {}
            }
            self.indent -= 1;
        }
        Ok(result.unwrap_or_else(|| "()".to_string()))
    }

    /// An `if` with a value. One whose branches are a term each is a term.
    fn if_expr(
        &mut self,
        condition: &TirExpr,
        then_branch: &TirBlock,
        else_branch: &TirBlock,
        type_id: TypeId,
    ) -> Result<String, LeanError> {
        let condition = self.expr(condition)?;
        let (then_body, then_value) = self.capture(|w| w.block_value(then_branch))?;
        let (else_body, else_value) = self.capture(|w| w.block_value(else_branch))?;
        if let ("", "", Some(then_value), Some(else_value)) = (
            then_body.as_str(),
            else_body.as_str(),
            &then_value,
            &else_value,
        ) {
            return Ok(lazy_if(&condition, then_value, else_value));
        }
        let arms = vec![
            Arm {
                head: format!("if {condition} then"),
                body: then_body,
                value: then_value,
            },
            Arm {
                head: "else".to_string(),
                body: else_body,
                value: else_value,
            },
        ];
        self.branches(type_id, None, arms)
    }

    /// A `match`. One whose arms are a term each, binding nothing, is a term.
    fn match_expr(
        &mut self,
        scrutinee: &TirExpr,
        arms: &[TirMatchArm],
        type_id: TypeId,
    ) -> Result<String, LeanError> {
        if arms
            .iter()
            .any(|arm| arm.guard.is_some() || !is_structural(&arm.pattern))
        {
            return self.match_chain(scrutinee, arms, type_id);
        }
        let scrutinee_value = self.expr(scrutinee)?;
        let mut lean_arms = Vec::new();
        for arm in arms {
            let mut bound = Bound::default();
            let patterns = self.pattern(&arm.pattern, &mut bound)?;
            let write_back = self.write_back(scrutinee, arm, &patterns)?;
            let (body, value) = self.capture(|w| {
                for index in bound.by_pattern {
                    if w.mutable(index) {
                        let name = w.locals[index as usize].clone();
                        w.line(&format!("let mut {name} := {name}"));
                    }
                }
                for index in bound.to_unit {
                    let name = w.locals[index as usize].clone();
                    let keyword = w.binder(index);
                    w.line(&format!("{keyword} {name} : Unit := ()"));
                }
                w.arm_value(&arm.body, write_back)
            })?;
            lean_arms.push(Arm {
                head: format!("| {} =>", patterns.join(" | ")),
                body,
                value,
            });
        }
        let terms: Option<Vec<String>> = lean_arms
            .iter()
            .map(|arm| match &arm.value {
                Some(value) if arm.body.is_empty() && !value.contains('←') => {
                    Some(format!("{} {value}", arm.head))
                }
                _ => None,
            })
            .collect();
        if let Some(terms) = terms {
            return Ok(format!(
                "(match {scrutinee_value} with {})",
                terms.join(" ")
            ));
        }
        self.branches(
            type_id,
            Some(format!("match {scrutinee_value} with")),
            lean_arms,
        )
    }

    /// The write `arm` owes a `&mut` scrutinee: under one, a binding refers into
    /// the scrutinee, so what the arm writes to it reaches the scrutinee by the
    /// arm's end. `patterns` are the arm's Lean patterns, which, binding every
    /// part, also rebuild the value. `None` where the arm writes no binding.
    fn write_back(
        &self,
        scrutinee: &TirExpr,
        arm: &TirMatchArm,
        patterns: &[String],
    ) -> Result<Option<String>, LeanError> {
        if !self.tr.tt.is_mut_ref(scrutinee.type_id) {
            return Ok(None);
        }
        let written = writes_in(&arm.body, self.tr);
        if pattern_bindings(&arm.pattern).is_disjoint(&written) {
            return Ok(None);
        }
        let refuse = |shape: &str| {
            self.refuse(format!(
                "a write through a binding of a `&mut` scrutinee {shape} is not translated yet"
            ))
        };
        let (Some(place), Some((root, _))) = (self.place(scrutinee), place_path(scrutinee)) else {
            return Err(refuse("that is not a local's field path"));
        };
        if mentioned_locals(&arm.body).contains(&root) {
            return Err(refuse("in an arm that also reaches the scrutinee"));
        }
        if contains_jump(&arm.body) {
            return Err(refuse("in an arm that may leave by a jump"));
        }
        match patterns {
            [rebuilt] if binds_every_part(&arm.pattern) => Ok(Some(place.write(rebuilt))),
            _ => Err(refuse("whose pattern cannot rebuild the scrutinee")),
        }
    }

    /// [`Self::branch_value`] of an arm, then `write_back`, the write it owes
    /// its scrutinee, ahead of the value it answers.
    fn arm_value(
        &mut self,
        body: &TirExpr,
        write_back: Option<String>,
    ) -> Result<Option<String>, LeanError> {
        let value = self.branch_value(body)?;
        let Some(write) = write_back else {
            return Ok(value);
        };
        // [`Self::write_back`] refused a jump, so only a trap leaves here, and
        // what it was owed no longer matters.
        let Some(value) = value else {
            return Ok(None);
        };
        if value == "()" {
            self.line(&write);
            return Ok(Some(value));
        }
        let held = self.fresh("arm_value");
        self.line(&format!("let {held} := {value}"));
        self.line(&write);
        Ok(Some(held))
    }

    /// A `match` whose patterns test values or carry guards, as an `if` chain
    /// over the scrutinee, bound once.
    fn match_chain(
        &mut self,
        scrutinee: &TirExpr,
        arms: &[TirMatchArm],
        type_id: TypeId,
    ) -> Result<String, LeanError> {
        let ty = self.tr.tt.peel_refs(scrutinee.type_id);
        let value = self.expr(scrutinee)?;
        let bound = self.fresh("scrutinee");
        self.line(&format!("let {bound} := {value}"));
        // A guard is an action, which Lean would lift out of the chain to run
        // ahead of every test, so the arm is chosen first: each guard runs
        // only where its arm's test holds and no arm before it was chosen.
        let chosen = arms.iter().any(|arm| arm.guard.is_some()).then(|| {
            let chosen = self.fresh("arm");
            self.line(&format!("let mut {chosen} : Nat := 0"));
            chosen
        });
        let mut lean_arms = Vec::new();
        let mut exhaustive = false;
        for (number, arm) in (1..).zip(arms) {
            let mut names = Vec::new();
            let mut test = self.test(&arm.pattern, &bound, ty, &mut names)?;
            // Only a binding of the whole is bound to a term that rebuilds it.
            let rebuilt: Vec<String> = match &arm.pattern {
                TirPattern::Binding { local_index, .. } => {
                    vec![self.locals[*local_index as usize].clone()]
                }
                _ => Vec::new(),
            };
            let write_back = self.write_back(scrutinee, arm, &rebuilt)?;
            for index in &names {
                let name = self.locals[*index as usize].clone();
                let keyword = self.binder(*index);
                self.line(&format!("{keyword} {name} := {bound}"));
            }
            if let Some(chosen) = &chosen {
                self.line(&format!("if {chosen} == 0 && {test} then"));
                self.indent += 1;
                if let Some(guard) = &arm.guard {
                    let guard = self.expr(guard)?;
                    self.line(&format!("if {guard} then"));
                    self.indent += 1;
                }
                self.line(&format!("{chosen} := {number}"));
                self.indent -= if arm.guard.is_some() { 2 } else { 1 };
                test = format!("{chosen} == {number}");
            }
            let (body, value) = self.capture(|w| w.arm_value(&arm.body, write_back))?;
            let head = match (lean_arms.is_empty(), test.as_str()) {
                (true, "true") => "if true then".to_string(),
                (false, "true") => "else".to_string(),
                (true, _) => format!("if {test} then"),
                (false, _) => format!("else if {test} then"),
            };
            exhaustive = test == "true";
            lean_arms.push(Arm { head, body, value });
            if exhaustive {
                break;
            }
        }
        if !exhaustive {
            // The checker proved the arms exhaustive, which their tests do not
            // show Lean.
            let (body, ()) = self.capture(|w| {
                w.line("throw .unreachable");
                Ok(())
            })?;
            lean_arms.push(Arm {
                head: "else".to_string(),
                body,
                value: None,
            });
        }
        self.branches(type_id, None, lean_arms)
    }

    /// Whether `pattern` holds for the Lean term `value` of type `ty`, adding
    /// the locals it binds, each to all of `value`, to `bound`.
    fn test(
        &mut self,
        pattern: &TirPattern,
        value: &str,
        ty: TypeId,
        bound: &mut Vec<u32>,
    ) -> Result<String, LeanError> {
        Ok(match pattern {
            TirPattern::Wildcard => "true".to_string(),
            TirPattern::Binding { local_index, .. } => {
                bound.push(*local_index);
                "true".to_string()
            }
            TirPattern::Literal(literal) => {
                let lean = self.ty(ty)?;
                let wide = self.tr.tt.wide_int_item(ty);
                let constant = match (literal, wide) {
                    (TirLiteralPattern::I128(n), Some(item)) => {
                        wide_int_constant(item, n.cast_unsigned(), &lean)
                    }
                    (TirLiteralPattern::U128(n), Some(item)) => wide_int_constant(item, *n, &lean),
                    (TirLiteralPattern::I128(n), None) => format!("({n} : {lean})"),
                    (TirLiteralPattern::U128(n), None) => format!("({n} : {lean})"),
                    (TirLiteralPattern::Bool(b), _) => b.to_string(),
                    (TirLiteralPattern::Char(c), _) => format!("({} : UInt32)", u32::from(*c)),
                    (TirLiteralPattern::String(_) | TirLiteralPattern::Null, _) => {
                        return Err(self.refuse("this literal pattern is not translated yet"));
                    }
                };
                format!("({value} == {constant})")
            }
            TirPattern::Range {
                start,
                end,
                inclusive,
                ..
            } => {
                if self.tr.tt.wide_int_item(ty).is_some() {
                    return Err(
                        self.refuse("a range pattern over a 128-bit integer is not translated yet")
                    );
                }
                let lean = self.ty(ty)?;
                let below = if *inclusive { "≤" } else { "<" };
                format!(
                    "(decide (({start} : {lean}) ≤ {value}) && decide ({value} {below} ({end} : {lean})))"
                )
            }
            TirPattern::Or(alternatives) => {
                let mut tests = Vec::new();
                for alternative in alternatives {
                    tests.push(self.test(alternative, value, ty, bound)?);
                }
                format!("({})", tests.join(" || "))
            }
            _ => {
                return Err(self.refuse(
                    "a pattern that tests a value inside a variant or a tuple is not translated yet",
                ));
            }
        })
    }

    /// The Lean patterns `pattern` stands for, one per alternative, adding
    /// the locals it binds to `bound`.
    fn pattern(
        &mut self,
        pattern: &TirPattern,
        bound: &mut Bound,
    ) -> Result<Vec<String>, LeanError> {
        Ok(match pattern {
            TirPattern::Wildcard => vec!["_".to_string()],
            TirPattern::Binding { local_index, .. } => {
                bound.by_pattern.push(*local_index);
                vec![self.locals[*local_index as usize].clone()]
            }
            TirPattern::Variant {
                enum_type,
                case_index,
                bindings,
                payload_type,
                ..
            } => {
                let case = self.case(*enum_type, *case_index)?;
                let payloads: Vec<String> = match bindings.as_slice() {
                    // A case of a `()` payload has no field to match.
                    _ if *payload_type == TypeTable::UNIT => {
                        for binding in bindings {
                            match binding {
                                TirPattern::Binding { local_index, .. } => {
                                    bound.to_unit.push(*local_index);
                                }
                                TirPattern::Wildcard | TirPattern::Tuple(_, false) => {}
                                _ => {
                                    return Err(self.refuse(
                                        "this pattern on a `()` payload is not translated yet",
                                    ));
                                }
                            }
                        }
                        vec![String::new()]
                    }
                    [] => vec![" _".to_string()],
                    [one] => self
                        .pattern(one, bound)?
                        .into_iter()
                        .map(|p| format!(" ({p})"))
                        .collect(),
                    _ => {
                        return Err(self.refuse(
                            "a variant pattern of several bindings is not translated yet",
                        ));
                    }
                };
                payloads
                    .into_iter()
                    .map(|payload| format!("{case}{payload}"))
                    .collect()
            }
            TirPattern::Enum {
                enum_type,
                case_index,
                ..
            } => vec![self.case(*enum_type, *case_index)?],
            TirPattern::Or(alternatives) => {
                let mut all = Vec::new();
                for alternative in alternatives {
                    all.extend(self.pattern(alternative, bound)?);
                }
                all
            }
            TirPattern::Tuple(elements, false) => {
                let mut combos = vec![Vec::new()];
                for element in elements {
                    let options = self.pattern(element, bound)?;
                    if combos.len() * options.len() > MAX_PATTERN_ALTERNATIVES {
                        return Err(self.refuse(format!(
                            "a tuple pattern of more than {MAX_PATTERN_ALTERNATIVES} alternatives \
                             is not translated"
                        )));
                    }
                    combos = combos
                        .into_iter()
                        .flat_map(|combo: Vec<String>| {
                            options.iter().map(move |option| {
                                let mut combo = combo.clone();
                                combo.push(option.clone());
                                combo
                            })
                        })
                        .collect();
                }
                combos
                    .into_iter()
                    .map(|combo| format!("({})", combo.join(", ")))
                    .collect()
            }
            _ => return Err(self.refuse("this pattern is not translated yet")),
        })
    }

    /// The Lean name of case `index` of the variant or enum `ty`.
    fn case(&mut self, ty: TypeId, index: u32) -> Result<String, LeanError> {
        let ty = self.tr.tt.peel_refs(ty);
        let lean = self.ty(ty)?;
        let name = match self.tr.tt.get(ty) {
            ResolvedType::Variant { def, .. } => self
                .tr
                .tt
                .variant_template_cases(*def)
                .expect("a translated variant has cases")[index as usize]
                .0
                .clone(),
            ResolvedType::Enum { def } => self
                .tr
                .flat
                .enums
                .iter()
                .find(|e| e.def == *def)
                .expect("a translated enum is declared")
                .cases[index as usize]
                .name
                .clone(),
            _ => unreachable!("a case pattern matches a variant or an enum"),
        };
        Ok(format!("{lean}.{}", ident(&name)))
    }

    /// The place `expr` names, where it names one. What a cell holds is in
    /// `Mem.cells`, not in a local.
    fn place(&self, expr: &TirExpr) -> Option<Place> {
        if cell_read(self.tr.tt, expr).is_some() {
            return None;
        }
        match &expr.kind {
            TirExprKind::Local { index, .. } => Some(Place {
                root: self.locals[*index as usize].clone(),
                fields: Vec::new(),
            }),
            // A reference is the place it refers to, so `*&mut p` is `p`.
            TirExprKind::Move { expr }
            | TirExprKind::Unary {
                op: TirUnaryOp::Deref | TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr,
            } => self.place(expr),
            TirExprKind::FieldAccess { expr, field_index } => {
                let mut place = self.place(expr)?;
                match self.tr.tt.get(self.tr.tt.peel_refs(expr.type_id)) {
                    ResolvedType::Tuple(elems) => place
                        .fields
                        .extend(tuple_path(*field_index as usize, elems.len())),
                    _ => place
                        .fields
                        .push(ident(&self.tr.tt.field_name(expr.type_id, *field_index))),
                }
                Some(place)
            }
            _ => None,
        }
    }

    /// The place a reference argument refers to: `&p`, `&mut p`, or a
    /// reference parameter passed on.
    fn referenced_place(&self, arg: &TirExpr) -> Option<Place> {
        match &arg.unmoved().kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr,
            } => self.place(expr),
            _ => self.place(arg),
        }
    }

    /// The place `arg` lends `&mut`: `&mut p`, or a `&mut` parameter passed on.
    fn lent_place(&self, arg: &TirExpr) -> Option<Place> {
        match &arg.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr,
            } => self.place(expr),
            // A newtype is erased by now, so this cast changes no type.
            TirExprKind::Convert { expr, .. } | TirExprKind::Reinterpret { expr } => {
                self.lent_place(expr)
            }
            _ if matches!(self.tr.tt.get(arg.type_id), ResolvedType::MutRef(_)) => self.place(arg),
            _ => None,
        }
    }

    /// The place a reference argument shares with its callee, which the callee
    /// reads when it runs, after every argument: a referent of a type mutated
    /// in place. A referent replaced on assignment is copied where the
    /// reference stands.
    fn shared_place(&self, arg: &TirExpr) -> Option<Place> {
        let referent = referent(self.tr.tt, arg.type_id)?;
        if self.tr.tt.may_replace_on_assign(referent) {
            return None;
        }
        self.referenced_place(arg)
    }

    /// The terms of a call's `args`: a place it lends, or shares, read when
    /// the call runs, and every other argument computed in order.
    fn call_values(
        &mut self,
        args: &[&TirExpr],
        lent: &[(usize, Place)],
    ) -> Result<Vec<String>, LeanError> {
        let at_call: Vec<Option<String>> = args
            .iter()
            .enumerate()
            .map(|(i, arg)| match lent.iter().find(|(j, _)| *j == i) {
                Some((_, place)) => Some(place.read()),
                None => self.shared_place(arg).map(|place| place.read()),
            })
            .collect();
        let computed = self.exprs(
            args.iter()
                .zip(&at_call)
                .filter(|(_, read)| read.is_none())
                .map(|(arg, _)| *arg),
        )?;
        let mut computed = computed.into_iter();
        Ok(at_call
            .into_iter()
            .map(|read| read.unwrap_or_else(|| computed.next().expect("one term per argument")))
            .collect())
    }

    /// Refuse a call one of whose arguments writes a place another copies by
    /// reference: Wado stores the copy back over that write, where the callee
    /// writes it, and Lean cannot tell where. A shared referent is
    /// [`Self::refuse_replaced_holder`]'s.
    fn refuse_written_reference(&self, args: &[&TirExpr]) -> Result<(), LeanError> {
        for (i, arg) in args.iter().enumerate() {
            let later = &args[i + 1..];
            if let Some(place) = self.shared_place(arg) {
                self.refuse_replaced_holder(arg, later, &place)?;
                continue;
            }
            if self.tr.holds_shared_reference(arg.type_id) {
                self.refuse_written_holder(arg, later)?;
                continue;
            }
            if referent(self.tr.tt, arg.type_id).is_none() {
                continue;
            }
            let Some(place) = self.referenced_place(arg) else {
                continue;
            };
            // Another argument that is itself a reference is the lending
            // check's, which tells disjoint fields apart.
            let written = args.iter().enumerate().any(|(j, other)| {
                j != i
                    && self.referenced_place(other).is_none()
                    && writes_in(other, self.tr)
                        .iter()
                        .any(|w| self.locals[*w as usize] == place.root)
            });
            if written {
                return Err(self.refuse_reached_twice(&place));
            }
        }
        Ok(())
    }

    /// Refuse a shared `arg` where a `later` argument writes the place that
    /// holds its referent: Wado's reference keeps the referent it was taken
    /// from, and Lean reads the place when the call runs.
    fn refuse_replaced_holder(
        &self,
        arg: &TirExpr,
        later: &[&TirExpr],
        place: &Place,
    ) -> Result<(), LeanError> {
        let Some((root, fields)) = place_path(arg) else {
            return Ok(());
        };
        let replaced = later_write(self.tr, later, |written| {
            written.0 == root && fields.starts_with(&written.1)
        });
        if replaced.is_some() {
            return Err(self.refuse(format!(
                "a call reads `{}` by reference, and a later argument writes what holds it",
                place.read()
            )));
        }
        Ok(())
    }

    /// Refuse a value `arg` that holds a `&` to a place of a type mutated in
    /// place where a `later` argument writes a place it reaches: Wado's
    /// reference sees the write, and the value Lean built before it does not.
    fn refuse_written_holder(&self, arg: &TirExpr, later: &[&TirExpr]) -> Result<(), LeanError> {
        let reaches = self.reached(arg);
        match later_write(self.tr, later, |written| {
            reaches.iter().any(|reached| overlaps(reached, written))
        }) {
            Some((local, _)) => Err(self.refuse(format!(
                "a call computes a `&` to `{}`, and a later argument writes it",
                self.locals[local as usize]
            ))),
            None => Ok(()),
        }
    }

    fn reached(&self, source: &TirExpr) -> Vec<Path> {
        // A global's initializer has no locals to reach.
        self.func
            .map_or_else(Vec::new, |func| reached(func, self.tr, source))
    }

    fn refuse_reached_twice(&self, place: &Place) -> LeanError {
        self.refuse(format!(
            "a call lends `{}` and reaches it through another argument too",
            place.read()
        ))
    }

    /// Write a call that lends a place `&mut` as statements, and answer the
    /// call's result; `None` where `expr` is no such call.
    fn lending_call(&mut self, expr: &TirExpr) -> Result<Option<String>, LeanError> {
        let TirExprKind::Call {
            func,
            args,
            type_args,
        } = &expr.unmoved().kind
        else {
            return Ok(None);
        };
        let args: Vec<&TirExpr> = args.iter().map(|a| &a.expr).collect();
        self.refuse_written_reference(&args)?;
        let mut lent: Vec<(usize, Place)> = args
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| self.lent_place(arg).map(|p| (i, p)))
            .collect();
        if lent.is_empty() {
            return Ok(None);
        }
        let writes = self.tr.mut_params(func)?;
        lent.retain(|(i, _)| writes.contains(i));
        if lent.is_empty() {
            return Ok(None);
        }
        for (i, place) in &lent {
            // An argument of any other type is a value, computed before the call.
            let shared = args.iter().enumerate().any(|(j, arg)| {
                j != *i
                    && (referent(self.tr.tt, arg.type_id).is_some()
                        || self.tr.holds_shared_reference(arg.type_id))
                    && match self.referenced_place(arg) {
                        // Two field paths alias where one leads into the other.
                        Some(other) => {
                            other.root == place.root
                                && (other.fields.starts_with(&place.fields)
                                    || place.fields.starts_with(&other.fields))
                        }
                        None => self
                            .reached(arg)
                            .iter()
                            .any(|(index, _)| self.locals[*index as usize] == place.root),
                    }
            });
            if shared {
                return Err(self.refuse_reached_twice(place));
            }
        }
        let values = self.call_values(&args, &lent)?;
        if let Some(builtin) = func.intrinsic() {
            let [(0, place)] = lent.as_slice() else {
                return Err(self.refuse(format!(
                    "`builtin::{builtin}` lends what is not translated yet"
                )));
            };
            let call = self.builtin(builtin, type_args, &values)?;
            self.line(&place.write(&format!("(← {call})")));
            return Ok(Some("()".to_string()));
        }
        let name = self.callee(func);
        let result = self.fresh("result");
        let handed: Vec<String> = lent.iter().map(|_| self.fresh("lent")).collect();
        self.line(&format!(
            "let ({result}, {}) ← {name} {}",
            handed.join(", "),
            values.join(" ")
        ));
        for ((_, place), value) in lent.iter().zip(&handed) {
            self.line(&place.write(value));
        }
        Ok(Some(result))
    }

    fn expr(&mut self, expr: &TirExpr) -> Result<String, LeanError> {
        Ok(match &expr.kind {
            TirExprKind::IntLiteral { value, .. } => {
                let ty = self.ty(expr.type_id)?;
                // A signed literal holds its value sign-extended to 64 bits.
                let signed = matches!(
                    self.tr.tt.get(expr.type_id),
                    ResolvedType::Primitive(p) if p.int_range().is_some_and(|(min, _)| min < 0)
                );
                if signed {
                    format!("({} : {ty})", value.cast_signed())
                } else {
                    format!("({value} : {ty})")
                }
            }
            TirExprKind::BoolLiteral(b) => b.to_string(),
            TirExprKind::StringLiteral(text) => self.byte_literal(text.as_bytes(), expr.type_id)?,
            TirExprKind::BytesLiteral(bytes) => self.byte_literal(bytes, expr.type_id)?,
            TirExprKind::CharLiteral(c) => format!("({} : UInt32)", u32::from(*c)),
            TirExprKind::Unit => "()".to_string(),
            TirExprKind::Local { index, .. } => self.locals[*index as usize].clone(),
            TirExprKind::Move { expr } => self.expr(expr)?,
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => format!("(← {})", self.global(module_source, name)?),
            TirExprKind::Binary { left, op, right } => self.binary(left, *op, right)?,
            TirExprKind::FieldAccess { .. } if let Some(cell) = cell_read(self.tr.tt, expr) => {
                let cell = self.expr(cell)?;
                self.touches_memory = true;
                format!("(← Wado.shared_get {cell})")
            }
            TirExprKind::Unary { op, expr: inner } => {
                let operand = self.expr(inner)?;
                match op {
                    TirUnaryOp::Neg => format!("(-{operand})"),
                    TirUnaryOp::Not => format!("(!{operand})"),
                    TirUnaryOp::BitNot => format!("(~~~{operand})"),
                    // A reference is the value it refers to; see the module doc.
                    TirUnaryOp::Ref | TirUnaryOp::Deref => operand,
                    TirUnaryOp::MutRef => {
                        return Err(
                            self.refuse("`&mut` outside a call's argument is not translated")
                        );
                    }
                }
            }
            TirExprKind::Convert {
                expr: inner,
                target_type,
            } => self.cast(inner, *target_type)?,
            TirExprKind::Reinterpret { expr: inner } => self.cast(inner, expr.type_id)?,
            TirExprKind::FieldAccess {
                expr: inner,
                field_index,
            } => {
                let target = self.expr(inner)?;
                let object = self.tr.tt.peel_refs(inner.type_id);
                if let ResolvedType::Tuple(elems) = self.tr.tt.get(object) {
                    tuple_field(&target, *field_index as usize, elems.len())
                } else {
                    let name = self.tr.tt.field_name(object, *field_index);
                    format!("{target}.{}", ident(&name))
                }
            }
            TirExprKind::ArrayLiteral { elements } => {
                let ResolvedType::BuiltinArray(elem) = self.tr.tt.get(expr.type_id) else {
                    unreachable!("an array literal builds a builtin array");
                };
                let mut values = self.exprs(elements)?;
                if is_gc_ref(*elem, self.tr.tt) {
                    values = values.into_iter().map(|v| format!("(some {v})")).collect();
                }
                format!("#[{}]", values.join(", "))
            }
            TirExprKind::TupleLiteral { elements } => {
                let parts = self.exprs(elements)?;
                match parts.len() {
                    0 => "()".to_string(),
                    _ => format!("({})", parts.join(", ")),
                }
            }
            TirExprKind::StructLiteral { fields, .. } if self.tr.tt.is_cell(expr.type_id) => {
                let value = self.expr(&fields[0].value)?;
                self.touches_memory = true;
                format!("(← Wado.shared_new {value})")
            }
            TirExprKind::StructLiteral { fields, .. } => {
                let ty = self.ty(expr.type_id)?;
                let values = self.exprs(fields.iter().map(|f| &f.value))?;
                let parts: Vec<String> = fields
                    .iter()
                    .zip(values)
                    .map(|(field, value)| {
                        let name = self.tr.tt.field_name(expr.type_id, field.field_index);
                        format!("{} := {value}", ident(&name))
                    })
                    .collect();
                format!("({{ {} }} : {ty})", parts.join(", "))
            }
            TirExprKind::Call {
                func,
                args,
                type_args,
            } => {
                if let Some(result) = self.lending_call(expr)? {
                    return Ok(result);
                }
                let args: Vec<&TirExpr> = args.iter().map(|a| &a.expr).collect();
                self.call(func, type_args, &args)?
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch: Some(else_branch),
            } => self.if_expr(condition, then_branch, else_branch, expr.type_id)?,
            TirExprKind::Block(block) => {
                self.block_value(block)?.unwrap_or_else(|| "()".to_string())
            }
            TirExprKind::Assign { .. } | TirExprKind::GlobalVarSet { .. } => {
                self.expr_stmt(expr)?;
                "()".to_string()
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => self.match_expr(scrutinee, arms, expr.type_id)?,
            TirExprKind::VariantConstruct {
                variant_type,
                case_index,
                payload,
                ..
            } => {
                let case = self.case(*variant_type, *case_index)?;
                match payload {
                    Some(payload) if payload.type_id != TypeTable::UNIT => {
                        format!("({case} {})", self.expr(payload)?)
                    }
                    // The case has no field, but computing the `()` may trap
                    // or write.
                    Some(payload) => {
                        self.expr_stmt(payload)?;
                        case
                    }
                    None => case,
                }
            }
            TirExprKind::EnumConstruct {
                enum_type,
                case_index,
                ..
            } => self.case(*enum_type, *case_index)?,
            TirExprKind::Null => {
                // A `null` of any other type stands where a value moved out,
                // and only `builtin::is_moved` reads it.
                let ResolvedType::Variant { def, .. } = self.tr.tt.get(expr.type_id) else {
                    let ty = self.ty(expr.type_id)?;
                    if self.tr.is_affine_struct(expr.type_id) {
                        return Ok(format!(
                            "({{ (default : {ty}) with {MOVED} := true }} : {ty})"
                        ));
                    }
                    return Ok(format!("(default : {ty})"));
                };
                // A variant other than `Option` is emptied only by a move.
                if self.tr.tt.as_option(expr.type_id).is_none() {
                    return Err(self
                        .tr
                        .untranslated("a move out of", expr.type_id, &self.name));
                }
                let none = self
                    .tr
                    .tt
                    .variant_template_cases(*def)
                    .expect("`Option` has cases")
                    .iter()
                    .position(|(name, _, _)| name == "None")
                    .expect("`Option` has `None`");
                self.case(expr.type_id, u32::try_from(none).unwrap())?
            }
            TirExprKind::VariantTest {
                expr: inner,
                case_index,
                ..
            } => {
                let value = self.expr(inner)?;
                let case = self.case(inner.type_id, *case_index)?;
                format!("(match {value} with | {case} .. => true | _ => false)")
            }
            TirExprKind::VariantPayload {
                expr: inner,
                case_index,
                ..
            } => {
                let value = self.expr(inner)?;
                let case = self.case(inner.type_id, *case_index)?;
                format!(
                    "(← match {value} with | {case} payload => pure payload | _ => throw .unreachable)"
                )
            }
            _ => {
                return Err(self.refuse(format!(
                    "the expression {} is not translated yet",
                    expr_kind(&expr.kind)
                )));
            }
        })
    }

    /// The terms of `exprs`, evaluated left to right. Where one writes
    /// statements, the terms before it are bound ahead of them, so they still
    /// run first.
    fn exprs<'e>(
        &mut self,
        exprs: impl IntoIterator<Item = &'e TirExpr>,
    ) -> Result<Vec<String>, LeanError> {
        let mut terms: Vec<String> = Vec::new();
        for expr in exprs {
            let start = self.out.len();
            let term = self.expr(expr)?;
            if self.out.len() > start {
                let mut bound = String::new();
                for earlier in &mut terms {
                    let name = self.fresh("arg");
                    let indent = "  ".repeat(self.indent);
                    writeln!(bound, "{indent}let {name} := {earlier}").unwrap();
                    *earlier = name;
                }
                self.out.insert_str(start, &bound);
            }
            terms.push(term);
        }
        Ok(terms)
    }

    /// `left && right` or `left || right`: the right operand runs only where
    /// the left does not decide.
    fn short_circuit(
        &mut self,
        left: &TirExpr,
        op: TirBinaryOp,
        right: &TirExpr,
    ) -> Result<String, LeanError> {
        let l = self.expr(left)?;
        let (body, r) = self.capture(|w| w.expr(right))?;
        let and = op == TirBinaryOp::And;
        if body.is_empty() {
            return Ok(if and {
                lazy_if(&l, &r, "false")
            } else {
                lazy_if(&l, "true", &r)
            });
        }
        let (head, decided) = if and {
            (format!("if {l} then"), "false")
        } else {
            (format!("if !{l} then"), "true")
        };
        let result = self.fresh("value");
        self.line(&format!("let mut {result} := {decided}"));
        self.line(&head);
        self.out.push_str(&body);
        self.indent += 1;
        self.line(&format!("{result} := {r}"));
        self.indent -= 1;
        Ok(result)
    }

    fn binary(
        &mut self,
        left: &TirExpr,
        op: TirBinaryOp,
        right: &TirExpr,
    ) -> Result<String, LeanError> {
        if matches!(op, TirBinaryOp::And | TirBinaryOp::Or) {
            return self.short_circuit(left, op, right);
        }
        let [mut l, mut r]: [String; 2] = self
            .exprs([left, right])?
            .try_into()
            .expect("two operands give two terms");
        let ordering = matches!(
            op,
            TirBinaryOp::Lt | TirBinaryOp::LtEq | TirBinaryOp::Gt | TirBinaryOp::GtEq
        );
        // An enum is ordered as it is declared, and Lean orders the indices
        // of its constructors so.
        if ordering && matches!(self.tr.tt.get(left.type_id), ResolvedType::Enum { .. }) {
            l = format!("{l}.ctorIdx");
            r = format!("{r}.ctorIdx");
        }
        let boolean = left.type_id == TypeTable::BOOL;
        Ok(match op {
            TirBinaryOp::Add => format!("({l} + {r})"),
            TirBinaryOp::Sub => format!("({l} - {r})"),
            TirBinaryOp::Mul => format!("({l} * {r})"),
            TirBinaryOp::Div => format!("(← Wado.WDiv.div {l} {r})"),
            TirBinaryOp::Mod => format!("(← Wado.WDiv.rem {l} {r})"),
            TirBinaryOp::Eq => format!("({l} == {r})"),
            TirBinaryOp::NotEq => format!("({l} != {r})"),
            TirBinaryOp::Lt => format!("(decide ({l} < {r}))"),
            TirBinaryOp::LtEq => format!("(decide ({l} ≤ {r}))"),
            TirBinaryOp::Gt => format!("(decide ({l} > {r}))"),
            TirBinaryOp::GtEq => format!("(decide ({l} ≥ {r}))"),
            TirBinaryOp::And | TirBinaryOp::Or => unreachable!("short_circuit takes these"),
            TirBinaryOp::BitAnd if boolean => format!("({l} && {r})"),
            TirBinaryOp::BitOr if boolean => format!("({l} || {r})"),
            TirBinaryOp::BitXor if boolean => format!("({l} ^^ {r})"),
            TirBinaryOp::BitAnd => format!("({l} &&& {r})"),
            TirBinaryOp::BitOr => format!("({l} ||| {r})"),
            TirBinaryOp::BitXor => format!("({l} ^^^ {r})"),
            TirBinaryOp::Shl => format!("({l} <<< {r})"),
            TirBinaryOp::Shr => format!("({l} >>> {r})"),
            TirBinaryOp::NotIdentical => {
                return Err(self.refuse("reference identity is not translated"));
            }
        })
    }

    fn cast(&mut self, inner: &TirExpr, target: TypeId) -> Result<String, LeanError> {
        let operand = self.expr(inner)?;
        if inner.type_id == target {
            return Ok(operand);
        }
        let ty = self.ty(target)?;
        let tt = self.tr.tt;
        // A `char` is its scalar value, which every integer cast to or from
        // one keeps: Wado casts only a `u8` to `char`.
        let scalar = |id| is_integer(tt, id) || id == TypeTable::CHAR;
        if scalar(target) && scalar(inner.type_id) {
            Ok(format!("(Wado.cast {operand} : {ty})"))
        } else if is_integer(tt, target) && inner.type_id == TypeTable::BOOL {
            Ok(format!("(Wado.ofBool {operand} : {ty})"))
        } else {
            Err(self.refuse(format!(
                "`{} as {}` is not translated yet",
                tt.name(inner.type_id),
                tt.name(target)
            )))
        }
    }

    /// `builtin::name::<T…>(values…)` as `Wado.Builtin.name (α := T) …
    /// values…`, an action. A type argument the call does not spell, Lean
    /// infers from the values.
    fn builtin(
        &mut self,
        intrinsic: Intrinsic,
        type_args: &[TypeId],
        values: &[String],
    ) -> Result<String, LeanError> {
        assert!(
            type_args.len() <= 2,
            "no builtin takes more type parameters than the prelude names"
        );
        if !PRELUDE_BUILTINS.contains(&intrinsic) {
            return Err(self.refuse(format!(
                "`builtin::{intrinsic}` has no definition in `Wado.Builtin` yet"
            )));
        }
        self.touches_memory |= MEMORY_BUILTINS.contains(&intrinsic);
        let in_allocator = self
            .func
            .is_some_and(|f| f.module_source == ModuleSource::allocator());
        let mut parts = vec![if in_allocator && ALLOCATOR_BUILTINS.contains(&intrinsic) {
            format!("Wado.Allocator.{intrinsic}")
        } else {
            format!("Wado.Builtin.{intrinsic}")
        }];
        if intrinsic == Intrinsic::Realloc {
            parts.push(self.allocator());
        }
        // An array builtin's type parameter is its element, and `Wado.Builtin`
        // takes what the array's slot holds.
        let takes_slots = matches!(
            intrinsic,
            Intrinsic::ArrayGetValue
                | Intrinsic::ArrayGetRef
                | Intrinsic::ArrayLen
                | Intrinsic::ArrayNew
                | Intrinsic::ArraySet
                | Intrinsic::ArrayFill
                | Intrinsic::ArrayCopy
                | Intrinsic::ArrayMove
        );
        for (ty, binder) in type_args.iter().zip(["α", "β"]) {
            let ty = if takes_slots {
                self.tr.slot(*ty, &self.name)?
            } else {
                self.ty(*ty)?
            };
            parts.push(format!("({binder} := {ty})"));
        }
        parts.extend(values.iter().cloned());
        Ok(format!("({})", parts.join(" ")))
    }

    fn call(
        &mut self,
        func: &FunctionRef,
        type_args: &[TypeId],
        args: &[&TirExpr],
    ) -> Result<String, LeanError> {
        if let Some(trap) = self.trap_of(func) {
            return Ok(format!("(← throw .{trap})"));
        }
        let values = self.call_values(args, &[])?;
        if let Some(builtin) = func.intrinsic() {
            // Contracts are checked: the translation means the build that
            // checks the ones a call does not vouch for.
            if builtin == Intrinsic::ContractClause {
                return Ok("true".to_string());
            }
            if builtin == Intrinsic::IsMoved {
                if !self.tr.is_affine_struct(args[0].type_id) {
                    return Err(self
                        .tr
                        .untranslated("a move out of", args[0].type_id, &self.name));
                }
                return Ok(format!("{}.{MOVED}", values[0]));
            }
            return Ok(format!(
                "(← {})",
                self.builtin(builtin, type_args, &values)?
            ));
        }
        let name = self.callee(func);
        let parts: Vec<String> = std::iter::once(name).chain(values).collect();
        Ok(format!("(← {})", parts.join(" ")))
    }

    /// A `String` or `ByteList` literal: a byte array and the length used.
    fn byte_literal(&mut self, bytes: &[u8], type_id: TypeId) -> Result<String, LeanError> {
        let ty = self.ty(type_id)?;
        Ok(format!("(⟨{}, {}⟩ : {ty})", byte_array(bytes), bytes.len()))
    }

    /// How to read the global `name` of `module`. A mutable one lives in
    /// `Mem`, so reading or writing it touches memory.
    fn global(&mut self, module: &ModuleSource, name: &str) -> Result<String, LeanError> {
        let (read, mutable) = self.tr.global(module, name, &self.name)?;
        self.touches_memory |= mutable;
        Ok(read)
    }

    /// The Lean name of the allocator the build selects, the `core:allocator`
    /// function exported as `realloc`, translated first.
    fn allocator(&mut self) -> String {
        let key = self
            .tr
            .functions
            .iter()
            .find(|(key, f)| {
                key.module_source == ModuleSource::allocator()
                    && f.export_name.as_deref() == Some("realloc")
            })
            .map(|(key, _)| key.clone())
            .expect("`select_allocator` exports one allocator as `realloc`");
        self.tr.function(&key);
        self.tr.lean_name(&key)
    }

    /// The Lean name of the function `func` calls, translated first.
    fn callee(&mut self, func: &FunctionRef) -> String {
        let key = FunctionId::from_module_source(&func.module_source, &func.name);
        self.tr.function(&key);
        self.touches_memory |= self.tr.touching_memory.contains(&key);
        self.tr.lean_name(&key)
    }
}

/// Whether `pattern` is one Lean's `match` takes: cases, tuples and bindings.
fn is_structural(pattern: &TirPattern) -> bool {
    match pattern {
        TirPattern::Wildcard | TirPattern::Binding { .. } | TirPattern::Enum { .. } => true,
        TirPattern::Variant { bindings, .. } => bindings.iter().all(is_structural),
        TirPattern::Tuple(elements, false) => elements.iter().all(is_structural),
        TirPattern::Or(alternatives) => alternatives.iter().all(is_structural),
        _ => false,
    }
}

/// `bytes` as a Lean `Array UInt8`: a string literal's where it is plain ASCII
/// text, so the translation stays readable.
fn byte_array(bytes: &[u8]) -> String {
    if bytes
        .iter()
        .all(|b| (b' '..=b'~').contains(b) && !matches!(b, b'"' | b'\\'))
    {
        let text = std::str::from_utf8(bytes).expect("printable ASCII is UTF-8");
        format!("\"{text}\".toUTF8.data")
    } else {
        let items: Vec<String> = bytes.iter().map(u8::to_string).collect();
        format!("#[{}]", items.join(", "))
    }
}

/// The Lean string literal `Mem` keeps the mutable global `name` of `module`
/// under.
fn global_key(module: &ModuleSource, name: &str) -> String {
    let key = FunctionId::from_module_source(module, name).to_string();
    format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The cell `expr` reads or writes, where it is `cell.value`.
fn cell_read<'e>(tt: &TypeTable, expr: &'e TirExpr) -> Option<&'e TirExpr> {
    match &expr.kind {
        TirExprKind::FieldAccess { expr: cell, .. } if tt.is_cell(cell.type_id) => Some(cell),
        _ => None,
    }
}

/// What a value of `ty` refers to, where it is a reference.
fn referent(tt: &TypeTable, ty: TypeId) -> Option<TypeId> {
    match tt.get(ty) {
        ResolvedType::Ref(referent) | ResolvedType::MutRef(referent) => Some(*referent),
        _ => None,
    }
}

/// The fields that reach element `index` of a tuple of `len`, which Lean nests
/// to the right: `(a, b, c)` is `(a, (b, c))`.
fn tuple_path(index: usize, len: usize) -> impl Iterator<Item = String> {
    let first = (index + 1 < len).then(|| "fst".to_string());
    std::iter::repeat_n("snd".to_string(), index).chain(first)
}

fn tuple_field(tuple: &str, index: usize, len: usize) -> String {
    Place {
        root: tuple.to_string(),
        fields: tuple_path(index, len).collect(),
    }
    .read()
}

/// The locals declared outside `body` that it writes, in index order: what a
/// loop over `body` carries from pass to pass.
fn written_outside(body: &TirBlock, tr: &Translator<'_>) -> Vec<u32> {
    let (written, declared) = writes(body, tr);
    let mut outside: Vec<u32> = written
        .into_iter()
        .filter(|index| !declared.contains(index))
        .collect();
    outside.sort_unstable();
    outside
}

/// The locals `body` writes, and those it declares.
fn writes(body: &TirBlock, tr: &Translator<'_>) -> (IndexSet<u32>, IndexSet<u32>) {
    let mut events = Events::new(tr, None);
    events.visit_block(body);
    (events.written_roots(), events.declared)
}

/// The locals evaluating `expr` writes.
fn writes_in(expr: &TirExpr, tr: &Translator<'_>) -> IndexSet<u32> {
    let mut events = Events::new(tr, None);
    events.visit_expr(expr);
    events.written_roots()
}

/// A local given a reference, where [`stale_reference`] asks.
struct Holder {
    local: u32,
    /// Where the value it is given starts and ends running.
    from: usize,
    end: usize,
    /// The first read in `from..=end` of a place it reaches, or `end`: a `&`
    /// taken there sees no write before it. Set by [`Events::settle`].
    at: usize,
    /// The outermost loop around the binding, by index into `Events::loops`:
    /// the reference can live into any later pass of it.
    within: Option<usize>,
    /// The locals its value can carry a reference out of ([`carried_locals`]).
    sources: IndexSet<u32>,
    reaches: IndexSet<Path>,
}

/// What a body does to its places, in the order it does it: the places it
/// writes, the locals it declares, and, given the function, the bindings that
/// hold a reference to a place of a type mutated in place.
struct Events<'w, 'a> {
    tr: &'w Translator<'a>,
    func: Option<&'w TirFunction>,
    at: usize,
    /// Each loop's first and last position.
    loops: Vec<(usize, usize)>,
    open_loops: Vec<usize>,
    /// Each write, at the position after the operands it waits for.
    writes: Vec<(usize, Path)>,
    /// Each read of a local that may take a `&` to it: not one lent `&mut`,
    /// unless the call returns a reference, where it returns.
    reads: Vec<(usize, u32)>,
    /// Each local named, lent or not, just after the innermost statement
    /// naming it that is not a block's tail: a value an argument reads is
    /// consumed only once the call runs, after every later argument.
    uses: Vec<(usize, u32)>,
    /// The `uses` whose statement has not ended.
    open_uses: Vec<usize>,
    lending: bool,
    calls: CallWrites,
    declared: IndexSet<u32>,
    holders: Vec<Holder>,
}

/// What a call that lends places counts as writing.
#[derive(Clone, Copy)]
enum CallWrites {
    /// Each place lent to a `&mut` parameter, whole: what the translation
    /// writes back.
    WholeLent,
    /// The paths [`Translator::param_writes`] finds under each.
    Summarized,
}

impl<'w, 'a> Events<'w, 'a> {
    fn new(tr: &'w Translator<'a>, func: Option<&'w TirFunction>) -> Self {
        Self {
            tr,
            func,
            at: 0,
            loops: Vec::new(),
            open_loops: Vec::new(),
            writes: Vec::new(),
            reads: Vec::new(),
            uses: Vec::new(),
            open_uses: Vec::new(),
            lending: false,
            calls: CallWrites::WholeLent,
            declared: IndexSet::default(),
            holders: Vec::new(),
        }
    }

    fn summarizing(tr: &'w Translator<'a>) -> Self {
        Self {
            calls: CallWrites::Summarized,
            ..Self::new(tr, None)
        }
    }

    fn written_roots(&self) -> IndexSet<u32> {
        self.writes.iter().map(|(_, (root, _))| *root).collect()
    }

    /// Record `local`, bound to `source`, which ran from position `from` on,
    /// as a holder where it holds a reference to a place of a type mutated in
    /// place. A parameter is one too once given another reference.
    fn hold(&mut self, local: u32, source: &TirExpr, from: usize) {
        let Some(func) = self.func else {
            return;
        };
        if self
            .tr
            .holds_shared_reference(func.locals[local as usize].type_id)
        {
            self.record(func, local, source, from);
        }
    }

    /// Record the local `root` as a holder where `value`, which ran from
    /// position `from` on and is stored somewhere inside it, holds a reference
    /// to a place of a type mutated in place, or is one: a `&mut` lends a `&`
    /// to what it refers to.
    fn store(&mut self, root: u32, value: &TirExpr, from: usize) {
        let Some(func) = self.func else {
            return;
        };
        let tt = self.tr.tt;
        let refers = referent(tt, value.type_id).is_some_and(|referent| {
            !tt.may_replace_on_assign(referent) || self.tr.holds_shared_reference(referent)
        });
        if refers || self.tr.holds_shared_reference(value.type_id) {
            self.record(func, root, value, from);
        }
    }

    fn record(&mut self, func: &TirFunction, local: u32, source: &TirExpr, from: usize) {
        self.holders.push(Holder {
            local,
            from,
            end: self.at,
            at: self.at,
            within: self.open_loops.first().copied(),
            sources: carried_locals(self.tr, source),
            reaches: reached(func, self.tr, source).into_iter().collect(),
        });
    }

    /// End the uses the body's tail left open, give each holder what every
    /// holder of a local its value is built from reaches, wherever the walk
    /// met them, then the position it counts from.
    fn settle(&mut self) {
        self.end_uses(0);
        loop {
            let mut grew = false;
            for i in 0..self.holders.len() {
                let inherited: Vec<Path> = self
                    .holders
                    .iter()
                    .filter(|source| self.holders[i].sources.contains(&source.local))
                    .flat_map(|source| source.reaches.iter().cloned())
                    .collect();
                for path in inherited {
                    grew |= self.holders[i].reaches.insert(path);
                }
            }
            if !grew {
                break;
            }
        }
        for holder in &mut self.holders {
            holder.at = self
                .reads
                .iter()
                .filter(|(at, read)| {
                    (holder.from + 1..=holder.end).contains(at)
                        && holder.reaches.iter().any(|(root, _)| root == read)
                })
                .map(|(at, _)| *at)
                .min()
                .unwrap_or(holder.end);
        }
    }

    /// Place the uses opened since `open` after everything their statement
    /// does: a callee reads what it is passed while it writes what it is lent.
    fn end_uses(&mut self, open: usize) {
        self.at += 1;
        for use_index in self.open_uses.split_off(open) {
            self.uses[use_index].0 = self.at;
        }
    }

    /// Visit `expr`'s operands, then take the position its own effect has.
    fn after_operands(&mut self, expr: &TirExpr) -> usize {
        let from = self.at;
        self.walk_expr(expr);
        self.at += 1;
        from
    }
}

impl TirRefVisitor for Events<'_, '_> {
    /// The tail's value is consumed where the block's is, so its uses stay
    /// open to the statement around the block.
    fn visit_block(&mut self, block: &TirBlock) {
        let Some((tail, rest)) = block.stmts.split_last() else {
            return;
        };
        for stmt in rest {
            self.visit_stmt(stmt);
        }
        self.walk_stmt_events(tail);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        let open = self.open_uses.len();
        self.walk_stmt_events(stmt);
        self.end_uses(open);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let TirPattern::Binding { local_index, .. } = pattern {
            self.declared.insert(*local_index);
        }
        self.walk_pattern(pattern);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        self.at += 1;
        if let TirExprKind::Local { index, .. } = &expr.kind {
            self.open_uses.push(self.uses.len());
            self.uses.push((self.at, *index));
        }
        self.visit_expr_events(expr);
    }
}

impl Events<'_, '_> {
    fn walk_stmt_events(&mut self, stmt: &TirStmt) {
        self.at += 1;
        match &stmt.kind {
            // A binding holds its reference once its value has run.
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                self.declared.insert(*local_index);
                let from = self.at;
                self.walk_stmt(stmt);
                if let Some(value) = value {
                    self.hold(*local_index, value, from);
                }
                return;
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                let from = self.at;
                self.walk_stmt(stmt);
                for index in pattern_bindings(pattern) {
                    self.hold(index, value, from);
                }
                return;
            }
            TirStmtKind::Loop { .. } => {
                self.open_loops.push(self.loops.len());
                self.loops.push((self.at, self.at));
                self.walk_stmt(stmt);
                let open = self.open_loops.pop().expect("the loop pushed above");
                self.loops[open].1 = self.at;
                return;
            }
            _ => {}
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr_events(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, value } => {
                let from = self.after_operands(expr);
                if cell_read(self.tr.tt, target).is_some() {
                    return;
                }
                if let Some(path) = place_path(target) {
                    let root = path.0;
                    self.writes.push((self.at, path));
                    if let TirExprKind::Local { index, .. } = &target.kind {
                        self.hold(*index, value, from);
                    } else {
                        self.store(root, value, from);
                    }
                }
                return;
            }
            // A binding holds from the scrutinee's read, which comes before
            // any arm's.
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                let first_write = self.writes.len();
                let from = self.after_operands(expr);
                let bindings: IndexSet<u32> = arms
                    .iter()
                    .flat_map(|arm| pattern_bindings(&arm.pattern))
                    .collect();
                for &index in &bindings {
                    self.hold(index, scrutinee, from);
                }
                // A binding under a `&mut` scrutinee refers into it, so a write
                // to the binding is one to the scrutinee.
                if self.tr.tt.is_mut_ref(scrutinee.type_id)
                    && let Some(path) = place_path(scrutinee)
                    && self.writes[first_write..]
                        .iter()
                        .any(|(_, (root, _))| bindings.contains(root))
                {
                    self.writes.push((self.at, path));
                }
                return;
            }
            TirExprKind::Local { index, .. } if !self.lending => {
                self.reads.push((self.at, *index));
            }
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: lent,
            } if place_path(lent).is_some() => {
                self.lending = true;
                self.walk_expr(expr);
                self.lending = false;
                return;
            }
            // `&mut p`, or a `&mut` parameter passed on, as `lent_place`
            // reads them. Only a call that lends anything has its callee
            // asked, since `$contract_clause` has no declaration to ask. A
            // callee the program lacks is refused where it is called; until
            // then each `&mut` counts.
            TirExprKind::Call { func, args, .. } => {
                let from = self.after_operands(expr);
                let returns_reference = referent(self.tr.tt, expr.type_id).is_some()
                    || self.tr.holds_shared_reference(expr.type_id);
                let lent: Vec<usize> = (0..args.len())
                    .filter(|&i| {
                        matches!(
                            self.tr.tt.get(args[i].expr.type_id),
                            ResolvedType::MutRef(_)
                        )
                    })
                    .collect();
                if !lent.is_empty() {
                    let written = match self.calls {
                        CallWrites::WholeLent => self
                            .tr
                            .mut_params(func)
                            .map(|params| params.into_iter().map(|i| (i, Vec::new())).collect()),
                        CallWrites::Summarized => self.tr.param_writes(func),
                    }
                    .ok();
                    for i in lent {
                        let Some((root, fields)) = place_path(&args[i].expr) else {
                            continue;
                        };
                        // The callee may store any other argument in what it
                        // is lent, where that can hold a reference.
                        if referent(self.tr.tt, args[i].expr.type_id)
                            .is_some_and(|lent| self.tr.holds_shared_reference(lent))
                        {
                            for (j, arg) in args.iter().enumerate() {
                                if j != i {
                                    self.store(root, &arg.expr, from);
                                }
                            }
                        }
                        let under: Vec<&[u32]> = match &written {
                            Some(written) => written
                                .iter()
                                .filter(|(j, _)| *j == i)
                                .map(|(_, under)| under.as_slice())
                                .collect(),
                            None => vec![&[]],
                        };
                        for under in under {
                            let path = (root, [fields.as_slice(), under].concat());
                            self.writes.push((self.at, path));
                        }
                        // A reference the call returns may be into what it
                        // was lent, and is taken where the call returns.
                        if returns_reference {
                            self.reads.push((self.at, root));
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// The first place a `later` argument writes that `hits` picks, as
/// [`Translator::param_writes`] summarizes the calls among them.
fn later_write(
    tr: &Translator<'_>,
    later: &[&TirExpr],
    hits: impl Fn(&Path) -> bool,
) -> Option<Path> {
    later.iter().find_map(|other| {
        let mut events = Events::summarizing(tr);
        events.visit_expr(other);
        events
            .writes
            .into_iter()
            .map(|(_, written)| written)
            .find(|written| hits(written))
    })
}

fn is_param(func: &TirFunction, index: u32) -> bool {
    func.params.iter().any(|p| p.local_index == index)
}

/// The locals `source` reads, or takes a reference into, where it can carry a
/// reference out. A part whose type holds none carries none, whatever it reads,
/// save a place of a type mutated in place: a call takes that without a copy,
/// so the callee can hand back a `&` into it.
fn carried_locals(tr: &Translator<'_>, source: &TirExpr) -> IndexSet<u32> {
    struct Carried<'w, 'a> {
        tr: &'w Translator<'a>,
        locals: IndexSet<u32>,
    }
    impl TirRefVisitor for Carried<'_, '_> {
        fn visit_expr(&mut self, expr: &TirExpr) {
            let ty = expr.type_id;
            let holds = referent(self.tr.tt, ty).is_some() || self.tr.holds_shared_reference(ty);
            if (holds || !self.tr.tt.may_replace_on_assign(ty))
                && let Some((root, _)) = place_path(expr)
            {
                self.locals.insert(root);
            }
            if holds {
                self.walk_expr(expr);
            }
        }
    }
    let mut carried = Carried {
        tr,
        locals: IndexSet::default(),
    };
    carried.visit_expr(source);
    carried.locals
}

/// The places a reference `source` of `func` computes may refer to: the one it
/// names, or else every local it carries out of a type mutated in place, and
/// every reference parameter. A reference local it reads is a holder of its
/// own, which [`stale_reference`] judges.
fn reached(func: &TirFunction, tr: &Translator<'_>, source: &TirExpr) -> Vec<Path> {
    let tt = tr.tt;
    match place_path(source) {
        Some(path) => vec![path],
        None => carried_locals(tr, source)
            .into_iter()
            .filter(|&index| {
                let ty = func.locals[index as usize].type_id;
                match referent(tt, ty) {
                    Some(_) => is_param(func, index),
                    None => !tt.may_replace_on_assign(ty),
                }
            })
            .map(|index| (index, Vec::new()))
            .collect(),
    }
}

/// A local and the field path from it to a place, each field by its index.
type Path = (u32, Vec<u32>);

/// The place `expr` names: a local, or a field path into one, through the
/// references and casts that leave the place as it is.
fn place_path(expr: &TirExpr) -> Option<Path> {
    let expr = expr.unmoved();
    let Some((step, base)) = step(expr) else {
        return local_index(expr).map(|index| (index, Vec::new()));
    };
    match (step, &expr.kind) {
        (Step::Field, TirExprKind::FieldAccess { field_index, .. }) => {
            let mut path = place_path(base)?;
            path.1.push(*field_index);
            Some(path)
        }
        (Step::Ref | Step::MutRef | Step::Deref, _) => place_path(base),
        _ => None,
    }
}

/// A local the compiler binds to `&mut p`, for `p` a local or a field path into
/// one, as drop synthesis expands `builtin::replace`, replaced by `p` wherever
/// it is named. A reference is no type, so no binding the source writes holds
/// one, and the place a path names does not move while the local lives.
#[derive(Default)]
struct LentPlaces {
    places: IndexMap<u32, TirExpr>,
}

impl TirMutVisitor for LentPlaces {
    fn visit_block(&mut self, block: &mut TirBlock) {
        let stmts = std::mem::take(&mut block.stmts);
        for mut stmt in stmts {
            self.visit_stmt(&mut stmt);
            if let TirStmtKind::Let {
                name,
                local_index,
                value: Some(value),
                ..
            } = &stmt.kind
                && is_compiler_minted(name)
                && let TirExprKind::Unary {
                    op: TirUnaryOp::MutRef,
                    expr: place,
                } = &value.kind
                && place_path(place).is_some()
            {
                self.places.insert(*local_index, (**place).clone());
                continue;
            }
            block.stmts.push(stmt);
        }
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Local { index, .. } = &expr.kind
            && let Some(place) = self.places.get(index)
        {
            *expr = place.clone();
            return;
        }
        self.walk_expr(expr);
    }
}

/// Whether two places overlap: one leads into the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.0 == b.0 && (a.1.starts_with(&b.1) || b.1.starts_with(&a.1))
}

/// A local of `func` given a `&` to a place the body writes after it, and
/// named after that write, where that place is of a type mutated in place:
/// Wado's reference sees the write, and the value Lean holds for it does not.
/// Inside a loop around where the `&` was given, a write anywhere in the loop
/// counts as after the `&`; inside a loop around the write, a use anywhere in
/// it counts as after the write. A `&` of a type replaced on assignment is a
/// copy in Wado too, and a parameter's referent is the caller's, which no
/// other path in the body reaches.
fn stale_reference(func: &TirFunction, body: &TirBlock, tr: &Translator<'_>) -> Option<u32> {
    let mut events = Events::new(tr, Some(func));
    events.visit_block(body);
    events.settle();
    let in_loop = |l: usize, at: usize| {
        let (first, last) = events.loops[l];
        (first..=last).contains(&at)
    };
    let written_after = |holder: &Holder, at: usize| {
        at > holder.at || holder.within.is_some_and(|l| in_loop(l, at))
    };
    let used_after = |written_at: usize, used_at: usize| {
        used_at > written_at
            || (0..events.loops.len()).any(|l| in_loop(l, written_at) && in_loop(l, used_at))
    };
    events
        .holders
        .iter()
        .find(|holder| {
            events.writes.iter().any(|(written_at, written)| {
                written_after(holder, *written_at)
                    && holder
                        .reaches
                        .iter()
                        .any(|reached| overlaps(reached, written))
                    && events.uses.iter().any(|(used_at, local)| {
                        *local == holder.local && used_after(*written_at, *used_at)
                    })
            })
        })
        .map(|holder| holder.local)
}

/// The locals `pattern` binds.
fn pattern_bindings(pattern: &TirPattern) -> IndexSet<u32> {
    struct Bindings(IndexSet<u32>);
    impl TirRefVisitor for Bindings {
        fn visit_pattern(&mut self, pattern: &TirPattern) {
            if let TirPattern::Binding { local_index, .. } = pattern {
                self.0.insert(*local_index);
            }
            self.walk_pattern(pattern);
        }
    }
    let mut bindings = Bindings(IndexSet::default());
    bindings.visit_pattern(pattern);
    bindings.0
}

/// Finds a statement `pick` picks.
struct StmtFinder {
    pick: fn(&TirStmtKind) -> bool,
    found: bool,
}

impl TirRefVisitor for StmtFinder {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.found |= (self.pick)(&stmt.kind);
        self.walk_stmt(stmt);
    }
}

/// Whether a `return`, `break` or `continue` stands anywhere in `expr`.
fn contains_jump(expr: &TirExpr) -> bool {
    let mut finder = StmtFinder {
        pick: |kind| {
            matches!(
                kind,
                TirStmtKind::Return { .. } | TirStmtKind::Break { .. } | TirStmtKind::Continue
            )
        },
        found: false,
    };
    finder.visit_expr(expr);
    finder.found
}

/// Whether `pattern` binds every part of what it matches, so the Lean pattern
/// is also a term that rebuilds it.
fn binds_every_part(pattern: &TirPattern) -> bool {
    match pattern {
        TirPattern::Binding { .. } | TirPattern::Enum { .. } => true,
        TirPattern::Variant {
            bindings,
            payload_type,
            ..
        } => {
            *payload_type == TypeTable::UNIT
                || matches!(bindings.as_slice(), [one] if binds_every_part(one))
        }
        TirPattern::Tuple(elements, false) => elements.iter().all(binds_every_part),
        _ => false,
    }
}

/// Whether a `return` stands anywhere in `block`.
fn contains_return(block: &TirBlock) -> bool {
    let mut finder = StmtFinder {
        pick: |kind| matches!(kind, TirStmtKind::Return { .. }),
        found: false,
    };
    finder.visit_block(block);
    finder.found
}

/// Whether a `return` stands inside a loop of `body`.
fn returns_from_loop(body: &TirBlock) -> bool {
    struct Finder(bool);
    impl TirRefVisitor for Finder {
        fn visit_stmt(&mut self, stmt: &TirStmt) {
            if let TirStmtKind::Loop { body } = &stmt.kind {
                self.0 |= contains_return(body);
            } else {
                self.walk_stmt(stmt);
            }
        }
    }
    let mut finder = Finder(false);
    finder.visit_block(body);
    finder.0
}

/// `if condition then a else b`, running `a` or `b` only on its own side. A
/// nested action (`(← …)`) lifts to its nearest `do`, so a side that holds one
/// gets a `do` of its own.
fn lazy_if(condition: &str, then_value: &str, else_value: &str) -> String {
    if then_value.contains('←') || else_value.contains('←') {
        format!("(← if {condition} then (do pure {then_value}) else (do pure {else_value}))")
    } else {
        format!("(if {condition} then {then_value} else {else_value})")
    }
}

/// Whether `block` ends where control cannot pass on, after which Lean takes
/// a statement for dead code.
fn ends_in_jump(block: &TirBlock) -> bool {
    block.stmts.last().is_some_and(|s| match &s.kind {
        TirStmtKind::Return { .. } | TirStmtKind::Break { .. } | TirStmtKind::Continue => true,
        TirStmtKind::Expr(expr) => expr.type_id == TypeTable::NEVER,
        _ => false,
    })
}

/// An `if` with no `else` computes nothing, so a block ending in one ends in a
/// statement.
fn is_if_without_else(expr: &TirExpr) -> bool {
    matches!(
        expr.kind,
        TirExprKind::If {
            else_branch: None,
            ..
        }
    )
}

fn expr_kind(kind: &TirExprKind) -> String {
    let debug = format!("{kind:?}");
    let head: String = debug.chars().take_while(|c| c.is_alphanumeric()).collect();
    format!("`{head}`")
}
