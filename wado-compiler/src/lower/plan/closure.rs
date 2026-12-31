use std::cell::RefCell;
use std::rc::Rc;

use crate::OptOverrides;
use crate::call_args::CallArgs;
use crate::compiler_item::{CompilerItem, FormatterField};
use crate::compiler_trace;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::lexer::WILDCARD;

use crate::ast::Visibility;
use crate::module_source::ModuleSource;
use crate::name::{
    CONTEXT_LOCAL, FqTraitName, FqTypeName, LocalMethodName, closure_call_method_info,
    closure_call_name, closure_capture_field, closure_functor_struct_name, discarded_param_name,
    functor_specialization_suffix, mangle_local_method,
};
use crate::tir::{
    CallArg, CaptureSource, ClosureFunctor, FunctionKind, FunctionRef, InlineHint, LetStorage,
    ResolvedType, StructDef, TirBlock, TirCapture, TirExpr, TirExprKind, TirField, TirFunction,
    TirLocal, TirParam, TirPattern, TirStmt, TirStmtKind, TirStruct, TirStructField, TirUnaryOp,
    TypeId, capture_at, capture_source_locals, field_access,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor, shift_locals};
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::unparse::unparse_tir_closure_source;

use super::value_copy::funcset::FuncKeyMap;
use crate::{hashmap, tir};

/// The `Formatter` facts a synthesized format body is written against, read
/// from the registry once per functor.
struct FormatterFacts {
    fq: FqTypeName,
    mut_ref: TypeId,
    string_type: TypeId,
    write_literal: String,
}

impl FormatterFacts {
    fn of(type_table: &mut TypeTable) -> Self {
        let fq = type_table.compiler_struct_fq_name(CompilerItem::Formatter);
        let formatter_type = {
            let def = type_table.require_compiler_item_def(CompilerItem::Formatter);
            type_table.make_struct(StructDef::Decl(def))
        };
        Self {
            fq,
            mut_ref: type_table.make_mut_ref(formatter_type),
            string_type: type_table.make_compiler_struct(CompilerItem::String),
            write_literal: type_table
                .compiler_items()
                .method_name(CompilerItem::FormatterWriteLiteral)
                .to_string(),
        }
    }
}

/// Records that a parameter of a synthesized fn-param-specialized callee has
/// been specialized to a functor type. The translator retags the param's `Local`
/// reads to `&$Closure_N`, rewrites its `IndirectCall`s into `$call` method
/// calls, and wraps it in `ClosureToCanonical` wherever it feeds a slot still
/// expecting the canonical `fn(…)` shape.
pub struct SpecializedLocal {
    pub local_index: u32,
    pub functor_id: u32,
    pub functor_ref_type: tir::TypeId,
}

/// Result of closure planning. `functor_infos` populates
/// `NirPackage::closure_functors` — the per-functor metadata (struct name,
/// `$call` body, captures, canonical signature) the optimizer inlines against —
/// and `specialized_locals` lists each synthesized callee's params re-bound to
/// functor types. See [`SpecializedLocal`].
pub struct ClosurePlan {
    pub functor_infos: Vec<ClosureFunctor>,
    pub specialized_locals: IndexMap<(ModuleSource, String), Vec<SpecializedLocal>>,
    /// Functors safe to pass as `&$Closure_N` directly (analysed by
    /// `ClosureSafetyAnalyzer`). The fold emits a raw `StructLiteral`
    /// for these and a `ClosureToCanonical` wrap for the rest.
    pub specializable: IndexSet<u32>,
    /// Each generated `$call` method's own environment: the `self` local and its
    /// type. A nested closure built inside one reads through it whatever its
    /// parent also only reached by capture.
    pub call_method_envs: IndexMap<(ModuleSource, String), (u32, TypeId)>,
}

/// Run the closure planner.
///
/// TIR-mutating: rewrites `Closure` / `FuncRef` / `Capture` /
/// `IndirectCall` nodes in place, generates `$Closure_N` functor
/// structs and `$call` methods, and produces specialized callees for
/// fn-typed parameters. Remaining `Closure` nodes survive in TIR until
/// the translator emits `ExprKind::ClosureToCanonical` from them.
pub fn plan(flat: &mut FlatPackage, opt: &OptOverrides) -> ClosurePlan {
    let max_large_callee_clones = opt
        .closure_specializations
        .unwrap_or(MAX_LARGE_CALLEE_CLONES);
    let mut closure_lowerer = ClosureLowerer::new(max_large_callee_clones);
    closure_lowerer.lower_module(flat);
    ClosurePlan {
        functor_infos: std::mem::take(&mut closure_lowerer.functor_infos),
        specialized_locals: std::mem::take(&mut closure_lowerer.specialized_locals),
        specializable: std::mem::take(&mut closure_lowerer.specializable),
        call_method_envs: std::mem::take(&mut closure_lowerer.call_method_envs),
    }
}

/// `1` for instance methods (those whose first parameter is named `self`),
/// `0` otherwise. Used to convert a 0-based call-site argument index into
/// the corresponding 0-based parameter / local index inside the callee.
fn self_param_offset(callee: &TirFunction) -> u32 {
    u32::from(callee.takes_self())
}

/// Build the canonical signature string for a closure, e.g.
/// `"|i32, String| -> bool"`. Used as the body of
/// `$Closure_N^Inspect::inspect` so the per-literal Inspect output
/// matches WEP: Inspect (Debug Output) regardless of how the closure
/// is later dispatched (specialized or canonical).
fn format_closure_signature(
    params: &[TirLocal],
    return_type: TypeId,
    type_table: &TypeTable,
) -> String {
    let param_names: Vec<String> = type_table
        .written_params(params, |p| p.type_id)
        .iter()
        .map(|p| type_table.name(p.type_id))
        .collect();
    let ret_name = type_table.name(return_type);
    format!("|{}| -> {}", param_names.join(", "), ret_name)
}

/// The environment of the frame a functor literal is built in: the `self` local
/// and its type. `None` in a plain function, which has none.
type EnclosingSelf = Option<(u32, TypeId)>;

/// `self.$capture_<slot>`, read off the environment `enclosing_self` describes.
fn read_capture_slot(
    enclosing_self: (u32, TypeId),
    slot: u32,
    value_type: TypeId,
    span: Span,
    type_table: &TypeTable,
) -> TirExpr {
    let (self_index, self_type) = enclosing_self;
    let self_expr = TirExpr::new(
        TirExprKind::Local {
            index: self_index,
            name: "self".to_string(),
        },
        self_type,
        span,
    );
    field_access(self_expr, slot, value_type, span, type_table)
}

/// The expression filling one `$capture_<i>` field.
fn capture_field_value(
    cap: &TirCapture,
    enclosing_self: EnclosingSelf,
    span: Span,
    type_table: &TypeTable,
) -> TirExpr {
    match cap.source {
        CaptureSource::Local(index) => TirExpr::new(
            TirExprKind::Local {
                index,
                name: cap.name.clone(),
            },
            cap.type_id,
            span,
        ),
        CaptureSource::Capture(slot) => {
            let Some(enclosing_self) = enclosing_self else {
                unreachable!(
                    "at {}: capture `{}` reads slot {slot} of an enclosing environment, \
                     but the frame building the functor has none",
                    span.location(),
                    cap.name,
                );
            };
            read_capture_slot(enclosing_self, slot, cap.type_id, span, type_table)
        }
    }
}

/// Build the `$capture_<i>` struct-field list for a functor literal from the
/// closure's captures.
fn build_capture_fields(
    captures: &[TirCapture],
    enclosing_self: EnclosingSelf,
    span: Span,
    type_table: &TypeTable,
) -> Vec<TirStructField> {
    captures
        .iter()
        .enumerate()
        .map(|(i, cap)| TirStructField {
            value: capture_field_value(cap, enclosing_self, span, type_table),
            field_index: i as u32,
        })
        .collect()
}

/// Build the mangled-name suffix appended to a callee that has been specialised
/// over the listed functor struct types, each with its module: two modules may
/// hold a closure in functions of one name.
fn build_functor_suffix(functor_types: &[(u32, TypeId)], type_table: &TypeTable) -> String {
    functor_specialization_suffix(
        functor_types
            .iter()
            .map(|(_, tid)| type_table.fq_type_name(*tid).to_mangled()),
    )
}

/// Pad raw call args out to a `CallArg` list whose `is_mut` flags match
/// the `$call` method's parameter list (skipping `self`). Extra args
/// beyond the parameter list default to `is_mut = false`.
fn make_call_method_args(args: Vec<TirExpr>, call_method: &TirFunction) -> Vec<CallArg> {
    let params_is_mut: Vec<bool> = call_method
        .params
        .iter()
        .skip(1)
        .map(|p| p.is_mut)
        .collect();
    args.into_iter()
        .zip(params_is_mut.into_iter().chain(std::iter::repeat(false)))
        .map(|(e, is_mut)| CallArg::new(e, is_mut))
        .collect()
}

/// Build a `LocalMethodName` for a specialised method by appending the
/// functor suffix to the original method's full name. The `method_type_args`
/// are emptied because the type args have already been baked into the
/// method name.
fn build_specialized_method_info(info: &LocalMethodName, functor_suffix: &str) -> LocalMethodName {
    LocalMethodName {
        method_name: format!("{}{}", info.full_method_name(), functor_suffix),
        method_type_args: Vec::new(),
        is_ref_impl: false,
        ..info.clone()
    }
}

/// Snapshot taken in Phase 1 for the functor-generation pass. `body` is a
/// deep clone so the original AST can be mutated in place by later passes
/// without disturbing the synthesised `$call` body. The body is also
/// re-unparsed by `generate_functor_items` to bake the per-literal source
/// string into `$Closure_N^Inspect::inspect` under the alternate flag.
#[derive(Debug, Clone)]
struct CollectedClosure {
    id: u32,
    /// The module of the function holding the closure.
    module_source: ModuleSource,
    /// The functor's name, unique in that module.
    struct_name: String,
    params: Vec<TirLocal>,
    body: TirExpr,
    /// What the Inspect source reads a body binding's mutability from.
    body_locals: Vec<TirLocal>,
    captures: Vec<TirCapture>,
    /// `body.type_id`, retained for closures whose `func_type_id` resolves
    /// to a non-Function (a fallback path in `generate_functor_items`).
    return_type: TypeId,
    /// The closure expression's own type — a `fn(...)` type that carries
    /// the canonical return type even when the body is a Block expr.
    func_type_id: TypeId,
    span: Span,
    /// Closure-scope address-taken locals (closure-local indices).
    /// Shifted by +1 onto `$call` to make room for `self`.
    address_taken_locals: hashmap::IndexSet<u32>,
}

/// Signature of a top-level function or impl method, used by Phase 0 to
/// turn a bare `FuncRef` into a forwarding zero-capture closure.
struct FuncSig {
    params: Vec<(String, TypeId)>,
    return_type: TypeId,
}

impl FuncSig {
    /// The signature of a generic function with no body, read as a value of the
    /// function type `value_type`. No instance states one: its call carries the
    /// type arguments. The handler context is the value's own, never passed on.
    fn of_bodyless_generic(value_type: TypeId, type_table: &TypeTable) -> Self {
        let ResolvedType::Function {
            params,
            return_type,
            ..
        } = type_table.get(value_type)
        else {
            unreachable!("a function read as a value has a function type");
        };
        let context = type_table.context();
        Self {
            params: params
                .iter()
                .filter(|&&ty| Some(ty) != context)
                .enumerate()
                .map(|(i, &ty)| (discarded_param_name(i), ty))
                .collect(),
            return_type: *return_type,
        }
    }
}

/// Identifies a specialised callee: its defining module and name plus the
/// functor struct type bound at each fn-type parameter. Dedup key (Phase
/// 2.5) and call-site lookup key (Phase 3). The module qualifies the name so
/// same-named functions from different modules don't collide.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FnParamSpecializationKey {
    callee_module: ModuleSource,
    callee_name: String,
    functor_types: Vec<(u32, TypeId)>,
}

/// The function a specialization copies, by module and name.
type Callee = (ModuleSource, String);

impl FnParamSpecializationKey {
    fn callee(&self) -> Callee {
        (self.callee_module.clone(), self.callee_name.clone())
    }
}

/// A clone a call asks for.
#[derive(Clone)]
struct SpecializationRequest {
    key: FnParamSpecializationKey,
    /// Whether the call runs in a loop, its own body's or one of a clone
    /// passing its closure on.
    in_loop: bool,
}

/// A callee with more locals than this is large: compiling a copy of it costs
/// more than the calls its closure parameter saves. At 10 `gale/generate`
/// takes 1% more fuel; at 30 no fuel benchmark moves.
const LARGE_CALLEE_LOCALS: u32 = 30;

/// How many clones a large callee gets for calls outside any loop, where
/// [`crate::OptOverrides::closure_specializations`] sets no other count.
const MAX_LARGE_CALLEE_CLONES: usize = 4;

/// Lowers each closure to a `$Closure_N` struct of its captures plus a `$call`
/// method holding the transformed body, so the literal becomes a `StructLiteral`,
/// a `Capture` becomes a field access on `self`, and a known `IndirectCall`
/// becomes `callee.$call(args)`. Applied only to closures bound to a local and
/// called directly; one passed as an argument goes through fn-param specialization.
struct ClosureLowerer {
    /// Counter for the Phase 1 walk. Each visited `Closure` has its
    /// `functor_id` populated from this — that ID is the stable index
    /// every later pass uses to look up its `ClosureFunctor`.
    next_closure_id: u32,
    collected_closures: Vec<CollectedClosure>,
    /// Indexed by `functor_id`. Taken out of `ClosureLowerer` by
    /// [`plan`] and handed to [`ClosurePlan::functor_infos`], where the
    /// translator reads it to populate `NirPackage::closure_functors`
    /// (the optimizer uses that for `$call`-body inlining).
    functor_infos: Vec<ClosureFunctor>,
    /// Per-function map (cleared between functions) recording which locals
    /// hold which closure. Read by Phase 2 (safety analysis) and Phase 3
    /// (IndirectCall→method call + `update_local_types`).
    local_to_closure: IndexMap<u32, u32>,
    /// Locals that are fn-params already declared `&$Closure_N`. They hold a
    /// bare functor without being `specializable`, which is keyed by closure.
    functor_param_locals: IndexSet<u32>,
    /// Closure IDs safe for direct specialisation (the closure is stored
    /// in a local and only used by direct calls). Non-specialisable ones
    /// route through `ClosureToCanonical` instead.
    specializable: IndexSet<u32>,
    generated_structs: Vec<TirStruct>,
    generated_functions: Vec<Rc<RefCell<TirFunction>>>,
    fn_param_specializations: IndexMap<FnParamSpecializationKey, String>,
    /// For each synthesized fn-param-specialized callee, the locals
    /// that were re-bound from `fn(...)` to functor types. The
    /// translator consumes this map via `ClosurePlan::specialized_locals`
    /// to rewrite call sites and `Local` reads inside the specialized
    /// callee body.
    specialized_locals: IndexMap<(ModuleSource, String), Vec<SpecializedLocal>>,
    /// Handed to [`ClosurePlan::call_method_envs`]; see it.
    call_method_envs: IndexMap<(ModuleSource, String), (u32, TypeId)>,
    /// See [`MAX_LARGE_CALLEE_CLONES`].
    max_large_callee_clones: usize,
}

impl ClosureLowerer {
    fn new(max_large_callee_clones: usize) -> Self {
        Self {
            max_large_callee_clones,
            next_closure_id: 0,
            collected_closures: Vec::new(),
            functor_infos: Vec::new(),
            local_to_closure: IndexMap::default(),
            functor_param_locals: IndexSet::default(),
            specializable: IndexSet::default(),
            generated_structs: Vec::new(),
            generated_functions: Vec::new(),
            fn_param_specializations: IndexMap::default(),
            specialized_locals: IndexMap::default(),
            call_method_envs: IndexMap::default(),
        }
    }

    /// Lower all closures in a module
    fn lower_module(&mut self, flat: &mut FlatPackage) {
        // Phase 0: Convert FuncRef used as values to zero-capture Closures.
        // Named functions used as values (e.g., `&double` or `double` passed to fn-type params)
        // need to become Closure nodes so the existing closure pipeline handles them.
        self.convert_func_refs_to_closures(flat);

        // Phase 1: collect all closures and assign each a stable `functor_id`.
        //
        // The ID is written onto the `Closure` expression node itself, so every
        // later pass reads it directly off the AST. This avoids fragile
        // counter walks that have to re-traverse the module in lockstep with
        // the original collection order — counters break the moment we
        // introduce additional walks (e.g. the generated `$call` methods) or
        // skip a sub-tree.
        self.next_closure_id = 0;
        self.collected_closures.clear();

        let func_refs: Vec<_> = flat.functions.clone();
        for func_rc in &func_refs {
            let func = &mut *func_rc.borrow_mut();
            if let Some(body) = &mut func.body {
                CollectClosuresVisitor {
                    module_source: &func.module_source,
                    holder: &func.name,
                    next_index: 0,
                    next_closure_id: &mut self.next_closure_id,
                    collected_closures: &mut self.collected_closures,
                }
                .visit_block(body);
            }
        }

        // Generate functor structs and $call methods. Each `$call` body is
        // a clone of the closure body taken AFTER `collect_closures_in_block`
        // assigned IDs to nested closures, so those clones carry the same
        // stable functor IDs as the originals.
        let callbacks = callback_signatures(&func_refs, &flat.type_table.borrow());
        self.generate_functor_items(&callbacks, &mut flat.type_table.borrow_mut());

        // Phase 2: analyse which closures are safe to specialise. Reads
        // `functor_id` directly off the Closure node — no counter.
        let type_table = flat.type_table.borrow();
        for func_rc in &func_refs {
            let func = func_rc.borrow();
            if let Some(body) = &func.body {
                self.local_to_closure.clear();
                ClosureSafetyAnalyzer {
                    local_to_closure: &mut self.local_to_closure,
                    specializable: &mut self.specializable,
                    type_table: &type_table,
                    in_callee_position: false,
                }
                .visit_block(body);
            }
        }
        drop(type_table);

        // Phase 2.5: Generate specialized functions for fn-param monomorphization.
        // For closures passed as fn-type arguments, generate specialized callees.
        self.generate_fn_param_specializations(&func_refs, &mut flat.type_table.borrow_mut());

        // Phase 3: lower closure call sites. We walk the generated `$call`
        // methods alongside the original module functions because a nested
        // closure's body was cloned into its parent's `$call` and that
        // copy still contains call sites that need lowering. Each function
        // gets a fresh `local_to_closure` map (keyed by per-function local
        // indices). `ClosureCallSiteLowerer` deliberately does NOT recurse
        // into Closure bodies — those are visited via the corresponding
        // `$call` method.
        let lowered_funcs: Vec<_> = func_refs
            .iter()
            .cloned()
            .chain(self.generated_functions.iter().cloned())
            .collect();
        let self_offsets: IndexMap<(ModuleSource, String), u32> = lowered_funcs
            .iter()
            .map(|f| {
                let f = f.borrow();
                (
                    (f.module_source.clone(), f.name.clone()),
                    self_param_offset(&f),
                )
            })
            .collect();
        // Each `$call` method's own environment, taken from the functor that
        // generated it rather than from any naming convention.
        self.call_method_envs = self
            .functor_infos
            .iter()
            .map(|f| {
                let call_method = f.call_method.borrow();
                let receiver = call_method
                    .params
                    .first()
                    .filter(|p| p.name == "self")
                    .expect("a `$call` method's first parameter is `self`");
                (
                    (call_method.module_source.clone(), call_method.name.clone()),
                    (receiver.local_index, f.ref_type_id),
                )
            })
            .collect();
        let functor_of_struct: IndexMap<TypeId, u32> = self
            .functor_infos
            .iter()
            .map(|f| (f.struct_type_id, f.id))
            .collect();

        for func_rc in &lowered_funcs {
            let mut func = func_rc.borrow_mut();
            let enclosing_self = self
                .call_method_envs
                .get(&(func.module_source.clone(), func.name.clone()))
                .copied();
            // Snapshot param `(local_index, type_id)` so the seed pass
            // can run while `func.body` is borrowed mutably.
            let param_locals: Vec<(u32, TypeId)> = func
                .params
                .iter()
                .map(|p| (p.local_index, p.type_id))
                .collect();
            if let Some(body) = &mut func.body {
                self.local_to_closure.clear();
                self.functor_param_locals.clear();
                let mut tt = flat.type_table.borrow_mut();
                self.seed_local_to_closure_from_params(&param_locals, &functor_of_struct, &tt);
                ClosureCallSiteLowerer {
                    local_to_closure: &mut self.local_to_closure,
                    specializable: &self.specializable,
                    functor_param_locals: &self.functor_param_locals,
                    functor_infos: &self.functor_infos,
                    fn_param_specializations: &self.fn_param_specializations,
                    type_table: &mut tt,
                    self_offsets: &self_offsets,
                    enclosing_self,
                }
                .visit_block(body);
            }
            self.update_local_types(&mut func);
        }

        // Remaining `Closure` nodes (those not turned into
        // `StructLiteral` at a specialized `Let` site) are now
        // rewritten by the TIR → NIR translator's `Closure` arm using
        // `ClosurePlan::functor_infos`, which produces
        // `ExprKind::ClosureToCanonical` directly.

        // Functor metadata stays on `self.functor_infos`; the planner
        // moves it directly into `ClosurePlan` instead of staging it
        // on `FlatPackage`.

        // Add ALL generated structs and functions to the module
        flat.structs
            .extend(std::mem::take(&mut self.generated_structs));
        flat.functions
            .extend(std::mem::take(&mut self.generated_functions));
    }

    /// Convert `FuncRef` nodes (used as values, not in call func positions) to
    /// zero-capture `Closure` nodes. This enables named functions to be passed as function-type
    /// arguments (e.g., `apply(double, 21)` or `apply(&double, 21)`).
    fn convert_func_refs_to_closures(&self, flat: &mut FlatPackage) {
        // Every module's functions are in the flattened package, so one map
        // covers imported function refs like `&println` from `core:cli`. Two
        // modules may each declare a function of one name.
        let mut func_sigs: FuncKeyMap<FuncSig> = FuncKeyMap::default();
        for func_rc in &flat.functions {
            let func = func_rc.borrow();
            func_sigs.insert(
                func.module_source.clone(),
                func.name.clone(),
                FuncSig {
                    params: func
                        .params
                        .iter()
                        .map(|p| (p.name.clone(), p.type_id))
                        .collect(),
                    return_type: func.return_type,
                },
            );
        }

        let mut type_table = flat.type_table.borrow_mut();
        let mut rewriter = FuncRefToClosureRewriter {
            func_sigs: &func_sigs,
            type_table: &mut type_table,
        };
        flat.visit_bodies_mut(&mut rewriter);
    }

    /// Seed `local_to_closure` for every parameter declared `&$Closure_N` by
    /// fn-param specialisation. These are not `let`-bound, so the safety
    /// analyser never adds them, and without this the inspect-redirect misses
    /// them: `f.Fn^Inspect::inspect` would reach the canonical-vtable dispatch,
    /// where `ref.cast` to `$canonical_inspectable_base` traps on a functor.
    fn seed_local_to_closure_from_params(
        &mut self,
        param_locals: &[(u32, TypeId)],
        functor_of_struct: &IndexMap<TypeId, u32>,
        type_table: &TypeTable,
    ) {
        for (local_index, type_id) in param_locals {
            let bare = type_table.peel_spelled_refs(*type_id);
            if let Some(closure_id) = functor_of_struct.get(&bare) {
                self.local_to_closure.insert(*local_index, *closure_id);
                self.functor_param_locals.insert(*local_index);
            }
        }
    }

    fn update_local_types(&self, func: &mut TirFunction) {
        // For each local that stored a closure and was transformed to a struct,
        // update its type from function type to struct type
        for (local_idx, closure_id) in &self.local_to_closure {
            if self.specializable.contains(closure_id)
                && let Some(local) = func.locals.get_mut(*local_idx as usize)
            {
                // Functors are reference types
                local.type_id = self.functor_infos[*closure_id as usize].ref_type_id;
            }
        }
    }

    fn generate_functor_items(
        &mut self,
        callbacks: &IndexSet<Signature>,
        type_table: &mut TypeTable,
    ) {
        // Sort by id so `functor_infos[id]` is the functor with that id —
        // every later pass uses index-by-id lookups.
        //
        // Move out of `self.collected_closures` to dodge a long borrow:
        // the loop body needs `&mut self` to push to `generated_structs`
        // and `functor_infos`. The list isn't read after this pass.
        let mut collected_closures = std::mem::take(&mut self.collected_closures);
        collected_closures.sort_by_key(|c| c.id);
        for collected in &collected_closures {
            // `collected.body.type_id` is unreliable for block bodies
            // (it's the block's type, not the closure's), so prefer the
            // function type's return slot when available.
            let return_type = match type_table.get(collected.func_type_id) {
                ResolvedType::Function { return_type, .. } => *return_type,
                _ => collected.return_type,
            };

            let CollectedClosure {
                module_source,
                struct_name,
                ..
            } = collected;
            // A closure environment names no declaration — lowering mints it
            // — so its head is the shape, under the name lowering assigns.
            let head = StructDef::Anon(
                type_table.intern_synthetic_struct(module_source.clone(), struct_name.clone()),
            );
            let struct_type_id = type_table.make_struct(head);

            let fields: Vec<TirField> = collected
                .captures
                .iter()
                .enumerate()
                .map(|(i, cap)| {
                    TirField::plain(
                        closure_capture_field(i as u32),
                        Visibility::Private,
                        cap.type_id,
                        i as u32,
                        collected.span,
                    )
                })
                .collect();
            type_table.name_synthetic_fields(head, fields.iter().map(|f| f.name.clone()));

            self.generated_structs.push(TirStruct {
                def: head,
                type_args: Vec::new(),
                name: struct_name.clone(),
                module_source: module_source.clone(),
                visibility: Visibility::Private,
                type_params: Vec::new(),
                monomorph_info: None,
                fields,
                span: collected.span,
                wire_name_policy: None,
                doc: None,
            });

            // Use a qualified name to avoid collisions in the inliner's
            // candidate map. `LocalMethodName` stays unqualified so codegen
            // re-mangles it consistently with other methods.
            let qualified_method_name = closure_call_name(module_source, struct_name);
            // The call may write through a `&mut` the functor holds, which a
            // `&` to the functor does not grant.
            let writes_captures = collected
                .captures
                .iter()
                .any(|cap| type_table.reaches_mut_ref(cap.type_id));
            let self_ref_type = if writes_captures {
                type_table.make_mut_ref(struct_type_id)
            } else {
                type_table.make_ref(struct_type_id)
            };

            let call_params: Vec<TirLocal> = collected
                .params
                .iter()
                .enumerate()
                .map(|(i, param)| TirLocal {
                    name: if param.name == WILDCARD {
                        discarded_param_name(i)
                    } else {
                        param.name.clone()
                    },
                    ..param.clone()
                })
                .collect();
            let mut params = Vec::with_capacity(1 + call_params.len());
            params.push(TirParam {
                name: "self".to_string(),
                type_id: self_ref_type,
                local_index: 0,
                is_mut: false,
                span: collected.span,
            });
            for (i, param) in call_params.iter().enumerate() {
                params.push(TirParam {
                    name: param.name.clone(),
                    type_id: param.type_id,
                    local_index: (i + 1) as u32,
                    is_mut: param.is_mut,
                    span: collected.span,
                });
            }

            // Make room for the synthetic `self` first: the rewrite below
            // introduces a `self` read at local 0, which no shift may move.
            let mut transformed_body = collected.body.clone();
            shift_locals(&mut transformed_body, 1);
            CaptureRewriter {
                captures: &collected.captures,
                self_ref_type,
                self_span: collected.span,
                type_table,
            }
            .visit_expr(&mut transformed_body);

            // Keep a block body's statements as-is so a `Return` inside survives
            // — the inliner rewrites `Return` into `Break` only at statement
            // level. A single-expression body that reified into a Block leaves
            // its value in the trailing `Expr` statement; promote it to a
            // `Return` or wir_build drops it as a bare statement. A written
            // block body is typed `()` or `!`: it returns only through `return`.
            let body_stmts = match &transformed_body.kind {
                TirExprKind::Block(block) => {
                    let mut stmts = block.stmts.clone();
                    if !matches!(transformed_body.type_id, TypeTable::UNIT | TypeTable::NEVER)
                        && let Some(last) = stmts.last_mut()
                        && let TirStmtKind::Expr(value) = &last.kind
                    {
                        *last = TirStmt::new(
                            TirStmtKind::Return {
                                value: Some(value.clone()),
                            },
                            last.span,
                        );
                    }
                    stmts
                }
                _ if return_type == TypeTable::UNIT => vec![TirStmt::new(
                    TirStmtKind::Expr(transformed_body),
                    collected.span,
                )],
                _ => vec![TirStmt::new(
                    TirStmtKind::Return {
                        value: Some(transformed_body),
                    },
                    collected.span,
                )],
            };

            let body_block = TirBlock::new(body_stmts, collected.span);

            // Locals layout: 0=self, 1..=params.len()=closure params,
            // then any further locals introduced by `Let`s in the body.
            let param_count = 1 + call_params.len() as u32;
            let mut locals: Vec<TirLocal> = Vec::with_capacity(param_count as usize);
            locals.push(TirLocal {
                name: "self".to_string(),
                type_id: self_ref_type,
                is_mut: false,
                span: Span::default(),
            });
            locals.extend(call_params.iter().cloned());

            let mut body_locals: Vec<(u32, TypeId)> = Vec::new();
            let mut assigned: Vec<(u32, TypeId)> = Vec::new();
            LocalCollector {
                locals: &mut body_locals,
                assigned: &mut assigned,
            }
            .visit_block(&body_block);
            let mut declared: IndexMap<u32, TypeId> = IndexMap::default();
            for &(idx, type_id) in &body_locals {
                let first = *declared.entry(idx).or_insert(type_id);
                assert!(
                    first == type_id,
                    "a closure body declares each local with one type: local {idx} is {:?} and {:?}",
                    type_table.get(first),
                    type_table.get(type_id),
                );
            }
            body_locals.extend(
                assigned
                    .into_iter()
                    .filter(|(idx, _)| !declared.contains_key(idx)),
            );

            // Body locals use synthetic placeholders here; `wir_build`
            // recovers source names from `TirFunction::locals[idx].name`.
            body_locals.sort_by_key(|(idx, _)| *idx);
            for (idx, type_id) in &body_locals {
                if *idx >= param_count {
                    // Pad sparse indices so the slot the body uses lands at the
                    // right index. Padding is never read or written, hence
                    // `Unit` — `Unknown` would say inference failed.
                    while locals.len() <= *idx as usize {
                        let placeholder_idx = locals.len() as u32;
                        locals.push(TirLocal::synth(placeholder_idx, TypeTable::UNIT, false));
                    }
                    let is_mut = collected.body_locals[(*idx - param_count) as usize].is_mut;
                    locals[*idx as usize] = TirLocal::synth(*idx, *type_id, is_mut);
                }
            }

            let local_count = locals.len() as u32;

            // `method_info` carries the unmangled (struct, trait, method)
            // triple so codegen can produce the canonical mangled name.
            let method_info = closure_call_method_info(module_source, struct_name);

            let call_method = TirFunction {
                module_source: module_source.clone(),
                def_id: None,
                is_async: false,
                name: qualified_method_name,
                visibility: Visibility::Private,
                is_export: false, // Closure method, not a world export
                type_params: Vec::new(),
                impl_type_params: Vec::new(),
                effect_params: Vec::new(),
                impl_effect_params: Vec::new(),
                impl_origin: None,
                monomorph_info: None,
                method_info: Some(method_info),
                params,
                return_type,
                task_return_type: None,
                effects: Vec::new(),
                immediates: vec![],
                declared: None,
                body: Some(body_block),
                span: collected.span,
                local_count,
                locals,
                // Shift to match the body's own `shift_locals` past `self`.
                address_taken_locals: collected
                    .address_taken_locals
                    .iter()
                    .map(|i| i + 1)
                    .collect(),
                walks: false,
                is_cm_binding: false,
                is_cm_export: false,
                inline_hint: InlineHint::Auto,
                compiler_item: None,
                optimizer_callee: None,
                export_name: None,
                allocator_tag: None,
                kind: FunctionKind::Regular,
            };

            let call_method_rc = Rc::new(RefCell::new(call_method));
            self.generated_functions.push(Rc::clone(&call_method_rc));

            // Synthesize a per-functor `Inspect` impl, so trait dispatch on a
            // specialised `&$Closure_N` writes the per-literal signature and
            // unparsed source. Template expansion
            // routes fn-typed receivers through `fn(..)^<Trait>::<method>`,
            // which `ClosureCallSiteLowerer` retargets here.
            let signature = format_closure_signature(&collected.params, return_type, type_table);
            // Recover the per-literal source body (`|x: i32| x + 1`)
            // by unparsing the captured TIR closure form. The TIR is
            // post-resolve so type annotations are concrete; output
            // may differ from the original source byte-for-byte but
            // remains the canonical inspect-debug representation per
            // WEP: Inspect (Debug Output) > Closure Inspect via
            // Runtime Dispatch.
            let source = unparse_tir_closure_source(
                &collected.params,
                &collected.body_locals,
                &collected.captures,
                &collected.body,
                type_table,
            );
            let inspect = Self::build_functor_inspect_method(
                &FqTypeName::shape(module_source, struct_name),
                &signature,
                &source,
                self_ref_type,
                type_table,
                collected.span,
            );
            let inspect_method_rc = Rc::new(RefCell::new(inspect));
            self.generated_functions.push(Rc::clone(&inspect_method_rc));

            self.functor_infos.push(ClosureFunctor {
                module_source: module_source.clone(),
                id: collected.id,
                struct_name: struct_name.clone(),
                struct_type_id,
                ref_type_id: self_ref_type,
                call_method: call_method_rc,
                inspect_method: inspect_method_rc,
                captures: collected.captures.clone(),
                canonical_user_params: call_params
                    .into_iter()
                    .map(|p| (p.name, p.type_id))
                    .collect(),
                canonical_return: return_type,
                crosses_as_callback: type_table
                    .function_signature(collected.func_type_id)
                    .is_some_and(|(params, ret)| callbacks.contains(&(params.to_vec(), ret))),
            });
        }
    }

    /// Build `$Closure_N^Inspect::inspect(&self, &mut Formatter)` whose body is
    /// `if f.alternate { f.write_str("<source>") } else { f.write_str("<signature>") }`.
    /// DCE drops it where nothing inspects the closure.
    fn build_functor_inspect_method(
        functor: &FqTypeName,
        plain: &str,
        alternate: &str,
        self_ref_type: TypeId,
        type_table: &mut TypeTable,
        span: Span,
    ) -> TirFunction {
        let fmt = &FormatterFacts::of(type_table);
        let items = type_table.compiler_items();
        let trait_name = &items.trait_fq(CompilerItem::Inspect);
        let method_name = items.trait_method_name(CompilerItem::Inspect);
        let fmt_local = TirExpr::new(
            TirExprKind::Local {
                index: 1,
                name: "f".to_string(),
            },
            fmt.mut_ref,
            span,
        );
        let write_str = |text: &str| {
            TirStmt::new(
                TirStmtKind::Expr(TirExpr::new(
                    TirExprKind::method_call(
                        fmt_local.clone(),
                        FunctionRef {
                            module_source: ModuleSource::format(),
                            name: mangle_local_method(&fmt.fq.to_string(), &fmt.write_literal),
                            template: None,
                            monomorph_info: None,
                            method_info: Some(LocalMethodName::new(
                                fmt.fq.clone(),
                                None,
                                fmt.write_literal.clone(),
                            )),
                        },
                        vec![],
                        vec![CallArg::new(
                            TirExpr::new(
                                TirExprKind::StringLiteral(text.to_string()),
                                fmt.string_type,
                                span,
                            ),
                            false,
                        )],
                    ),
                    TypeTable::UNIT,
                    span,
                )),
                span,
            )
        };
        // `if f.alternate { <source> } else { <signature> }`. The branch is on a
        // field the template synthesiser fills with a constant, so
        // `param_specialize` and constant folding leave one arm behind.
        let alternate_field = field_access(
            fmt_local.clone(),
            FormatterField::Alternate.index(),
            TypeTable::BOOL,
            span,
            type_table,
        );
        let body = TirBlock::new(
            vec![TirStmt::new(
                TirStmtKind::If {
                    condition: alternate_field,
                    then_block: TirBlock::new(vec![write_str(alternate)], span),
                    else_block: Some(Box::new(TirBlock::new(vec![write_str(plain)], span))),
                },
                span,
            )],
            span,
        );
        Self::make_functor_method(
            functor,
            trait_name,
            method_name,
            body,
            self_ref_type,
            fmt.mut_ref,
            span,
        )
    }

    /// Wrap `body` in a `$Closure_N^Trait::method(&self, &mut Formatter)`
    /// function.
    fn make_functor_method(
        functor: &FqTypeName,
        trait_name: &FqTraitName,
        method_name: &str,
        body: TirBlock,
        self_ref_type: TypeId,
        formatter_mut_ref: TypeId,
        span: Span,
    ) -> TirFunction {
        TirFunction {
            module_source: functor
                .module()
                .expect("a functor struct is a shape of its module")
                .clone(),
            def_id: None,
            is_async: false,
            name: LocalMethodName::format_local(functor, Some(trait_name), method_name),
            visibility: Visibility::Private,
            is_export: false,
            type_params: Vec::new(),
            effect_params: Vec::new(),
            impl_type_params: Vec::new(),
            impl_effect_params: Vec::new(),
            impl_origin: None,
            monomorph_info: None,
            method_info: Some(LocalMethodName::new(
                functor.clone(),
                Some(trait_name.clone()),
                method_name.to_string(),
            )),
            params: vec![
                TirParam {
                    name: "self".to_string(),
                    type_id: self_ref_type,
                    local_index: 0,
                    is_mut: false,
                    span,
                },
                TirParam {
                    name: "f".to_string(),
                    type_id: formatter_mut_ref,
                    local_index: 1,
                    is_mut: false,
                    span,
                },
            ],
            return_type: TypeTable::UNIT,
            task_return_type: None,
            effects: Vec::new(),
            immediates: vec![],
            declared: None,
            body: Some(body),
            span,
            local_count: 2,
            locals: vec![
                TirLocal {
                    name: "self".to_string(),
                    type_id: self_ref_type,
                    is_mut: false,
                    span: Span::default(),
                },
                TirLocal {
                    name: "f".to_string(),
                    type_id: formatter_mut_ref,
                    is_mut: false,
                    span: Span::default(),
                },
            ],
            address_taken_locals: IndexSet::default(),
            walks: false,
            is_cm_binding: false,
            is_cm_export: false,
            inline_hint: InlineHint::Auto,
            compiler_item: None,
            optimizer_callee: None,
            export_name: None,
            allocator_tag: None,
            kind: FunctionKind::Regular,
        }
    }

    /// Phase 2.5: when a function takes a `fn(A) -> B` parameter and is
    /// called with a closure literal, generate a specialised callee whose
    /// fn-type parameters are the functor struct types and whose
    /// `IndirectCall`s become direct calls to `$call`.
    fn generate_fn_param_specializations(
        &mut self,
        func_refs: &[Rc<RefCell<TirFunction>>],
        type_table: &mut TypeTable,
    ) {
        let mut func_by_name: IndexMap<(ModuleSource, String), Rc<RefCell<TirFunction>>> =
            IndexMap::default();
        // A bodyless callee (an intrinsic such as `builtin::black_box`, or an
        // import) has no body to clone, so a call to one keeps the canonical
        // closure.
        for func_rc in func_refs {
            let func = func_rc.borrow();
            if func.body.is_some() {
                func_by_name.insert(
                    (func.module_source.clone(), func.name.clone()),
                    Rc::clone(func_rc),
                );
            }
        }
        let mut requests: Vec<SpecializationRequest> = Vec::new();
        let mut replaced_through_ref: IndexSet<TypeId> = IndexSet::default();
        let mut collector = FnParamSpecializationCollector {
            func_by_name: &func_by_name,
            type_table,
            functor_infos: &self.functor_infos,
            forwarded: IndexMap::default(),
            in_loop: false,
            requests: &mut requests,
        };
        for func_rc in func_refs {
            let func = func_rc.borrow();
            if let Some(body) = &func.body {
                collector.visit_block(body);
                ReplacedThroughRef(&mut replaced_through_ref).visit_block(body);
            }
        }

        let reach = SpecializationReach {
            func_by_name: &func_by_name,
            type_table,
            functor_infos: &self.functor_infos,
            replaced_through_ref: &replaced_through_ref,
            requests: &requests,
        };
        for key in reach.within_limit(self.max_large_callee_clones) {
            let specialized_name =
                self.generate_specialized_function(&key, &func_by_name[&key.callee()], type_table);
            self.fn_param_specializations.insert(key, specialized_name);
        }
    }

    /// Generate a specialized function where fn-type params become functor struct types
    fn generate_specialized_function(
        &mut self,
        key: &FnParamSpecializationKey,
        callee_rc: &Rc<RefCell<TirFunction>>,
        type_table: &mut TypeTable,
    ) -> String {
        let callee = callee_rc.borrow();

        let functor_suffix = build_functor_suffix(&key.functor_types, type_table);
        let specialized_name = format!("{}{}", callee.name, functor_suffix);

        // `key.functor_types` keys are argument indices (0 = first arg
        // after the receiver for methods); shift by `param_offset` to land
        // on the corresponding parameter / local slot.
        let param_offset = self_param_offset(&callee);
        let arg_to_functor: IndexMap<u32, TypeId> = key.functor_types.iter().copied().collect();

        let mut new_params = callee.params.clone();
        let mut new_locals = callee.locals.clone();
        // Record per-local metadata for the translator and apply the
        // type rewrite to the param / local decls.
        let mut specialized_locals: Vec<SpecializedLocal> = Vec::new();
        let mut lent_params: IndexMap<u32, TypeId> = IndexMap::default();
        for (arg_idx, &functor_type) in &arg_to_functor {
            let slot = (*arg_idx + param_offset) as usize;
            let param_type = callee.params[slot].type_id;
            if type_table.spelled_ref_pointee(param_type).is_some() {
                lent_params.insert(slot as u32, param_type);
            }
            let functor = self
                .functor_infos
                .iter()
                .find(|f| f.struct_type_id == functor_type)
                .expect("a specialization key names a planned functor");
            // The reference `$call` takes, a `&mut` where it writes its functor.
            let functor_ref_type = functor.ref_type_id;
            if slot < new_params.len() {
                new_params[slot].type_id = functor_ref_type;
            }
            if slot < new_locals.len() {
                new_locals[slot].type_id = functor_ref_type;
            }
            specialized_locals.push(SpecializedLocal {
                local_index: slot as u32,
                functor_id: functor.id,
                functor_ref_type,
            });
        }

        // Past `hold_lent_params`, the TIR → NIR translator handles
        // the per-function rewrites (`Local` retag, `IndirectCall` →
        // a call to `$call`, fn-param-`Local` arg-slot wrap in
        // `ExprKind::ClosureToCanonical`) by consulting
        // `ClosurePlan::specialized_locals` keyed on
        // `(callee.module_source, specialized_name)`.
        let mut new_body = callee.body.clone();
        if let Some(body) = &mut new_body {
            hold_lent_params(body, &lent_params, &mut new_locals, type_table);
        }
        let local_count = callee.local_count + (new_locals.len() - callee.locals.len()) as u32;

        let specialized_method_info = callee
            .method_info
            .as_ref()
            .map(|info| build_specialized_method_info(info, &functor_suffix));

        let specialized_func = TirFunction {
            module_source: callee.module_source.clone(),
            def_id: None,
            is_async: false,
            name: specialized_name.clone(),
            visibility: Visibility::Private, // Specialized functions are always private
            is_export: false,                // Specialized functions are not world exports
            type_params: callee.type_params.clone(),
            impl_type_params: callee.impl_type_params.clone(),
            effect_params: callee.effect_params.clone(),
            impl_effect_params: callee.impl_effect_params.clone(),
            impl_origin: callee.impl_origin,
            monomorph_info: callee.monomorph_info.clone(),
            method_info: specialized_method_info,
            params: new_params,
            return_type: callee.return_type,
            task_return_type: None,
            effects: callee.effects.clone(),
            immediates: callee.immediates.clone(),
            declared: callee.declared.clone(),
            body: new_body,
            span: callee.span,
            local_count,
            locals: new_locals,
            address_taken_locals: callee.address_taken_locals.clone(),
            walks: false,
            is_cm_binding: false,
            is_cm_export: false,
            inline_hint: callee.inline_hint,
            compiler_item: callee.compiler_item,
            optimizer_callee: callee.optimizer_callee.clone(),
            export_name: callee.export_name.clone(),
            allocator_tag: callee.allocator_tag.clone(),
            kind: FunctionKind::Regular,
        };

        self.generated_functions
            .push(Rc::new(RefCell::new(specialized_func)));
        if !specialized_locals.is_empty() {
            self.specialized_locals.insert(
                (callee.module_source.clone(), specialized_name.clone()),
                specialized_locals,
            );
        }
        specialized_name
    }
}

/// Phase 1 visitor: assign a stable `functor_id` to every `Closure` node and
/// record a `CollectedClosure` snapshot for the functor-generation pass.
///
/// IDs are assigned in pre-order on the outer Closure but the snapshot is
/// pushed in post-order (after recursing into the body), so the cloned body
/// already carries the IDs that nested closures got assigned.
struct CollectClosuresVisitor<'a> {
    module_source: &'a ModuleSource,
    /// The function whose body is walked.
    holder: &'a str,
    /// The closures of `holder` met so far.
    next_index: u32,
    next_closure_id: &'a mut u32,
    collected_closures: &'a mut Vec<CollectedClosure>,
}

impl TirMutVisitor for CollectClosuresVisitor<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
            return;
        }

        let closure_id = *self.next_closure_id;
        *self.next_closure_id += 1;
        let struct_name = closure_functor_struct_name(self.holder, self.next_index);
        self.next_index += 1;
        let func_type_id = expr.type_id;
        let span = expr.span;

        if let TirExprKind::Closure { functor_id, .. } = &mut expr.kind {
            *functor_id = Some(closure_id);
        }

        // Recurse into the body first so nested closures get IDs assigned
        // before we clone the body for `CollectedClosure`. The clone then
        // carries the same stable IDs as the originals.
        self.walk_expr(expr);

        if let TirExprKind::Closure {
            params,
            body,
            body_locals,
            captures,
            address_taken_locals,
            ..
        } = &expr.kind
        {
            self.collected_closures.push(CollectedClosure {
                id: closure_id,
                module_source: self.module_source.clone(),
                struct_name,
                params: params.clone(),
                body: (**body).clone(),
                body_locals: body_locals.clone(),
                captures: captures.clone(),
                return_type: body.type_id,
                func_type_id,
                span,
                address_taken_locals: IndexSet::clone(address_taken_locals),
            });
        }
    }
}

/// Phase 0 rewriter: turn `FuncRef` values into zero-capture `Closure`
/// nodes so the rest of the closure pipeline handles them uniformly.
///
/// A callee position holds no `TirExprKind::FuncRef` — the call elaborator
/// emits the `Call` directly — so the default walk leaves it alone. `&FuncRef` is
/// just `&` applied to a `fn(...)` value: the inner `FuncRef` becomes a
/// zero-capture closure and the outer `Unary::Ref` stays put, producing a
/// genuine `&fn(...)` reference value.
struct FuncRefToClosureRewriter<'a> {
    func_sigs: &'a FuncKeyMap<FuncSig>,
    type_table: &'a mut TypeTable,
}

impl TirMutVisitor for FuncRefToClosureRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        // The monomorphizer has pointed a reference to a generic function at
        // its instance, with no `type_args` left. A generic with no body has no
        // instance, and its reference keeps them for the call.
        if let TirExprKind::FuncRef {
            name,
            module_source: func_module,
            type_args,
            template: _,
        } = &expr.kind
        {
            let bodyless;
            let sig = if type_args.is_empty() {
                (self.func_sigs.get(func_module, name))
                    .expect("a function read as a value is declared or instantiated")
            } else {
                bodyless = FuncSig::of_bodyless_generic(expr.type_id, self.type_table);
                &bodyless
            };
            let type_args = type_args.clone();
            let span = expr.span;
            let func_name = name.clone();
            let func_module = ModuleSource::clone(func_module);

            let mut closure_params: Vec<TirLocal> = sig
                .params
                .iter()
                .enumerate()
                .map(|(i, (orig_name, ty))| {
                    // Reuse the function's declared parameter name so the
                    // synthetic forwarder's body (`f(name)`) and its
                    // pretty-printed form keep whatever information the
                    // source carried — even compiler-synthesised names
                    // like `$outptr` are useful in WIR dumps. The only
                    // case that has to rename is a bare `_`, which can't
                    // appear as an argument expression in the forwarder
                    // call.
                    assert!(
                        !orig_name.is_empty(),
                        "function parameter name should never be empty (function: {func_name}, index: {i})",
                    );
                    let name = if orig_name == WILDCARD {
                        discarded_param_name(i)
                    } else {
                        orig_name.clone()
                    };
                    TirLocal {
                        name,
                        type_id: *ty,
                        is_mut: false,
                        span,
                    }
                })
                .collect();

            let call_args: Vec<CallArg> = closure_params
                .iter()
                .enumerate()
                .map(|(i, param)| {
                    CallArg::new(
                        TirExpr::new(
                            TirExprKind::Local {
                                index: i as u32,
                                name: param.name.clone(),
                            },
                            param.type_id,
                            span,
                        ),
                        false,
                    )
                })
                .collect();

            let body = TirExpr::new(
                TirExprKind::Call {
                    func: Box::new(FunctionRef {
                        module_source: func_module,
                        name: func_name,
                        template: None,
                        monomorph_info: None,
                        method_info: None,
                    }),
                    type_args,
                    args: CallArgs::free(call_args),
                },
                sig.return_type,
                span,
            );

            // Every function value takes the handler context, also where the
            // function it calls needs none.
            if let Some(context) = self.type_table.context()
                && closure_params.last().map(|p| p.type_id) != Some(context)
            {
                closure_params.push(TirLocal {
                    name: CONTEXT_LOCAL.to_string(),
                    type_id: context,
                    is_mut: false,
                    span,
                });
            }
            let param_types: Vec<TypeId> = closure_params.iter().map(|p| p.type_id).collect();
            let func_type = self
                .type_table
                .make_function(param_types, sig.return_type, Vec::new());

            expr.kind = TirExprKind::Closure {
                params: closure_params,
                body: Box::new(body),
                captures: Vec::new(),
                functor_id: None,
                address_taken_locals: Box::default(),
                body_locals: Vec::new(),
            };
            expr.type_id = func_type;
            return;
        }

        self.walk_expr(expr);
    }
}

/// Phase 1.5 helper: collect `(local_index, type_id)` for every `Let`
/// statement in the closure body, including those nested in inner blocks.
struct LocalCollector<'a> {
    locals: &'a mut Vec<(u32, TypeId)>,
    /// Assignment targets, kept apart: a slot a `Let` or pattern declares takes
    /// its type from there, not from an assignment to it.
    assigned: &'a mut Vec<(u32, TypeId)>,
}

impl TirRefVisitor for LocalCollector<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            type_id,
            ..
        } = &stmt.kind
        {
            self.locals.push((*local_index, *type_id));
        }
        self.walk_stmt(stmt);
    }

    /// A pattern binding introduces a local exactly as `Let` does, and since
    /// pattern lowering moved into the TIR → NIR translator it is the canonical
    /// declaration site. Record it so the planner's locals vector reserves the
    /// right type for the slot; otherwise `wir_build` falls back to a
    /// placeholder and downstream code emits ref→i32 type-mismatch Wasm.
    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let Some(local) = pattern.declared_local() {
            self.locals.push(local);
        }
        self.walk_pattern(pattern);
    }

    /// A slot a producer preallocates and assigns, a minted temporary, is
    /// declared by that assignment and nothing else. A nested closure numbers
    /// its locals from zero again, so its slots are not this body's.
    fn visit_expr(&mut self, expr: &TirExpr) {
        if matches!(expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        if let TirExprKind::Assign { target, value } = &expr.kind
            && let TirExprKind::Local { index, .. } = &target.kind
        {
            self.assigned.push((*index, value.type_id));
        }
        self.walk_expr(expr);
    }
}

/// Phase 2 visitor deciding which closures are safe to specialise: those whose
/// value never escapes its declaring local, every use being a direct call or an
/// [`fn_inspect_method`] receiver. Anything else must travel as a
/// `CanonicalClosure_K`. `Let { value: Closure }` is special-cased, the literal
/// binding it.
struct ClosureSafetyAnalyzer<'a> {
    local_to_closure: &'a mut IndexMap<u32, u32>,
    specializable: &'a mut IndexSet<u32>,
    type_table: &'a TypeTable,
    /// True only when the current expression is the callee of a call or the
    /// receiver of a [`fn_inspect_method`] call. Default false.
    in_callee_position: bool,
}

impl ClosureSafetyAnalyzer<'_> {
    /// A capture stores the value in the closure's environment, so a local
    /// holding a closure loses its specialised form by being captured.
    fn escape_captured_locals(&mut self, captures: &[TirCapture]) {
        for index in capture_source_locals(captures) {
            if let Some(&closure_id) = self.local_to_closure.get(&index) {
                self.specializable.swap_remove(&closure_id);
            }
        }
    }
}

impl TirRefVisitor for ClosureSafetyAnalyzer<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        // Let-binding a closure literal: mark the local as carrying that
        // closure, mark the closure specialisable, then walk the body
        // (which owns a fresh local-index namespace).
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &stmt.kind
            && let TirExprKind::Closure {
                body,
                captures,
                functor_id: Some(closure_id),
                ..
            } = &value.kind
        {
            self.local_to_closure.insert(*local_index, *closure_id);
            self.specializable.insert(*closure_id);
            self.escape_captured_locals(captures);
            let saved_l2c = std::mem::take(self.local_to_closure);
            let prev = std::mem::replace(&mut self.in_callee_position, false);
            self.visit_expr(body);
            self.in_callee_position = prev;
            *self.local_to_closure = saved_l2c;
            return;
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Closure {
                body,
                captures,
                functor_id: Some(closure_id),
                ..
            } => {
                // A closure literal that isn't the immediate value of a
                // `let` (handled in visit_stmt) escapes unless it's the
                // direct callee of a call.
                if !self.in_callee_position {
                    self.specializable.swap_remove(closure_id);
                }
                self.escape_captured_locals(captures);
                let saved_l2c = std::mem::take(self.local_to_closure);
                let prev = std::mem::replace(&mut self.in_callee_position, false);
                self.visit_expr(body);
                self.in_callee_position = prev;
                *self.local_to_closure = saved_l2c;
            }
            TirExprKind::Closure {
                functor_id: None, ..
            } => {
                unreachable!(
                    "Closure node missing functor_id; the collect pass should assign it (span: {:?}, kind: {:?})",
                    expr.span, &expr.kind
                )
            }
            TirExprKind::Local { index, .. } => {
                if !self.in_callee_position
                    && let Some(closure_id) = self.local_to_closure.get(index)
                {
                    self.specializable.swap_remove(closure_id);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                let prev = self.in_callee_position;
                self.in_callee_position = true;
                self.visit_expr(callee);
                self.in_callee_position = false;
                for arg in args {
                    self.visit_expr(arg);
                }
                self.in_callee_position = prev;
            }
            TirExprKind::Call { func, args, .. } if let (Some(receiver), rest) = args.split() => {
                let prev = self.in_callee_position;
                self.in_callee_position = fn_inspect_method(func, self.type_table).is_some();
                self.visit_expr(&receiver.expr);
                self.in_callee_position = false;
                for arg in rest {
                    self.visit_expr(&arg.expr);
                }
                self.in_callee_position = prev;
            }
            TirExprKind::Unary { expr: inner, .. } => {
                // `&local` / `&mut local` / `*expr` in callee/receiver
                // position is still callee/receiver — the unary is just a
                // reference-projection of the same value. Template-string
                // expansion routinely wraps the receiver in `Unary::Ref`,
                // so resetting here would demote every literal-site
                // `{f:?}` / `{f:#?}` to canonical and defeat the
                // specialised `$Closure_N` path.
                self.visit_expr(inner);
            }
            _ => {
                // All other positions are escape positions: reset
                // in_callee_position to false and walk recursively.
                let prev = std::mem::replace(&mut self.in_callee_position, false);
                self.walk_expr(expr);
                self.in_callee_position = prev;
            }
        }
    }
}

/// Phase 3: rewrite every closure call site:
/// - `Closure` literal (specialisable) → struct literal of `$Closure_N`
/// - `IndirectCall` on a closure-bearing local → a call to `$call`
/// - call whose closure args have a matching specialised
///   callee → redirected to that callee
///
/// Closure bodies live in their own local-index namespace, so this pass
/// does NOT recurse into `Closure { body, .. }` — those bodies live in the
/// generated `$call` methods, which `lower_module` walks separately.
struct ClosureCallSiteLowerer<'a> {
    local_to_closure: &'a mut IndexMap<u32, u32>,
    specializable: &'a IndexSet<u32>,
    functor_param_locals: &'a IndexSet<u32>,
    functor_infos: &'a [ClosureFunctor],
    fn_param_specializations: &'a IndexMap<FnParamSpecializationKey, String>,
    type_table: &'a mut TypeTable,
    /// 1 for each callee whose first param is `self`, so the `Call` arm can
    /// tell a trait-qualified call's receiver arg apart from its value args
    /// without borrowing the callee mid-walk (a recursive call would be a
    /// `RefCell` double-borrow).
    self_offsets: &'a IndexMap<(ModuleSource, String), u32>,
    /// The walked function's own environment, when it is a `$call` method. A
    /// nested closure built here reads through it.
    enclosing_self: EnclosingSelf,
}

impl ClosureCallSiteLowerer<'_> {
    /// The functor the specialized fn-param `index` holds, where it is one.
    fn functor_param(&self, index: u32) -> Option<&ClosureFunctor> {
        self.functor_param_locals
            .contains(&index)
            .then(|| &self.functor_infos[self.local_to_closure[&index] as usize])
    }

    /// Retypes an argument naming a functor type to that functor, through the
    /// blocks [`yielded`] reads past: a closure literal becomes the struct it
    /// builds, and a forwarded functor param passes as the functor it holds.
    fn pass_as_functor(&self, expr: &mut TirExpr) -> TypeId {
        let ref_type_id = match &mut expr.kind {
            TirExprKind::Block(block) => {
                let Some(TirStmtKind::Expr(tail)) =
                    block.stmts.last_mut().map(|stmt| &mut stmt.kind)
                else {
                    unreachable!("`yielded` reads past a block only through its tail");
                };
                self.pass_as_functor(tail)
            }
            // The clone takes the closure itself where its callee was lent it.
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: lent,
            } => {
                let mut closure = lent.take();
                let ref_type_id = self.pass_as_functor(&mut closure);
                *expr = closure;
                ref_type_id
            }
            TirExprKind::Closure {
                captures,
                functor_id: Some(closure_id),
                ..
            } => {
                let functor = &self.functor_infos[*closure_id as usize];
                let fields =
                    build_capture_fields(captures, self.enclosing_self, expr.span, self.type_table);
                expr.kind = TirExprKind::StructLiteral {
                    struct_type: functor.struct_type_id,
                    struct_name: functor.struct_name.clone(),
                    fields,
                };
                functor.ref_type_id
            }
            TirExprKind::Local { index, .. } => {
                self.functor_param(*index)
                    .expect("only a functor param is forwarded")
                    .ref_type_id
            }
            _ => unreachable!("only a closure or a functor param names a functor type"),
        };
        expr.type_id = ref_type_id;
        ref_type_id
    }

    /// `arg_offset` is the count of leading `args` that are not value
    /// arguments — 1 for a trait-qualified `Call` carrying its receiver in
    /// `args[0]`, 0 for a free call and for
    /// free / static callees. Key indices are value-argument indices, so the
    /// scan skips the receiver and records positions relative to it.
    fn try_redirect_to_specialized_callee(
        &mut self,
        func: &mut FunctionRef,
        args: &mut CallArgs<CallArg>,
        arg_offset: usize,
    ) {
        // Closure args with `functor_id` that map to a known functor.
        // `functor_types` carries value-argument indices (the key / suffix
        // convention); `raw_indices` remembers the actual arg slots to
        // rewrite.
        let mut functor_types = Vec::new();
        let mut raw_indices = Vec::new();
        for (i, arg) in args.iter().enumerate().skip(arg_offset) {
            if let Some(functor_type) = functor_arg_type(arg, self.functor_infos, |index| {
                self.functor_param(index).map(|f| f.struct_type_id)
            }) {
                functor_types.push(((i - arg_offset) as u32, functor_type));
                raw_indices.push(i);
            }
        }
        if functor_types.is_empty() {
            return;
        }

        let key = FnParamSpecializationKey {
            callee_module: func.module_source.clone(),
            callee_name: func.name.clone(),
            functor_types: functor_types.clone(),
        };
        let Some(specialized_name) = self.fn_param_specializations.get(&key) else {
            return;
        };

        // Closure args → struct literals; a forwarded functor param passes as
        // the functor it holds.
        for arg_idx in &raw_indices {
            self.pass_as_functor(&mut args[*arg_idx].expr);
        }

        let functor_suffix = build_functor_suffix(&functor_types, self.type_table);
        let specialized_method_info = func
            .method_info
            .as_ref()
            .map(|info| build_specialized_method_info(info, &functor_suffix));

        // Preserve monomorph_info so DCE can trace the call graph.
        let orig_monomorph_info = func.monomorph_info.clone();
        *func = FunctionRef {
            module_source: func.module_source.clone(),
            name: specialized_name.clone(),
            template: None,
            monomorph_info: orig_monomorph_info,
            method_info: specialized_method_info,
        };
    }

    /// Redirect an `Inspect` call on a specialised closure local to
    /// `$Closure_N^Inspect::inspect` in the functor's own module. Left alone,
    /// the Fn-keyed dispatch stub would `ref.cast` the devirtualised
    /// `&$Closure_N` receiver to the canonical inspectable base and trap.
    fn try_redirect_inspect_to_functor(&self, receiver: &mut TirExpr, func: &mut FunctionRef) {
        let Some(info) = fn_inspect_method(func, self.type_table) else {
            return;
        };

        let local_idx = match peel_ref_to_local(receiver) {
            Some(idx) => idx,
            None => return,
        };
        let Some(closure_id) = self.local_to_closure.get(&local_idx).copied() else {
            return;
        };
        // Only where the receiver really is a `&$Closure_N`. A closure that
        // escapes keeps its canonical form, and the per-functor impl would then
        // be handed a `CanonicalClosure_K`.
        if !self.specializable.contains(&closure_id)
            && !self.functor_param_locals.contains(&local_idx)
        {
            return;
        }
        let functor = &self.functor_infos[closure_id as usize];

        let local_name = match &receiver.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr,
            } => match &expr.kind {
                TirExprKind::Local { name, .. } => name.clone(),
                _ => "self".to_string(),
            },
            TirExprKind::Local { name, .. } => name.clone(),
            _ => "self".to_string(),
        };

        let new_method_info = LocalMethodName::new(
            FqTypeName::shape(&functor.module_source, &functor.struct_name),
            info.trait_name.clone(),
            info.method_name.clone(),
        );
        let new_name = new_method_info.to_mangled_name();

        let span = receiver.span;
        *receiver = TirExpr::new(
            TirExprKind::Local {
                index: local_idx,
                name: local_name,
            },
            functor.ref_type_id,
            span,
        );
        *func = FunctionRef {
            // The module of the function holding the closure literal, which a
            // specialization of a callee in another module need not share.
            module_source: functor.module_source.clone(),
            name: new_name,
            template: None,
            monomorph_info: None,
            method_info: Some(new_method_info),
        };
    }
}

/// The method `func` names, when it is `Inspect::inspect` on a bare `fn(..)`
/// type: the one call a specialised `&$Closure_N` receiver is redirected for.
/// The safety analysis keeps a receiver specialised for this call and no other,
/// since anything else would hand the callee a functor where it reads a
/// canonical closure.
fn fn_inspect_method<'f>(
    func: &'f FunctionRef,
    type_table: &TypeTable,
) -> Option<&'f LocalMethodName> {
    let info = func.method_info.as_ref()?;
    (info.receiver().is_function()
        && type_table.implemented_item(info) == Some(CompilerItem::Inspect))
    .then_some(info)
}

/// Walk through `Ref` / `MutRef` wrappers to find an inner `Local` and
/// return its index. Returns `None` if the receiver isn't a ref-of-local
/// or a bare local.
fn peel_ref_to_local(expr: &TirExpr) -> Option<u32> {
    match &expr.kind {
        TirExprKind::Local { index, .. } => Some(*index),
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: inner,
        } => peel_ref_to_local(inner),
        _ => None,
    }
}

impl TirMutVisitor for ClosureCallSiteLowerer<'_> {
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            type_id,
            ..
        } = &mut stmt.kind
        {
            // Track if this local stores a closure (read the stable ID off
            // the Closure node).
            let closure_id = if let TirExprKind::Closure {
                functor_id: Some(id),
                ..
            } = &value.kind
            {
                self.local_to_closure.insert(*local_index, *id);
                Some(*id)
            } else {
                None
            };

            self.visit_expr(value);

            // Update the Let's `type_id` for specializable closures.
            // Non-specializable ones keep their `fn(...)` type for
            // ClosureToCanonical.
            if let Some(id) = closure_id
                && self.specializable.contains(&id)
            {
                *type_id = self.functor_infos[id as usize].ref_type_id;
            }
            return;
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Closure { functor_id, .. } => {
                // Don't recurse: closure body lives in `$call`'s own
                // local-index namespace. The fold handles
                // `Closure → StructLiteral` / `ClosureToCanonical`.
                assert!(
                    functor_id.is_some(),
                    "Closure node missing functor_id; the collect pass should assign it (span: {:?})",
                    expr.span,
                );
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.visit_expr(callee);
                for arg in &mut *args {
                    self.visit_expr(arg);
                }

                // Specializable closure stored in local → a call to $call.
                if let TirExprKind::Local { index, .. } = &callee.kind
                    && let Some(closure_id) = self.local_to_closure.get(index)
                    && self.specializable.contains(closure_id)
                {
                    let functor = &self.functor_infos[*closure_id as usize];
                    let mut callee_owned = callee.take();
                    callee_owned.type_id = functor.ref_type_id;

                    let return_type = functor.call_method.borrow().return_type;
                    let args_owned: Vec<TirExpr> = std::mem::take(args);
                    let call_args =
                        make_call_method_args(args_owned, &functor.call_method.borrow());
                    expr.kind = TirExprKind::method_call(
                        callee_owned,
                        FunctionRef::from_resolved(
                            &functor.call_method.borrow(),
                            functor.module_source.clone(),
                        ),
                        Vec::new(),
                        call_args,
                    );
                    expr.type_id = return_type;
                }
            }
            TirExprKind::Call { func, args, .. } => {
                for arg in &mut *args {
                    self.visit_expr(&mut arg.expr);
                }
                // Value arguments start after the callee's `self`, if it has
                // one. A callee absent from `self_offsets` was not lowered in
                // this package (an external import or a builtin); such a callee
                // cannot take `self`, so its args start at parameter 0.
                let arg_offset = self
                    .self_offsets
                    .get(&(func.module_source.clone(), func.name.clone()))
                    .copied()
                    .unwrap_or(0) as usize;
                self.try_redirect_to_specialized_callee(func, args, arg_offset);
                if let (Some(receiver), _) = args.split_mut() {
                    self.try_redirect_inspect_to_functor(&mut receiver.expr, func);
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// Rewrites each `Capture` in the synthesised `$call` body into a
/// `self.$capture_<index>` field access. A nested `Closure`'s own `Capture`
/// nodes name its captures, not these, so its body is not recursed into.
struct CaptureRewriter<'a> {
    captures: &'a [TirCapture],
    self_ref_type: TypeId,
    self_span: Span,
    type_table: &'a TypeTable,
}

impl TirMutVisitor for CaptureRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Capture { index, .. } => {
                let index = *index;
                let cap_type = capture_at(self.captures, index, self.self_span).type_id;
                // The method this body becomes takes `self` as its first
                // parameter, so the environment is local 0 of the new frame.
                let env = (0, self.self_ref_type);
                *expr = read_capture_slot(env, index, cap_type, self.self_span, self.type_table);
            }
            TirExprKind::Closure { .. } => {}
            _ => self.walk_expr(expr),
        }
    }
}

/// The bodies fn-param specialization reads to find which clones to make.
struct SpecializationReach<'a> {
    func_by_name: &'a IndexMap<(ModuleSource, String), Rc<RefCell<TirFunction>>>,
    type_table: &'a TypeTable,
    functor_infos: &'a [ClosureFunctor],
    /// The types some body replaces whole through a reference.
    replaced_through_ref: &'a IndexSet<TypeId>,
    /// What the program's own bodies ask for.
    requests: &'a [SpecializationRequest],
}

impl SpecializationReach<'_> {
    /// The clones to make. A large callee that more than `max_clones` calls
    /// outside any loop want specialized gets a clone for none of them. Judging
    /// it whole, rather than stopping at its `max_clones`-th clone, keeps the
    /// order of the calls from deciding which are direct.
    fn within_limit(&self, max_clones: usize) -> IndexSet<FnParamSpecializationKey> {
        let mut shared: IndexSet<Callee> = IndexSet::default();
        loop {
            let reached = self.reached(&shared);
            let over = self.over_limit(&reached.made, &reached.in_loop, max_clones);
            if over.is_empty() {
                for callee @ (module, name) in &shared {
                    let wanted = reached
                        .shared
                        .iter()
                        .filter(|key| key.callee() == *callee && !reached.in_loop.contains(*key));
                    compiler_trace!(
                        "closure_specialize",
                        "{}/{name} is compiled once, not {} times: the limit is {max_clones}",
                        module.source_path(),
                        wanted.count()
                    );
                }
                return reached.made;
            }
            // One of them can be over the limit only through what another's
            // clones pass on, and sharing the other leaves it within.
            let without: IndexSet<Callee> = shared.union(&over).cloned().collect();
            let reached = self.reached(&without);
            let certain = self.over_limit(&reached.shared, &reached.in_loop, max_clones);
            let settled = shared.len();
            shared.extend(
                over.iter()
                    .filter(|callee| certain.contains(*callee))
                    .cloned(),
            );
            if shared.len() == settled {
                // Each is over only through another, in a cycle.
                shared.extend(over);
            }
        }
    }

    /// The large callees more than `max_clones` of `keys` name, leaving out the
    /// calls a loop runs and the callees that use their closure in one.
    fn over_limit(
        &self,
        keys: &IndexSet<FnParamSpecializationKey>,
        in_loop: &IndexSet<FnParamSpecializationKey>,
        max_clones: usize,
    ) -> IndexSet<Callee> {
        let mut clones: IndexMap<Callee, usize> = IndexMap::default();
        for key in keys.iter().filter(|key| !in_loop.contains(*key)) {
            *clones.entry(key.callee()).or_default() += 1;
        }
        clones
            .into_iter()
            .filter(|(callee, count)| {
                let callee = self.func_by_name[callee].borrow();
                *count > max_clones
                    && callee.local_count > LARGE_CALLEE_LOCALS
                    && !reads_fn_param_in_loop(&callee, self.type_table)
            })
            .map(|(callee, _)| callee)
            .collect()
    }

    /// What the program's calls reach, where a callee in `shared` is
    /// specialized only for the calls a loop runs.
    fn reached(&self, shared: &IndexSet<Callee>) -> ReachedSpecializations {
        let mut reached = ReachedSpecializations::default();
        let mut unspecializable: IndexSet<FnParamSpecializationKey> = IndexSet::default();
        // A request can add more: a clone passing a functor param on asks for
        // its callee to be specialized in turn.
        let mut requests = self.requests.to_vec();
        let mut next = 0;
        while let Some(SpecializationRequest { key, in_loop }) = requests.get(next).cloned() {
            next += 1;
            // A key met outside a loop is walked again once a loop asks for it,
            // since what it passes on then runs in that loop too.
            let seen = if in_loop {
                !reached.in_loop.insert(key.clone())
            } else {
                reached.made.contains(&key) || reached.shared.contains(&key)
            };
            if seen || unspecializable.contains(&key) {
                continue;
            }
            if !in_loop && shared.contains(&key.callee()) {
                reached.shared.insert(key);
            } else if self.request_forwarded(&key, in_loop, &mut requests) {
                reached.shared.shift_remove(&key);
                reached.made.insert(key);
            } else {
                unspecializable.insert(key);
            }
        }
        reached
    }

    /// Add what the clone `key` names passes on to `requests`, or answer
    /// `false` where its callee cannot be specialized.
    fn request_forwarded(
        &self,
        key: &FnParamSpecializationKey,
        in_loop: bool,
        requests: &mut Vec<SpecializationRequest>,
    ) -> bool {
        let callee = self.func_by_name[&key.callee()].borrow();
        // Static methods have `method_info` but no `self`, so we sniff
        // the first parameter name instead of inspecting `method_info`.
        let param_offset = self_param_offset(&callee);
        let fn_param_indices: Vec<u32> = key
            .functor_types
            .iter()
            .map(|(arg_idx, _)| arg_idx + param_offset)
            .collect();

        let body = callee
            .body
            .as_ref()
            .expect("`func_by_name` holds only callees with a body");
        let mut_fn_param_indices: Vec<u32> = fn_param_indices
            .iter()
            .copied()
            .filter(|&slot| callee.params[slot as usize].is_mut)
            .collect();
        let mut check = UnspecializableFnParam {
            mut_fn_param_indices: &mut_fn_param_indices,
            found: fn_param_indices.iter().any(|&slot| {
                self.type_table
                    .spelled_mut_referent(callee.params[slot as usize].type_id)
                    .is_some_and(|lent| self.replaced_through_ref.contains(&lent))
            }),
        };
        check.visit_block(body);
        if check.found {
            return false;
        }
        // The clone passes on what the callee does.
        FnParamSpecializationCollector {
            func_by_name: self.func_by_name,
            type_table: self.type_table,
            functor_infos: self.functor_infos,
            forwarded: fn_param_indices
                .iter()
                .zip(&key.functor_types)
                .map(|(&local, &(_, functor_type))| (local, functor_type))
                .collect(),
            in_loop,
            requests,
        }
        .visit_block(body);
        true
    }
}

/// What [`SpecializationReach::reached`] found.
#[derive(Default)]
struct ReachedSpecializations {
    made: IndexSet<FnParamSpecializationKey>,
    /// Asked for, and left to the callee every closure shares.
    shared: IndexSet<FnParamSpecializationKey>,
    /// Asked for by a call a loop runs.
    in_loop: IndexSet<FnParamSpecializationKey>,
}

/// Whether `callee` reads a closure parameter inside a loop, where calling it
/// directly pays at every iteration.
fn reads_fn_param_in_loop(callee: &TirFunction, type_table: &TypeTable) -> bool {
    let fn_params = (0..)
        .zip(&callee.params)
        .filter(|(_, param)| fn_param_type(param.type_id, type_table).is_some())
        .map(|(slot, _)| slot)
        .collect();
    let mut reads = ReadsInLoop {
        locals: fn_params,
        in_loop: false,
        found: false,
    };
    if let Some(body) = &callee.body {
        reads.visit_block(body);
    }
    reads.found
}

struct ReadsInLoop {
    locals: Vec<u32>,
    in_loop: bool,
    found: bool,
}

/// Walk `stmt`, with the flag `in_loop` picks set inside it where it is a loop.
fn walk_tracking_loops<V: TirRefVisitor>(
    visitor: &mut V,
    stmt: &TirStmt,
    in_loop: fn(&mut V) -> &mut bool,
) {
    let around = *in_loop(visitor);
    *in_loop(visitor) |= matches!(stmt.kind, TirStmtKind::Loop { .. });
    visitor.walk_stmt(stmt);
    *in_loop(visitor) = around;
}

impl TirRefVisitor for ReadsInLoop {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        walk_tracking_loops(self, stmt, |reads| &mut reads.in_loop);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Local { index, .. } = &expr.kind {
            self.found |= self.in_loop && self.locals.contains(index);
        }
        self.walk_expr_in_frame(expr);
    }
}

/// Phase 2.5 collector: scan function bodies and record every direct
/// call whose closure args want a specialised
/// callee. Closures embed their `functor_id` from Phase 1, so the key
/// is reconstructible without any traversal-order counter.
struct FnParamSpecializationCollector<'a> {
    func_by_name: &'a IndexMap<(ModuleSource, String), Rc<RefCell<TirFunction>>>,
    type_table: &'a TypeTable,
    functor_infos: &'a [ClosureFunctor],
    /// The walked body's own specialized fn-params, by local, to the functor
    /// type each holds: a call passing one on is specialized as a call passing
    /// that closure literal would be. Empty in a body that is no clone.
    forwarded: IndexMap<u32, TypeId>,
    /// Whether what is being walked runs in a loop.
    in_loop: bool,
    requests: &'a mut Vec<SpecializationRequest>,
}

impl FnParamSpecializationCollector<'_> {
    fn create_key(
        &self,
        callee: &TirFunction,
        params: &[TirParam],
        args: &[CallArg],
    ) -> Option<FnParamSpecializationKey> {
        let mut functor_types = Vec::new();
        for (i, (param, arg)) in params.iter().zip(args.iter()).enumerate() {
            if fn_param_type(param.type_id, self.type_table).is_some()
                && let Some(functor_type) = functor_arg_type(arg, self.functor_infos, |index| {
                    self.forwarded.get(&index).copied()
                })
            {
                functor_types.push((i as u32, functor_type));
            }
        }
        if functor_types.is_empty() {
            return None;
        }
        Some(FnParamSpecializationKey {
            callee_module: callee.module_source.clone(),
            callee_name: callee.name.clone(),
            functor_types,
        })
    }
}

impl TirRefVisitor for FnParamSpecializationCollector<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        walk_tracking_loops(self, stmt, |collector| &mut collector.in_loop);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Call { func, args, .. } => {
                if let Some(callee_rc) = self
                    .func_by_name
                    .get(&(func.module_source.clone(), func.name.clone()))
                {
                    let callee = callee_rc.borrow();
                    // A trait-qualified call (`Apply::apply(&b, f)`) is a
                    // `Call` whose args lead with the receiver while the
                    // callee's params lead with `self`. Skip both so the
                    // recorded indices are value-argument indices — the
                    // convention the method-call arm records and the
                    // `+ param_offset` shift in the generate step assumes —
                    // and both call spellings share one key, hence one
                    // specialized clone per callee.
                    let offset = self_param_offset(&callee) as usize;
                    if args.len() >= offset {
                        let value_params: Vec<TirParam> =
                            callee.params.iter().skip(offset).cloned().collect();
                        if let Some(key) = self.create_key(&callee, &value_params, &args[offset..])
                        {
                            self.requests.push(SpecializationRequest {
                                key,
                                in_loop: self.in_loop,
                            });
                        }
                    }
                }
                for arg in args {
                    self.visit_expr(&arg.expr);
                }
            }
            // A closure body numbers its locals apart from the body around it.
            TirExprKind::Closure { .. } => {
                let forwarded = std::mem::take(&mut self.forwarded);
                self.walk_expr(expr);
                self.forwarded = forwarded;
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// A function type's parameters and result.
type Signature = (Vec<TypeId>, TypeId);

/// The signatures of the closures `functions` hand to the host.
fn callback_signatures(
    functions: &[Rc<RefCell<TirFunction>>],
    type_table: &TypeTable,
) -> IndexSet<Signature> {
    let mut collector = CallbackSignatures {
        type_table,
        found: IndexSet::default(),
    };
    for func in functions {
        if let Some(body) = &func.borrow().body {
            collector.visit_block(body);
        }
    }
    collector.found
}

struct CallbackSignatures<'a> {
    type_table: &'a TypeTable,
    found: IndexSet<Signature>,
}

impl TirRefVisitor for CallbackSignatures<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Call { func, args, .. } = &expr.kind
            && func.is_intrinsic(Intrinsic::ClosureAsExtern)
            // A diverging argument has no signature, and hands nothing over.
            && let Some((params, ret)) = self.type_table.function_signature(args[0].expr.type_id)
        {
            self.found.insert((params.to_vec(), ret));
        }
        self.walk_expr(expr);
    }
}

/// The function type of a param taking a closure, by value or lent.
fn fn_param_type(param_type: TypeId, type_table: &TypeTable) -> Option<TypeId> {
    let held = type_table
        .spelled_ref_pointee(param_type)
        .unwrap_or(param_type);
    matches!(type_table.get(held), ResolvedType::Function { .. }).then_some(held)
}

/// The functor type a call argument hands a fn-param, by value or lent: a
/// closure literal's, or the one a specialized fn-param local holds, as
/// `forwarded` answers by local. A specialized body builds a canonical closure
/// at each read that needs one, so `None` for a closure the host tells apart.
fn functor_arg_type(
    arg: &CallArg,
    functor_infos: &[ClosureFunctor],
    forwarded: impl Fn(u32) -> Option<TypeId>,
) -> Option<TypeId> {
    let arg = yielded(&arg.expr);
    let closure = match &arg.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: lent,
        } => yielded(lent),
        _ => arg,
    };
    match &closure.kind {
        TirExprKind::Closure {
            functor_id: Some(id),
            ..
        } => {
            let functor = &functor_infos[*id as usize];
            (!functor.crosses_as_callback).then_some(functor.struct_type_id)
        }
        TirExprKind::Local { index, .. } => forwarded(*index),
        _ => None,
    }
}

/// The expression `expr` yields: itself, or the tail of the blocks around it.
/// What a closure literal captures is bound in a block ahead of it, and a
/// contract's clauses ride ahead of the last argument the same way.
fn yielded(expr: &TirExpr) -> &TirExpr {
    match &expr.kind {
        TirExprKind::Block(block) => block.tail_expr().map_or(expr, yielded),
        _ => expr,
    }
}

/// Finds an assignment to a `mut` fn-param, whose `fn(...)` value the param
/// retyped to `&$Closure_N` cannot hold, or a `&` / `&mut` of one, whose cell
/// would hold that `&$Closure_N` where a `&mut fn(...)` is expected. An
/// immutable param's address reads the param itself, so it stays specialized.
struct UnspecializableFnParam<'a> {
    mut_fn_param_indices: &'a [u32],
    found: bool,
}

impl TirRefVisitor for UnspecializableFnParam<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        // A closure body numbers its locals apart from the body around it.
        if self.found || matches!(expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        let place = match &expr.kind {
            TirExprKind::Assign { target, .. } => Some(target),
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: inner,
            } => Some(inner),
            _ => None,
        };
        if let Some(place) = place
            && matches!(&place.kind, TirExprKind::Local { index, .. } if self.mut_fn_param_indices.contains(index))
        {
            self.found = true;
            return;
        }
        self.walk_expr(expr);
    }
}

/// Collects the type of every value assigned through a reference. A `&mut
/// fn(...)` of one of them stays a reference, since a function it is passed on
/// to may put another closure in its place.
struct ReplacedThroughRef<'a>(&'a mut IndexSet<TypeId>);

impl TirRefVisitor for ReplacedThroughRef<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Assign { target, .. } = &expr.kind
            && matches!(
                target.kind,
                TirExprKind::Unary {
                    op: TirUnaryOp::Deref,
                    ..
                }
            )
        {
            self.0.insert(target.type_id);
        }
        self.walk_expr(expr);
    }
}

/// Rewrites a clone's `body` for the params in `lent_params`, by local to the
/// `&fn(...)` type each was declared with: the clone holds the closure itself.
/// A call through the reference calls the param, and any other read lends it.
/// A nested closure captures a local, so one capturing the reference captures
/// a binding of it.
fn hold_lent_params(
    body: &mut TirBlock,
    lent_params: &IndexMap<u32, TypeId>,
    locals: &mut Vec<TirLocal>,
    type_table: &TypeTable,
) {
    let mut held = HeldParams {
        lent_params,
        captured: IndexMap::default(),
        next_local: locals.len() as u32,
        type_table,
    };
    held.visit_block(body);
    let mut bindings = Vec::new();
    for (&param, &local) in &held.captured {
        let name = locals[param as usize].name.clone();
        let type_id = lent_params[&param];
        let span = body.span;
        bindings.push(TirStmt::new(
            TirStmtKind::Let {
                name: name.clone(),
                local_index: local,
                is_mut: false,
                type_id,
                value: Some(held.lend(param, name.clone(), span)),
                storage: LetStorage::Aliased,
            },
            span,
        ));
        assert_eq!(local as usize, locals.len(), "captured bindings are dense");
        locals.push(TirLocal {
            name,
            type_id,
            is_mut: false,
            span,
        });
    }
    body.stmts.splice(0..0, bindings);
}

struct HeldParams<'a> {
    lent_params: &'a IndexMap<u32, TypeId>,
    /// The binding each param a nested closure captures is read through.
    captured: IndexMap<u32, u32>,
    next_local: u32,
    type_table: &'a TypeTable,
}

impl HeldParams<'_> {
    /// Param `index`, a value of the function type it was lent as.
    fn param(&self, index: u32, name: String, span: Span) -> TirExpr {
        let held = self
            .type_table
            .spelled_ref_pointee(self.lent_params[&index])
            .expect("a lent param's type is a reference");
        TirExpr::new(TirExprKind::Local { index, name }, held, span)
    }

    fn lend(&self, index: u32, name: String, span: Span) -> TirExpr {
        let ref_type = self.lent_params[&index];
        let op = if self.type_table.is_spelled_mut_ref(ref_type) {
            TirUnaryOp::MutRef
        } else {
            TirUnaryOp::Ref
        };
        TirExpr::new(
            TirExprKind::Unary {
                op,
                expr: Box::new(self.param(index, name, span)),
            },
            ref_type,
            span,
        )
    }

    fn lent_param(&self, expr: &TirExpr) -> Option<(u32, String)> {
        match &expr.kind {
            TirExprKind::Local { index, name } if self.lent_params.contains_key(index) => {
                Some((*index, name.clone()))
            }
            _ => None,
        }
    }
}

impl TirMutVisitor for HeldParams<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: lent,
        } = &expr.kind
            && let Some((index, name)) = self.lent_param(lent)
        {
            *expr = self.param(index, name, expr.span);
            return;
        }
        if let Some((index, name)) = self.lent_param(expr) {
            *expr = self.lend(index, name, expr.span);
            return;
        }
        // The body numbers its locals apart, and reads the slots alone.
        if let TirExprKind::Closure { captures, .. } = &mut expr.kind {
            for capture in captures {
                if let CaptureSource::Local(index) = &mut capture.source
                    && self.lent_params.contains_key(index)
                {
                    let next_local = &mut self.next_local;
                    *index = *self.captured.entry(*index).or_insert_with(|| {
                        let local = *next_local;
                        *next_local += 1;
                        local
                    });
                }
            }
            return;
        }
        self.walk_expr(expr);
    }
}
