//! Affine drop elaboration (WEP: Affine Types). An affine value is an
//! object, and a place holding one is a nullable reference to it. A move writes
//! null into the place it moved out of, and scope exit drops every affine local
//! that is not null, innermost scope first and in reverse declaration order
//! within one. A `return`, `break` or `continue` drops the same way each scope
//! it leaves. No path is analysed: a local that a path moved is null on that
//! path. A temporary that is only referenced has no other owner, so it is
//! spilled into a local that drops when its statement ends, or its block where
//! a `let` keeps the borrow.

use std::cell::RefCell;
use std::iter;
use std::rc::Rc;

use crate::affine_holding::{Held, HeldTypes, holds_affine};
use crate::canonical::RESOURCE_DROP;
use crate::compiler_item::{CompilerItem, SeqField};
use crate::component_model::CmInterfaceRegistry;
use crate::defs::DefId;
use crate::divergence;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{
    DROP_GLUE_PREFIX, capture_copy_name, checked_function_name, drop_glue_name, is_contract_holder,
    minted_name,
};
use crate::package::Package;
use crate::synthesis::cm_binding::resource_drop_call;
use crate::synthesis::common;
use crate::synthesis::common::{
    assign, binary, block_arm, builtin_call, case_arm, deref_expr, expr_stmt, if_stmt,
    let_mut_stmt, let_stmt, let_taken_stmt, local_ref, match_stmt, not_expr, synth_span,
};
use crate::tir;
use crate::tir::{
    CaptureSource, FrameLocals, FunctionRef, ResolvedType, StructDef, StructFields, TirBinaryOp,
    TirBlock, TirExpr, TirExprKind, TirFunction, TirLocal, TirMatchArm, TirPattern, TirStmt,
    TirStmtKind, TirUnaryOp, TypeId, field_access, hoist_block,
};
use crate::tir_ownership::held_elsewhere;
use crate::tir_place::{
    Step, field_root, hoist_place, local_index, mut_ref_detaches, past_reinterprets_mut, slots_mut,
    step, step_mut,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::token::Span;
use crate::type_table::{TypeMemo, TypeTable};

/// An affine local a scope declared.
#[derive(Clone)]
struct Live {
    local: u32,
    name: String,
    type_id: TypeId,
    origin: Origin,
}

/// What put an affine local in its scope.
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    /// A binding, a parameter, or a temporary its scope owns.
    Bound,
    /// A `let t: T;`. It writes nothing, so a loop entering its scope again
    /// finds the slot holding what the last turn left, which an assignment
    /// drops: its own drop empties the slot.
    Declared,
    /// A temporary spilled by [`spill_temporary`] that a statement owns, which
    /// drops as that statement ends rather than with its scope.
    Temporary,
}

impl Live {
    fn place(&self) -> TirExpr {
        local_ref(self.local, &self.name, self.type_id)
    }
}

/// An open scope: the affine locals it declared, with the temporaries it or one
/// of its statements owns.
struct Scope {
    lives: Vec<Live>,
    /// The `lent` of the [`TirStmtKind::WalkLoop`] this scope stands around the
    /// turns of: a jump out of it leaves the walk, whose locals then drop.
    walk: Option<u32>,
}

/// What owns the temporaries spilled while it is open.
#[derive(Clone, Copy)]
enum Owner {
    /// A statement, in the scope at that depth.
    Statement(usize),
    /// The scope at that depth, which runs more than once inside one statement:
    /// a loop's iteration, or an expression expanded once per pack element.
    Scope(usize),
}

/// Where a `break` or `continue` lands: a labeled block, or a loop
/// (`label: None`). A `break` drops every scope from `broken` up, and a
/// `continue` every one from `continued` up.
struct BreakTarget {
    label: Option<String>,
    broken: usize,
    continued: usize,
}

struct Cx<'a> {
    affine_types: AffineTypes<'a>,
    /// The frame's local slots after its first `local_base`: a closure's
    /// parameters precede its body locals and are not listed.
    locals: &'a mut Vec<TirLocal>,
    local_base: u32,
    /// Whether each slot below `local_base`, a closure's parameter, is `mut`.
    params_mut: Vec<bool>,
    /// The function's local count, kept in step; a closure keeps none.
    local_count: Option<&'a mut u32>,
    /// The affine locals each open scope declared, outermost first.
    scopes: Vec<Scope>,
    /// The owners open, innermost last. A temporary belongs to the innermost:
    /// the statements a desugaring adds own none, so reshaping a statement
    /// cannot end its temporaries early.
    owners: Vec<Owner>,
    /// The declarations of the temporaries spilled since their owner began,
    /// which go ahead of it: its drops read them after the expression that
    /// assigns them, so no block inside it may declare them.
    declarations: Vec<TirStmt>,
    /// The enclosing loops and labeled blocks, innermost last.
    targets: Vec<BreakTarget>,
    /// The holders whose drop is being expanded, outermost first.
    expanding: Vec<TypeId>,
    glue: &'a mut DropGlue,
    /// Whether a loop may leave the function at its `yield`s, as it may a walk.
    walks: bool,
    /// The module of the function being elaborated.
    module: ModuleSource,
    /// The `self` of a `Drop::drop` body, which drops what it still holds field
    /// by field: dropping it whole would run `drop` again.
    drop_self: Option<u32>,
    /// The locals of this frame a read moves out of. Reify hands on an operand
    /// binding exactly where the source takes the operand's value, so a
    /// binding among these holds the value, and any other reads its owner.
    moved_locals: IndexSet<u32>,
}

/// The drop glue functions called so far, by name, each with the type it
/// drops, in whose module it goes.
struct DropGlue {
    called: IndexMap<String, TypeId>,
    /// The glue that exists already, from elaborating before monomorphization.
    prebuilt: IndexSet<String>,
}

impl Cx<'_> {
    /// Allocate a fresh local slot, named after `what` it holds.
    fn alloc_local(&mut self, type_id: TypeId, what: &str) -> (u32, String) {
        let idx = self.local_base + self.locals.len() as u32;
        let name = minted_name(what, idx);
        self.locals.push(TirLocal {
            name: name.clone(),
            type_id,
            is_mut: false,
            span: Span::default(),
        });
        if let Some(count) = self.local_count.as_deref_mut() {
            *count = self.locals.len() as u32;
        }
        (idx, name)
    }

    fn carries_affine(&self, type_id: TypeId) -> bool {
        self.affine_types.carried_by(type_id)
    }

    /// Where the value of a block producing `type_id` goes when it is
    /// consumed: nowhere when it is `()`, or a value no path produces.
    fn yields(&self, type_id: TypeId) -> Tail {
        if type_id == TypeTable::UNIT || self.affine_types.tt.borrow().is_never(type_id) {
            Tail::Discarded
        } else {
            Tail::Consumed
        }
    }

    /// Declare `live` in the innermost scope.
    fn declare(&mut self, live: Live) {
        self.scopes
            .last_mut()
            .expect("a function body opens a scope")
            .lives
            .push(live);
    }

    fn open_scope(&mut self, lives: Vec<Live>) -> usize {
        self.scopes.push(Scope { lives, walk: None });
        self.scopes.len() - 1
    }

    /// The target a `break label` (or, with `None`, a `break` or `continue`)
    /// lands on.
    fn target(&self, label: Option<&str>) -> &BreakTarget {
        self.targets
            .iter()
            .rev()
            .find(|target| target.label.as_deref() == label)
            .expect("a `break` or `continue` lands in an enclosing loop or labeled block")
    }

    /// The statements that drop every local the scopes from `depth` up
    /// declared, innermost first. A temporary lives in the scope holding its
    /// owner, so these are the ones whose owner the jump leaves.
    fn drop_scopes_from(&mut self, depth: usize) -> Vec<TirStmt> {
        let mut drops = Vec::new();
        for at in (depth..self.scopes.len()).rev() {
            let scope = &self.scopes[at];
            let walk = scope.walk;
            let lives: Vec<Live> = scope.lives.iter().rev().cloned().collect();
            drops.extend(drop_lives(&lives, self));
            drops.extend(
                walk.map(|lent| TirStmt::new(TirStmtKind::LeaveWalk { lent }, synth_span())),
            );
        }
        drops
    }
}

/// What a type holds that this pass drops, one level down.
enum Layout<'a> {
    /// A resource released by its `drop`: the host's, a stream or future end
    /// among them, or one no host implements that declares one.
    Resource,
    /// A `List` of `elem`, whose backing array of type `slots` its drop glue
    /// walks.
    List {
        decl: Option<DefId>,
        slots: TypeId,
        elem: TypeId,
        fields: Vec<(u32, TypeId)>,
    },
    /// An `Array` of `elem`, whose drop glue walks every slot.
    Array { elem: TypeId },
    /// An aggregate, instantiating `decl` with `args` where it has a
    /// declaration, and dropped by `drop_impl` where it implements `Drop`.
    Holder {
        decl: Option<DefId>,
        args: Vec<TypeId>,
        parts: Parts,
        drop_impl: Option<&'a FunctionRef>,
    },
    /// Nothing this pass drops.
    Opaque,
}

/// An aggregate's parts, typed at its instance.
enum Parts {
    /// A struct's fields or a tuple's elements, dropped one by one:
    /// `(index, type_id)`.
    Fields(Vec<(u32, TypeId)>),
    /// A variant's cases, dropped by a `match`: `(name, index, payload)`, a
    /// case without one carrying `()`.
    Cases(Vec<(String, u32, TypeId)>),
}

impl Parts {
    fn types(&self) -> Vec<TypeId> {
        match self {
            Parts::Fields(fields) => fields.iter().map(|(_, ty)| *ty).collect(),
            Parts::Cases(cases) => cases.iter().map(|(_, _, ty)| *ty).collect(),
        }
    }
}

/// The tables that tell which types carry an affine value this pass drops.
#[derive(Clone, Copy)]
struct AffineTypes<'a> {
    tt: &'a RefCell<TypeTable>,
    reg: &'a CmInterfaceRegistry,
    struct_fields: &'a StructFields,
    /// Each type's `Drop::drop`, by the type's declaration.
    drop_impls: &'a DropImpls,
    /// What [`Self::carried_by`] has answered, by type.
    answers: &'a TypeMemo<bool>,
}

impl<'a> AffineTypes<'a> {
    /// Whether `type_id` is, or holds at any depth, an affine value.
    fn carried_by(&self, type_id: TypeId) -> bool {
        self.answers
            .get_or_compute(type_id, || holds_affine(self, type_id))
    }

    /// Whether `type_id` is a template, whose fields alias its holes: a hole
    /// that is a place keeps owning what the template reads, and any other is a
    /// temporary of the statement holding the template.
    fn is_template(&self, type_id: TypeId) -> bool {
        self.tt.borrow().template_shape_of_type(type_id).is_some()
    }

    /// The fields of `type_id` where assigning a place of it may write into the
    /// object the place holds. `None` where an assignment repoints the place: a
    /// cell's object is every copy's, and a wide integer's may be a constant.
    fn fields_written_in_place(&self, type_id: TypeId) -> Option<Vec<(u32, TypeId)>> {
        {
            let tt = self.tt.borrow();
            let head = tt.representation_head(type_id);
            if tt.is_cell(head) || !tt.is_in_place_aggregate(head) {
                return None;
            }
        }
        match self.layout(type_id) {
            Layout::List { fields, .. }
            | Layout::Holder {
                parts: Parts::Fields(fields),
                ..
            } => Some(fields),
            Layout::Holder {
                parts: Parts::Cases(_),
                ..
            }
            | Layout::Array { .. }
            | Layout::Resource
            | Layout::Opaque => None,
        }
    }

    /// The [`Layout`] of `type_id`.
    ///
    /// A reference is opaque, since a referenced place owns nothing, and so is
    /// an unrestricted resource, which is never dropped, and a template, which
    /// borrows its holes.
    fn layout(&self, type_id: TypeId) -> Layout<'a> {
        if self.is_template(type_id) {
            return Layout::Opaque;
        }
        let (base, resolved) = {
            let tt = self.tt.borrow();
            let base = tt.representation_head(type_id);
            (base, tt.get(base).clone())
        };
        let resource = self.tt.borrow().resource_def_of(base);
        if let Some(def) = resource {
            let tt = self.tt.borrow();
            if tt.is_unrestricted_resource(def) {
                return Layout::Opaque;
            }
            // `resource.drop` names the resource it releases, so it binds only
            // a registered one. Another built-in releases by itself.
            let released = tt.is_droppable_hostless_resource(def)
                || tt
                    .resource_drop_cm_name(def)
                    .is_some_and(|name| name != RESOURCE_DROP)
                || self
                    .reg
                    .resource_cm_name_of(tt.defs().ast_id(def))
                    .is_some();
            return if released {
                Layout::Resource
            } else {
                Layout::Opaque
            };
        }
        if let ResolvedType::BuiltinArray(elem) = resolved {
            return Layout::Array { elem };
        }
        let mut tt = self.tt.borrow_mut();
        if let Some(elems) = tt.as_tuple(base) {
            let fields = elems
                .into_iter()
                .enumerate()
                .map(|(i, ty)| (i as u32, ty))
                .collect();
            return Layout::Holder {
                decl: None,
                args: Vec::new(),
                parts: Parts::Fields(fields),
                drop_impl: None,
            };
        }
        let (def, args) = match resolved {
            ResolvedType::Struct { def, type_args } => (def, type_args),
            _ => match tt.nominal_def(base) {
                Some(def) => (
                    StructDef::Decl(def),
                    tt.nominal_type_args(base).unwrap_or_default(),
                ),
                None => return Layout::Opaque,
            },
        };
        let decl = match def {
            StructDef::Decl(decl) => Some(decl),
            StructDef::Anon(_) => None,
        };
        // Monomorphization registers each instance's fields under its arguments.
        let parts = if let Some(fields) = self.struct_fields.get(&(def, args.clone())) {
            Parts::Fields(
                fields
                    .iter()
                    .map(|field| (field.index, field.type_id))
                    .collect(),
            )
        } else if let Some(fields) = self.struct_fields.get(&(def, Vec::new())) {
            Parts::Fields(
                fields
                    .iter()
                    .map(|field| {
                        let ty = match decl {
                            Some(decl) => tt.substitute_positional(field.type_id, decl, &args),
                            None => field.type_id,
                        };
                        (field.index, ty)
                    })
                    .collect(),
            )
        } else if let Some((variant, cases)) = decl.and_then(|decl| {
            tt.variant_template_cases(decl)
                .map(|cases| (decl, cases.to_vec()))
        }) {
            Parts::Cases(
                cases
                    .into_iter()
                    .map(|(name, index, payload)| {
                        (
                            name,
                            index,
                            tt.substitute_positional(payload, variant, &args),
                        )
                    })
                    .collect(),
            )
        } else {
            return Layout::Opaque;
        };
        if tt.is_compiler_item_type(base, CompilerItem::List) {
            let Parts::Fields(fields) = parts else {
                unreachable!("`List` is a struct");
            };
            return Layout::List {
                decl,
                slots: fields[SeqField::Backing.index() as usize].1,
                elem: args[0],
                fields,
            };
        }
        let drop_impl = decl.and_then(|decl| self.drop_impls.get(&decl));
        Layout::Holder {
            decl,
            args,
            parts,
            drop_impl,
        }
    }

    /// Whether a place holding a `type_id` holds an object that a store writes
    /// into: a resource's box or a struct.
    fn is_object(&self, type_id: TypeId) -> bool {
        match self.layout(type_id) {
            Layout::Resource | Layout::List { .. } => true,
            Layout::Holder {
                parts: Parts::Fields(_),
                ..
            } => self.tt.borrow().tuple_representation(type_id).is_none(),
            Layout::Array { .. } | Layout::Holder { .. } | Layout::Opaque => false,
        }
    }

    /// The affine values `pattern` binds (e.g. `response` in
    /// `let [response, _tx] = Response::new(...)`).
    fn pattern_bindings(&self, pattern: &TirPattern) -> Vec<Live> {
        let mut collector = PatternBindings {
            affine_types: *self,
            found: Vec::new(),
        };
        collector.visit_pattern(pattern);
        collector.found
    }
}

impl HeldTypes for AffineTypes<'_> {
    fn held(&self, type_id: TypeId) -> Held {
        match self.layout(type_id) {
            Layout::Resource
            | Layout::Holder {
                drop_impl: Some(_), ..
            } => Held::Affine,
            Layout::List { decl, elem, .. } => Held::Members {
                decl,
                args: vec![elem],
                members: vec![elem],
            },
            Layout::Array { elem } => Held::Members {
                decl: None,
                args: vec![elem],
                members: vec![elem],
            },
            Layout::Holder {
                decl, args, parts, ..
            } => Held::Members {
                decl,
                args,
                members: parts.types(),
            },
            Layout::Opaque => Held::Nothing,
        }
    }
}

struct PatternBindings<'a> {
    affine_types: AffineTypes<'a>,
    found: Vec<Live>,
}

impl TirRefVisitor for PatternBindings<'_> {
    fn visit_pattern(&mut self, pattern: &TirPattern) {
        match pattern {
            TirPattern::Binding {
                name,
                local_index,
                type_id,
            } => {
                if self.affine_types.carried_by(*type_id) {
                    self.found.push(Live {
                        local: *local_index,
                        name: name.clone(),
                        type_id: *type_id,
                        origin: Origin::Bound,
                    });
                }
            }
            // Reify binds every alternative to the first one's locals, so the
            // first names each value once.
            TirPattern::Or(alternatives) => self.visit_pattern(&alternatives[0]),
            // An unrestricted handle is never dropped, so it owes no cleanup.
            TirPattern::Narrow { .. } => {}
            TirPattern::Wildcard
            | TirPattern::Literal(_)
            | TirPattern::Tuple(..)
            | TirPattern::Variant { .. }
            | TirPattern::Enum { .. }
            | TirPattern::Struct { .. }
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. } => self.walk_pattern(pattern),
        }
    }
}

/// Elaborate the drops of every function in the project.
pub fn elaborate_affine_drops(project: &mut Package) {
    let Some(type_table) = project
        .tir_modules
        .values()
        .next()
        .map(|m| m.type_table.clone())
    else {
        return;
    };
    let struct_fields: StructFields = project
        .tir_modules
        .values()
        .flat_map(|module| tir::struct_fields(&module.structs))
        .collect();
    let drop_impls = drop_impls(
        project.tir_modules.iter().flat_map(|(source, module)| {
            module.functions.iter().map(|func| (source.clone(), func))
        }),
        &type_table.borrow(),
    );
    let answers = TypeMemo::default();
    let affine_types = AffineTypes {
        tt: &type_table,
        reg: &project.cm_interface_registry,
        struct_fields: &struct_fields,
        drop_impls: &drop_impls,
        answers: &answers,
    };

    let mut glue = DropGlue {
        called: IndexMap::default(),
        prebuilt: IndexSet::default(),
    };
    // A generic body is elaborated once per instance, where its types are
    // known: see `elaborate_instance_drops`.
    for module in project.tir_modules.values() {
        for func_rc in &module.functions {
            if func_rc.borrow().is_template() {
                continue;
            }
            elaborate_function(&mut func_rc.borrow_mut(), affine_types, &mut glue);
        }
    }
    let glue_functions = build_called_glue(affine_types, &mut glue);
    for function in glue_functions {
        project
            .tir_modules
            .get_mut(&function.module_source)
            .expect("the module of a type a body drops is loaded")
            .functions
            .push(Rc::new(RefCell::new(function)));
    }
}

/// What monomorphization takes out of a [`FlatPackage`] that elaborating its
/// instances still reads.
pub struct Generics {
    /// Each type's `Drop::drop`, a generic one by its template.
    drop_impls: DropImpls,
    /// The fields of each generic struct. A `List` instance is never made a
    /// struct of its own, so its fields are read from here.
    struct_fields: StructFields,
}

impl Generics {
    /// The generics of `flat`, read before monomorphization takes them out.
    pub fn of(flat: &FlatPackage) -> Self {
        Self {
            drop_impls: drop_impls(
                flat.functions
                    .iter()
                    .map(|func| (func.borrow().module_source.clone(), func)),
                &flat.type_table.borrow(),
            ),
            struct_fields: flat
                .structs
                .iter()
                .filter(|s| !s.type_params.is_empty())
                .map(|s| ((s.def, Vec::new()), s.fields.clone()))
                .collect(),
        }
    }
}

/// Run `f` with the [`AffineTypes`] of `flat`.
fn with_flat_affine_types<R>(
    flat: &FlatPackage,
    generics: &Generics,
    f: impl FnOnce(AffineTypes) -> R,
) -> R {
    let mut struct_fields = generics.struct_fields.clone();
    struct_fields.extend(tir::struct_fields(&flat.structs));
    let answers = TypeMemo::default();
    f(AffineTypes {
        tt: &flat.type_table,
        reg: &flat.cm_interface_registry,
        struct_fields: &struct_fields,
        drop_impls: &generics.drop_impls,
        answers: &answers,
    })
}

/// Elaborate the drops of every instance among `flat.functions` from `first`
/// on, a generic body whose types are now known (WEP: Affine Types).
pub fn elaborate_instance_drops(flat: &mut FlatPackage, first: usize, generics: &Generics) {
    let glue_functions = with_flat_affine_types(flat, generics, |affine_types| {
        elaborate_instances(flat, first, affine_types)
    });
    flat.functions
        .extend(glue_functions.into_iter().map(|f| Rc::new(RefCell::new(f))));
}

/// Elaborate the instances `elaborate_instance_drops` names, returning the
/// glue they call that does not exist yet.
fn elaborate_instances(
    flat: &FlatPackage,
    first: usize,
    affine_types: AffineTypes,
) -> Vec<TirFunction> {
    let mut glue = DropGlue {
        called: IndexMap::default(),
        prebuilt: flat
            .functions
            .iter()
            .map(|func| func.borrow().name.clone())
            .filter(|name| name.starts_with(DROP_GLUE_PREFIX))
            .collect(),
    };
    for func_rc in &flat.functions[first..] {
        if func_rc.borrow().monomorph_info.is_none() {
            continue;
        }
        elaborate_function(&mut func_rc.borrow_mut(), affine_types, &mut glue);
    }
    build_called_glue(affine_types, &mut glue)
}

/// Build the glue called so far and not built already. A glue body can call
/// glue of its own, so the list grows while it is built.
fn build_called_glue(affine_types: AffineTypes, glue: &mut DropGlue) -> Vec<TirFunction> {
    let mut glue_functions = Vec::new();
    let mut next = 0;
    while let Some((name, type_id)) = glue
        .called
        .get_index(next)
        .map(|(name, type_id)| (name.clone(), *type_id))
    {
        next += 1;
        if glue.prebuilt.contains(&name) {
            continue;
        }
        glue_functions.push(build_drop_glue(name, type_id, affine_types, glue));
    }
    glue_functions
}

/// The function that drops a value of `type_id`, a holder that holds itself:
/// expanding its drop in place would never end.
fn build_drop_glue(
    name: String,
    type_id: TypeId,
    affine_types: AffineTypes,
    glue: &mut DropGlue,
) -> TirFunction {
    let home = affine_types.tt.borrow().synthesized_home(type_id);
    let params = vec![common::synth_param("value", 0, type_id)];
    let mut locals = common::locals_from_params(&params);
    let mut local_count = locals.len() as u32;
    let mut cx = Cx {
        affine_types,
        locals: &mut locals,
        local_base: 0,
        params_mut: Vec::new(),
        local_count: Some(&mut local_count),
        scopes: Vec::new(),
        owners: Vec::new(),
        declarations: Vec::new(),
        targets: Vec::new(),
        expanding: Vec::new(),
        glue,
        walks: false,
        module: home.clone(),
        drop_self: None,
        moved_locals: IndexSet::default(),
    };
    let value = local_ref(0, "value", type_id);
    let stmts = match cx.affine_types.layout(type_id) {
        Layout::List { slots, elem, .. } => drop_list_slots(value, slots, elem, &mut cx),
        Layout::Array { elem } => drop_array_slots(value, elem, &mut cx),
        Layout::Holder {
            drop_impl: Some(drop_impl),
            ..
        } => vec![call_drop_impl(value, drop_impl)],
        _ => drop_value(value, type_id, &mut cx),
    };
    let mut function = common::make_synthetic_free_function(
        name,
        params,
        TypeTable::UNIT,
        TirBlock::new(stmts, synth_span()),
        locals,
    );
    function.module_source = home;
    function
}

/// Bind each copyable value a `&mut` lends out of a move to a `mut` local of
/// its own. What the variable moved from shares its storage with is then no
/// more written than by any other copy.
struct BindLentMoves<'a> {
    affine_types: AffineTypes<'a>,
    frame: FrameLocals<'a>,
}

impl TirMutVisitor for BindLentMoves<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Closure {
            params,
            body,
            body_locals,
            ..
        } = &mut expr.kind
        {
            BindLentMoves {
                affine_types: self.affine_types,
                frame: FrameLocals::Closure {
                    params: params.as_slice(),
                    body_locals,
                },
            }
            .visit_expr(body);
            return;
        }
        self.walk_expr(expr);
        if let TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr: lent,
        } = &mut expr.kind
        {
            let root = part_root_mut(lent);
            if matches!(root.kind, TirExprKind::Move { .. })
                && !self.affine_types.carried_by(root.type_id)
            {
                self.bind(root);
            }
        }
    }
}

impl BindLentMoves<'_> {
    fn bind(&mut self, moved: &mut TirExpr) {
        let type_id = moved.type_id;
        let name = minted_name("lent", self.frame.next_index());
        let local = self.frame.alloc(name.clone(), type_id, true);
        wrap_in_block(moved, |value| {
            vec![
                let_mut_stmt(&name, local, type_id, value),
                expr_stmt(local_ref(local, &name, type_id)),
            ]
        });
    }
}

/// Mark each place a `move` the source writes takes a copyable value out of: it
/// hands its storage over, so no copy of it is made ([`tir::ExprMarks::moves`]).
///
/// It stays in one frame: [`CopyGivenCaptures`] enters the closures.
struct MarkGiven<'a> {
    affine_types: AffineTypes<'a>,
    /// The locals a marked place is rooted at.
    given: IndexSet<u32>,
}

impl<'a> MarkGiven<'a> {
    /// Mark what `walk` reaches, and answer the locals given away there.
    fn given(affine_types: AffineTypes<'a>, walk: impl FnOnce(&mut Self)) -> IndexSet<u32> {
        let mut marker = Self {
            affine_types,
            given: IndexSet::default(),
        };
        walk(&mut marker);
        marker.given
    }
}

impl TirRefVisitor for MarkGiven<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Move { expr: place } = &expr.kind
            && !expr.marks().unwritten
            && !self.affine_types.carried_by(place.type_id)
            && let Some(root) = local_index(field_root(place))
        {
            place.mark(|marks| marks.moves = true);
            self.given.insert(root);
        }
        self.walk_expr_in_frame(expr);
    }
}

/// Copy each variable a closure reads and its frame gives away. A closure
/// otherwise holds the storage of an unchanging variable itself, which the one
/// it is given to may write.
struct CopyGivenCaptures<'a> {
    affine_types: AffineTypes<'a>,
    frame: FrameLocals<'a>,
    /// The locals of the frame a `move` gives away.
    given: IndexSet<u32>,
}

impl TirMutVisitor for CopyGivenCaptures<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        let TirExprKind::Closure {
            params,
            captures,
            body,
            body_locals,
            ..
        } = &mut expr.kind
        else {
            self.walk_expr(expr);
            return;
        };
        CopyGivenCaptures {
            affine_types: self.affine_types,
            given: MarkGiven::given(self.affine_types, |marker| marker.visit_expr(body)),
            frame: FrameLocals::Closure {
                params: params.as_slice(),
                body_locals,
            },
        }
        .visit_expr(body);
        let mut copies = Vec::new();
        for capture in captures {
            let CaptureSource::Local(index) = capture.source else {
                continue;
            };
            let type_id = capture.type_id;
            if !self.given.contains(&index) || self.affine_types.carried_by(type_id) {
                continue;
            }
            let name = capture_copy_name(&capture.name);
            let copy = self.frame.alloc(name.clone(), type_id, false);
            copies.push(let_stmt(
                &name,
                copy,
                type_id,
                local_ref(index, &capture.name, type_id),
            ));
            capture.source = CaptureSource::Local(copy);
        }
        if !copies.is_empty() {
            *expr = hoist_block(expr.take(), copies);
        }
    }
}

/// What `place` is a part of, past its fields, payloads and elements, and the
/// casts that read it as another type of the same representation.
fn part_root_mut(place: &mut TirExpr) -> &mut TirExpr {
    let place = past_reinterprets_mut(place);
    if step(place).is_none_or(|(step, _)| step.is_reference()) {
        return place;
    }
    let (_, base) = step_mut(place).expect("the place takes a step");
    part_root_mut(base)
}

fn elaborate_function(func: &mut TirFunction, affine_types: AffineTypes, glue: &mut DropGlue) {
    if let Some(body) = &mut func.body {
        BindLentMoves {
            affine_types,
            frame: FrameLocals::Function {
                locals: &mut func.locals,
                local_count: &mut func.local_count,
            },
        }
        .visit_block(body);
        CopyGivenCaptures {
            affine_types,
            given: MarkGiven::given(affine_types, |marker| marker.visit_block(body)),
            frame: FrameLocals::Function {
                locals: &mut func.locals,
                local_count: &mut func.local_count,
            },
        }
        .visit_block(body);
    }
    if copied_to_callers(func) {
        strip_moves(func);
        return;
    }
    let implements_drop = drop_impl_of(func, &affine_types.tt.borrow()).is_some();
    let TirFunction {
        body: Some(body),
        params,
        locals,
        local_count,
        module_source,
        return_type,
        walks,
        ..
    } = func
    else {
        return;
    };
    let drop_self = implements_drop.then(|| params[0].local_index);

    // A parameter that owns an affine value is a local of the body's scope, so it
    // drops at the body's end unless the body moves it. A by-value `self` is
    // one.
    let owned: Vec<Live> = params
        .iter()
        .filter(|param| affine_types.carried_by(param.type_id))
        .map(|param| Live {
            local: param.local_index,
            name: param.name.clone(),
            type_id: param.type_id,
            origin: Origin::Bound,
        })
        .collect();
    if owned.is_empty() && !body_has_affine(body, affine_types) {
        StripMoves.visit_block(body);
        return;
    }

    let mut cx = Cx {
        affine_types,
        locals,
        local_base: 0,
        params_mut: Vec::new(),
        local_count: Some(local_count),
        scopes: Vec::new(),
        owners: Vec::new(),
        declarations: Vec::new(),
        targets: Vec::new(),
        expanding: Vec::new(),
        glue,
        walks: *walks,
        module: module_source.clone(),
        drop_self,
        moved_locals: moved_locals(|v| v.visit_block(body)),
    };
    let yields = cx.yields(*return_type);
    elab_scope(body, owned, ScopeKind::Block, yields, &mut cx);
}

/// Each type's `Drop::drop`, by the type's declaration.
type DropImpls = IndexMap<DefId, FunctionRef>;

/// The `Drop::drop` impls among `functions`, each with the module defining it:
/// before link a function's own `module_source` is not set. An instance is
/// left out, so a generic impl is named by its template.
fn drop_impls<'f>(
    functions: impl IntoIterator<Item = (ModuleSource, &'f Rc<RefCell<TirFunction>>)>,
    tt: &TypeTable,
) -> DropImpls {
    functions
        .into_iter()
        .filter_map(|(module, func_rc)| {
            let func = func_rc.borrow();
            if func.monomorph_info.is_some() {
                return None;
            }
            let implementor = drop_impl_of(&func, tt)?;
            Some((implementor, FunctionRef::from_resolved(&func, module)))
        })
        .collect()
}

/// The type `func` implements `Drop` for, where `func` is that impl's `drop`.
fn drop_impl_of(func: &TirFunction, tt: &TypeTable) -> Option<DefId> {
    let info = func.method_info.as_ref()?;
    if tt.implemented_item(info) != Some(CompilerItem::Drop) {
        return None;
    }
    info.receiver.head().def()
}

/// Whether lowering copies `func` to each caller, so it owns no parameter: a
/// trait's clause holder, clauses alone, or a function's `contract` clauses and
/// a call handing every parameter to its `unchecked` twin, which owns them.
fn copied_to_callers(func: &TirFunction) -> bool {
    if is_contract_holder(&func.name) {
        return true;
    }
    let Some(TirStmt {
        kind: TirStmtKind::Expr(call) | TirStmtKind::Return { value: Some(call) },
        ..
    }) = func.body.as_ref().and_then(|body| body.stmts.last())
    else {
        return false;
    };
    let TirExprKind::Call { func: callee, .. } = &call.kind else {
        return false;
    };
    checked_function_name(&callee.name).is_some_and(|checked| checked == func.name)
}

/// Cheap pre-check: does the body produce or bind any affine
/// value, or loop over a walk, whose locals a jump out of the loop drops? Lets
/// the pass skip the (vast majority of) functions that touch no
/// `affine_types`.
fn body_has_affine(block: &TirBlock, affine_types: AffineTypes) -> bool {
    let mut probe = AffineProbe {
        affine_types,
        found: false,
    };
    probe.visit_block(block);
    probe.found
}

struct AffineProbe<'a> {
    affine_types: AffineTypes<'a>,
    found: bool,
}

impl TirRefVisitor for AffineProbe<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.found |= matches!(stmt.kind, TirStmtKind::WalkLoop { .. });
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if self.found {
            return;
        }
        let moves = matches!(&expr.kind, TirExprKind::Call { func, args, .. }
        if func.intrinsic().is_some_and(|intrinsic| {
            MovingBuiltin::of(intrinsic, args.first().map(|arg| &arg.expr), self.affine_types).is_some()
        }));
        if moves || self.affine_types.carried_by(expr.type_id) {
            self.found = true;
            return;
        }
        // Into closures too: a body owning nothing affine still holds the
        // closures whose drops this pass elaborates.
        self.walk_expr(expr);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if !self.affine_types.pattern_bindings(pattern).is_empty() {
            self.found = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Drop-statement synthesis
// ---------------------------------------------------------------------------

/// The statements that drop `lives`, in order, each where it is not null.
fn drop_lives(lives: &[Live], cx: &mut Cx) -> Vec<TirStmt> {
    lives
        .iter()
        .flat_map(|live| {
            if cx.drop_self != Some(live.local) {
                let mut drops = drop_value(live.place(), live.type_id, cx);
                if live.origin == Origin::Declared && !drops.is_empty() {
                    drops.push(empty_place(live.place()));
                }
                return unless_moved(live.place(), drops);
            }
            let Layout::Holder { parts, .. } = cx.affine_types.layout(live.type_id) else {
                unreachable!("only a holder implements `Drop`");
            };
            let drops = drop_parts(live.place(), live.type_id, parts, cx);
            unless_moved(live.place(), drops)
        })
        .collect()
}

/// Drop what the place `place` holds, where a move has not emptied it.
fn drop_if_held(place: TirExpr, type_id: TypeId, cx: &mut Cx) -> Vec<TirStmt> {
    let drops = drop_value(place.clone(), type_id, cx);
    unless_moved(place, drops)
}

/// `drops`, run where a move has not emptied `place`.
fn unless_moved(place: TirExpr, drops: Vec<TirStmt>) -> Vec<TirStmt> {
    if drops.is_empty() {
        return drops;
    }
    let span = synth_span();
    let moved = builtin_call(Intrinsic::IsMoved, vec![place], TypeTable::BOOL);
    vec![if_stmt(
        not_expr(moved, span),
        TirBlock::new(drops, span),
        None,
    )]
}

/// The local whose value `stmt` drops, where it is what [`unless_moved`] makes.
pub(crate) fn dropped_local(stmt: &TirStmt) -> Option<u32> {
    if let TirStmtKind::If { condition, .. } = &stmt.kind
        && let TirExprKind::Unary {
            op: TirUnaryOp::Not,
            expr: moved,
        } = &condition.kind
        && let TirExprKind::Call { func, args, .. } = &moved.kind
        && func.is_intrinsic(Intrinsic::IsMoved)
        && let [place] = &args[..]
        && let TirExprKind::Local { index, .. } = place.expr.kind
    {
        return Some(index);
    }
    None
}

/// Drop a value nothing keeps: one discarded in statement position, or handed
/// to `builtin::drop`. Anything but a local is spilled first: a structural drop reads its scrutinee once per
/// field, which would evaluate the expression again each time.
fn drop_discarded(value: TirExpr, cx: &mut Cx) -> Vec<TirStmt> {
    let type_id = value.type_id;
    if matches!(value.kind, TirExprKind::Local { .. }) {
        return drop_if_held(value, type_id, cx);
    }
    let (local, name) = cx.alloc_local(type_id, "discarded");
    let mut stmts = vec![let_stmt(&name, local, type_id, value)];
    stmts.extend(drop_value(local_ref(local, &name, type_id), type_id, cx));
    stmts
}

/// Build the statements that release every Component Model resource reachable
/// from `scrutinee`, a value of type `type_id` that is not null. A part a move
/// emptied is skipped.
fn drop_value(scrutinee: TirExpr, type_id: TypeId, cx: &mut Cx) -> Vec<TirStmt> {
    match cx.affine_types.layout(type_id) {
        Layout::Resource if is_future_writable(type_id, cx) => {
            vec![unwritten_future_trap(type_id, cx)]
        }
        Layout::Resource => vec![expr_stmt(resource_drop_call(
            scrutinee,
            type_id,
            &cx.affine_types.tt.borrow(),
        ))],
        Layout::List { .. } | Layout::Array { .. } => drop_through_glue(scrutinee, type_id, cx),
        // A generic impl's instance is monomorphization's to make. It scans
        // the glue this pass adds, but not an instance body this pass
        // elaborates, which it has already scanned.
        Layout::Holder {
            drop_impl: Some(_),
            args,
            ..
        } if !args.is_empty() => drop_through_glue(scrutinee, type_id, cx),
        Layout::Holder {
            drop_impl: Some(drop_impl),
            ..
        } => vec![call_drop_impl(scrutinee, drop_impl)],
        Layout::Holder { parts, .. } => drop_parts(scrutinee, type_id, parts, cx),
        Layout::Opaque => Vec::new(),
    }
}

fn call_drop_impl(scrutinee: TirExpr, drop_impl: &FunctionRef) -> TirStmt {
    expr_stmt(TirExpr::new(
        TirExprKind::method_call(scrutinee, drop_impl.clone(), vec![], vec![]),
        TypeTable::UNIT,
        synth_span(),
    ))
}

fn is_future_writable(type_id: TypeId, cx: &Cx) -> bool {
    let tt = cx.affine_types.tt.borrow();
    tt.is_compiler_item_type(
        tt.representation_head(type_id),
        CompilerItem::FutureWritable,
    )
}

/// A `FutureWritable` reaching a drop was never written, since its write
/// consumes it. The Component Model traps on that drop, and nothing a drop
/// could write stands in for the value the reader waits for, so the trap names
/// the end (WEP: Affine Types).
fn unwritten_future_trap(type_id: TypeId, cx: &Cx) -> TirStmt {
    let type_name = cx.affine_types.tt.borrow().name(type_id);
    expr_stmt(panic_with(
        format!("`{type_name}` dropped before its write: its reader would wait forever"),
        cx,
    ))
}

/// A `panic(message)` call.
fn panic_with(message: String, cx: &Cx) -> TirExpr {
    let span = synth_span();
    let tt = cx.affine_types.tt.borrow();
    let def = tt.require_compiler_item_def(CompilerItem::String);
    let string_ty = tt
        .find_struct_type(StructDef::Decl(def))
        .expect("`String` is in the type table");
    common::panic_call(common::string_lit(message, string_ty, span), &tt, span)
}

/// Drop each part of `scrutinee`, a holder of type `type_id`, and not the
/// holder as a whole.
fn drop_parts(scrutinee: TirExpr, type_id: TypeId, parts: Parts, cx: &mut Cx) -> Vec<TirStmt> {
    if cx.expanding.contains(&type_id) {
        return drop_through_glue(scrutinee, type_id, cx);
    }
    cx.expanding.push(type_id);
    let stmts = match parts {
        Parts::Fields(fields) => drop_projected(scrutinee, &fields, cx),
        Parts::Cases(cases) => drop_variant(scrutinee, type_id, &cases, cx),
    };
    cx.expanding.pop();
    stmts
}

/// Drop `scrutinee`, a holder already being expanded, by calling its drop
/// glue. A holder naming a type parameter has no glue: this pass runs before
/// monomorphization, which would have to instantiate it.
fn drop_through_glue(scrutinee: TirExpr, type_id: TypeId, cx: &mut Cx) -> Vec<TirStmt> {
    let (name, home) = {
        let tt = cx.affine_types.tt.borrow();
        if tt.contains_type_param(type_id) {
            return Vec::new();
        }
        (
            drop_glue_name(&tt.mangle_type_arg_for_generic(type_id)),
            tt.synthesized_home(type_id),
        )
    };
    cx.glue.called.entry(name.clone()).or_insert(type_id);
    vec![expr_stmt(common::synthesized_call(
        &name,
        vec![scrutinee],
        TypeTable::UNIT,
        home,
    ))]
}

/// Drop each affine field / tuple element of `scrutinee` in
/// declaration order, projecting it with a `FieldAccess`, where a move has not
/// emptied it, and leave it null. `scrutinee` is a place expression (a local
/// reference), so cloning it per field is cheap.
fn drop_projected(scrutinee: TirExpr, fields: &[(u32, TypeId)], cx: &mut Cx) -> Vec<TirStmt> {
    let mut stmts = Vec::new();
    for field in affine_fields(&scrutinee, fields, cx) {
        let field_ty = field.type_id;
        stmts.extend(drop_if_held(field.clone(), field_ty, cx));
        stmts.push(empty_place(field));
    }
    stmts
}

/// The affine fields of `scrutinee`, each projected.
fn affine_fields(scrutinee: &TirExpr, fields: &[(u32, TypeId)], cx: &Cx) -> Vec<TirExpr> {
    fields
        .iter()
        .filter(|(_, field_ty)| cx.carries_affine(*field_ty))
        .map(|(index, field_ty)| {
            field_access(
                scrutinee.clone(),
                *index,
                *field_ty,
                synth_span(),
                &cx.affine_types.tt.borrow(),
            )
        })
        .collect()
}

/// `place = null`: what a move leaves in the place it moved out of.
pub(crate) fn empty_place(place: TirExpr) -> TirStmt {
    let null = TirExpr::new(TirExprKind::Null, place.type_id, synth_span());
    expr_stmt(assign(place, null))
}

/// Drop each slot of the list `list` below its length, where a move has not
/// emptied it. A slot at or past the length holds nothing.
fn drop_list_slots(list: TirExpr, slots_ty: TypeId, elem: TypeId, cx: &mut Cx) -> Vec<TirStmt> {
    let span = synth_span();
    let tt = cx.affine_types.tt;
    let field = |seq: SeqField, type_id| {
        field_access(list.clone(), seq.index(), type_id, span, &tt.borrow())
    };
    let (slots, slots_name) = cx.alloc_local(slots_ty, "slots");
    let slots_ref_ty = cx.affine_types.tt.borrow_mut().make_ref(slots_ty);
    let array = common::ref_expr(local_ref(slots, &slots_name, slots_ty), slots_ref_ty, span);
    let mut stmts = vec![let_stmt(
        &slots_name,
        slots,
        slots_ty,
        field(SeqField::Backing, slots_ty),
    )];
    stmts.extend(drop_slots(
        &array,
        common::i32_const(0),
        field(SeqField::Len, TypeTable::I32),
        elem,
        cx,
    ));
    stmts
}

/// Drop each slot of `array`, where a move has not emptied it.
fn drop_array_slots(array: TirExpr, elem: TypeId, cx: &mut Cx) -> Vec<TirStmt> {
    let span = synth_span();
    let array_ref_ty = cx.affine_types.tt.borrow_mut().make_ref(array.type_id);
    let array = common::ref_expr(array, array_ref_ty, span);
    let len = builtin_call(Intrinsic::ArrayLen, vec![array.clone()], TypeTable::I32);
    drop_slots(&array, common::i32_const(0), len, elem, cx)
}

/// The loop that drops each slot of `array` from `start` up to `end`, where a
/// move has not emptied it.
fn drop_slots(
    array: &TirExpr,
    start: TirExpr,
    end: TirExpr,
    elem: TypeId,
    cx: &mut Cx,
) -> Vec<TirStmt> {
    let span = synth_span();
    let (end_local, end_name) = cx.alloc_local(TypeTable::I32, "end");
    let (index, index_name) = cx.alloc_local(TypeTable::I32, "index");
    cx.locals.last_mut().expect("allocated above").is_mut = true;
    let (slot, slot_name) = cx.alloc_local(elem, "slot");
    let index_ref = || local_ref(index, &index_name, TypeTable::I32);
    let in_range = binary(
        TirBinaryOp::Lt,
        index_ref(),
        local_ref(end_local, &end_name, TypeTable::I32),
        TypeTable::BOOL,
    );
    let mut body = vec![
        if_stmt(
            not_expr(in_range, span),
            TirBlock::new(vec![common::break_stmt()], span),
            None,
        ),
        let_stmt(&slot_name, slot, elem, read_slot(array, index_ref(), elem)),
    ];
    body.extend(drop_if_held(local_ref(slot, &slot_name, elem), elem, cx));
    body.push(expr_stmt(assign(
        index_ref(),
        binary(
            TirBinaryOp::Add,
            index_ref(),
            common::i32_const(1),
            TypeTable::I32,
        ),
    )));
    vec![
        let_stmt(&end_name, end_local, TypeTable::I32, end),
        common::let_mut_stmt(&index_name, index, TypeTable::I32, start),
        common::loop_stmt(TirBlock::new(body, span)),
    ]
}

/// Drop a variant structurally via a synthesized `match`, an arm per case.
fn drop_variant(
    scrutinee: TirExpr,
    variant_ty: TypeId,
    cases: &[(String, u32, TypeId)],
    cx: &mut Cx,
) -> Vec<TirStmt> {
    let arms = cases
        .iter()
        .map(|(name, index, payload)| variant_drop_arm(variant_ty, name, *index, *payload, cx))
        .collect();
    vec![match_stmt(scrutinee, arms)]
}

/// Build one arm of a variant's structural-drop `match`: the case's payload,
/// where it is affine, bound to a fresh local and dropped; an empty
/// body otherwise.
fn variant_drop_arm(
    variant_ty: TypeId,
    case_name: &str,
    case_index: u32,
    payload_ty: TypeId,
    cx: &mut Cx,
) -> TirMatchArm {
    let (binding, body_stmts) = if cx.carries_affine(payload_ty) {
        let (payload_local, payload_name) = cx.alloc_local(payload_ty, "drop_v");
        let drops = drop_value(
            local_ref(payload_local, &payload_name, payload_ty),
            payload_ty,
            cx,
        );
        (Some((payload_name, payload_local)), drops)
    } else {
        (None, Vec::new())
    };
    case_arm(
        variant_ty,
        case_name.to_string(),
        case_index,
        payload_ty,
        binding,
        body_stmts,
    )
}

// ---------------------------------------------------------------------------
// Block / statement elaboration
// ---------------------------------------------------------------------------

/// What a block is run as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Block,
    /// A loop's body: one iteration, which owns the temporaries its loop's
    /// head spills.
    Iteration,
}

/// Where a block's last statement's value goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// Nowhere: it is discarded as any other statement's is.
    Discarded,
    /// To what consumes the block.
    Consumed,
    /// To a referencing position, which reads the place the block ends in
    /// (see [`is_temporary`]).
    Referenced,
}

/// Elaborate `block` in place as a scope that opens declaring `declared`. Its
/// locals drop at its end where it falls through. A statement of the source
/// owns the temporaries spilled in it, and so does a statement no owner
/// encloses, such as one of a synthesized body. An iteration owns those no
/// statement in it owns. Its last statement's value goes where `tail` says.
fn elab_scope(block: &mut TirBlock, declared: Vec<Live>, kind: ScopeKind, tail: Tail, cx: &mut Cx) {
    let depth = cx.open_scope(declared);
    let first_scope_declaration = cx.declarations.len();
    if kind == ScopeKind::Iteration {
        cx.owners.push(Owner::Scope(depth));
    }
    let stmts = std::mem::take(&mut block.stmts);
    let mut out: Vec<TirStmt> = Vec::new();
    let mut diverged = false;
    let last = stmts.len().wrapping_sub(1);
    for (idx, mut stmt) in stmts.into_iter().enumerate() {
        if diverged {
            // No path reaches it, so nothing drops there and a move takes nothing.
            StripMoves.visit_stmt(&mut stmt);
            out.push(stmt);
            continue;
        }
        let stmt_tail = if idx == last { tail } else { Tail::Discarded };
        let owns = stmt.written || cx.owners.is_empty();
        let first_declared = cx.scopes[depth].lives.len();
        let first_out = out.len();
        let first_declaration = cx.declarations.len();
        diverged = divergence::tir_stmt_always_exits(&cx.affine_types.tt.borrow(), &stmt);
        if owns {
            cx.owners.push(Owner::Statement(depth));
        }
        elab_stmt(stmt, cx, stmt_tail, &mut out);
        if owns {
            cx.owners.pop();
            if !diverged {
                let spilled = take_temporaries(cx, first_declared);
                let drops = drop_lives(&spilled, cx);
                if stmt_tail == Tail::Discarded {
                    out.extend(drops);
                } else {
                    // The block's value is this statement's: keep it past the drops.
                    let tail = out.split_off(first_out);
                    out.extend(append_block_drops(tail, drops, cx));
                }
            }
            let declarations = cx.declarations.split_off(first_declaration);
            out.splice(first_out..first_out, declarations);
        }
    }
    if kind == ScopeKind::Iteration {
        cx.owners.pop();
        let declarations = cx.declarations.split_off(first_scope_declaration);
        out.splice(0..0, declarations);
    }
    let scope = cx.scopes.pop().expect("pushed above");
    if !diverged {
        let lives: Vec<Live> = scope.lives.into_iter().rev().collect();
        let drops = drop_lives(&lives, cx);
        out = append_block_drops(out, drops, cx);
    }
    block.stmts = out;
}

/// Take the temporaries the innermost scope declared from `first` on,
/// innermost first.
fn take_temporaries(cx: &mut Cx, first: usize) -> Vec<Live> {
    let scope = cx.scopes.last_mut().expect("a scope is open");
    let (temporaries, kept): (Vec<Live>, Vec<Live>) = scope
        .lives
        .drain(first..)
        .partition(|live| live.origin == Origin::Temporary);
    scope.lives.extend(kept);
    temporaries.into_iter().rev().collect()
}

/// Append end-of-scope `drops` to a block's statements without changing the
/// block's value.
///
/// A block expression's value is its last statement (see
/// [`crate::tir::block_result_type`]). Naively appending the drop statements
/// would make the block evaluate to the last drop (`Unit`) and miscompile
/// `let x = { ... }`. So when the block yields a value, the original
/// statements are nested into an inner block expression, its value bound to a
/// fresh local, the drops run, and that local is re-emitted as the value.
fn append_block_drops(stmts: Vec<TirStmt>, drops: Vec<TirStmt>, cx: &mut Cx) -> Vec<TirStmt> {
    if drops.is_empty() {
        return stmts;
    }
    let span = synth_span();
    let inner = TirBlock { stmts, span };
    let result_ty = tir::block_result_type(&cx.affine_types.tt.borrow(), &inner);
    if cx.yields(result_ty) == Tail::Discarded {
        // The drops can simply run last.
        let mut out = inner.stmts;
        out.extend(drops);
        return out;
    }
    // Preserve the value: `let $block_v = { <stmts> }; <drops>; $block_v`.
    let (v, vname) = cx.alloc_local(result_ty, "block_v");
    let inner_expr = TirExpr::new(TirExprKind::Block(inner), result_ty, span);
    let mut out = vec![let_stmt(&vname, v, result_ty, inner_expr)];
    out.extend(drops);
    out.push(expr_stmt(local_ref(v, &vname, result_ty)));
    out
}

/// [`append_block_drops`] for an expression, which keeps its value.
fn append_expr_drops(expr: &mut TirExpr, drops: Vec<TirStmt>, cx: &mut Cx) {
    if drops.is_empty() {
        return;
    }
    if let TirExprKind::Block(block) = &mut expr.kind {
        let stmts = std::mem::take(&mut block.stmts);
        block.stmts = append_block_drops(stmts, drops, cx);
    } else {
        wrap_in_block(expr, |value| {
            append_block_drops(vec![expr_stmt(value)], drops, cx)
        });
    }
}

/// Elaborate a block in place as a fresh nested scope.
fn elab_block(block: &mut TirBlock, tail: Tail, cx: &mut Cx) {
    elab_scope(block, Vec::new(), ScopeKind::Block, tail, cx);
}

/// Elaborate `block`, the body `label` names, or the loop's body (`None`).
fn elab_target_body(block: &mut TirBlock, label: Option<String>, tail: Tail, cx: &mut Cx) {
    let kind = if label.is_none() {
        ScopeKind::Iteration
    } else {
        ScopeKind::Block
    };
    let depth = cx.scopes.len();
    cx.targets.push(BreakTarget {
        label,
        broken: depth,
        continued: depth,
    });
    elab_scope(block, Vec::new(), kind, tail, cx);
    cx.targets.pop();
}

/// Elaborate the `body` of the walk loop binding `lent`, which each turn owns
/// where the walk gives its elements away.
fn elab_walk_body(body: &mut TirBlock, lent: u32, cx: &mut Cx) {
    let element = &cx.locals[(lent - cx.local_base) as usize];
    let given = cx.carries_affine(element.type_id).then(|| Live {
        local: lent,
        name: element.name.clone(),
        type_id: element.type_id,
        origin: Origin::Bound,
    });
    let broken = cx.open_scope(Vec::new());
    cx.scopes[broken].walk = Some(lent);
    // A turn that only hands its element on holds nothing once it has.
    if given.is_some()
        && let [turn] = &mut body.stmts[..]
        && let TirStmtKind::Yield { value, leave } = &mut turn.kind
        && let TirExprKind::Move { expr: element } = &mut value.kind
        && local_index(element) == Some(lent)
    {
        *value = detached(element.take());
        leave.stmts = cx.drop_scopes_from(0);
        cx.scopes.pop();
        return;
    }
    cx.targets.push(BreakTarget {
        label: None,
        broken,
        continued: broken + 1,
    });
    elab_scope(
        body,
        given.into_iter().collect(),
        ScopeKind::Iteration,
        Tail::Discarded,
        cx,
    );
    cx.targets.pop();
    cx.scopes.pop();
}

/// Elaborate one statement, appending the result to `out`.
fn elab_stmt(stmt: TirStmt, cx: &mut Cx, tail: Tail, out: &mut Vec<TirStmt>) {
    let span = stmt.span;
    match stmt.kind {
        TirStmtKind::Let {
            name,
            local_index,
            is_mut,
            type_id,
            value,
            storage,
        } => {
            // A binding reify made owns nothing of its own. Where the source
            // takes the operand's value, the binding holds it as the
            // temporary it was there, until the read hands it on; anywhere
            // else it reads what owns the value.
            let operand = value
                .as_ref()
                .is_some_and(|v| v.marks().operand && cx.carries_affine(type_id));
            let handed_on = operand && cx.moved_locals.contains(&local_index);
            let reads_owner = operand && !handed_on;
            if handed_on {
                let value = elab_value_expr(value.expect("an operand binding has its value"), cx);
                own_temporary(local_index, &name, type_id, cx);
                out.push(expr_stmt(assign(
                    local_ref(local_index, &name, type_id),
                    value,
                )));
                return;
            }
            let value = value.map(|mut value| {
                elab_expr(&mut value, !reads_owner, cx);
                value
            });
            if cx.carries_affine(type_id) && !reads_owner {
                cx.declare(Live {
                    local: local_index,
                    name: name.clone(),
                    type_id,
                    origin: if value.is_some() {
                        Origin::Bound
                    } else {
                        Origin::Declared
                    },
                });
            }
            out.push(TirStmt::new(
                TirStmtKind::Let {
                    name,
                    local_index,
                    is_mut,
                    type_id,
                    value,
                    storage,
                },
                span,
            ));
        }

        // The pattern consumes its value as an arm's does: the parts no
        // binding takes drop once the bindings hold theirs.
        TirStmtKind::LetDestructure { pattern, mut value } => {
            let bindings = cx.affine_types.pattern_bindings(&pattern);
            let extracts = !bindings.is_empty();
            let entry = consumed_scrutinee(&mut value, &[(&pattern, true)], extracts, cx)
                .map_or_else(Vec::new, |place| consume_matched(&pattern, place, cx));
            for live in bindings {
                cx.declare(live);
            }
            out.push(TirStmt::new(
                TirStmtKind::LetDestructure { pattern, value },
                span,
            ));
            out.extend(entry);
        }

        TirStmtKind::Expr(expr) => {
            let mut elaborated = expr;
            elab_expr(&mut elaborated, tail != Tail::Referenced, cx);
            // An assignment is typed as the value it stores, which its target
            // now owns, and a lent place stays its owner's: nothing is
            // discarded.
            let discards = !matches!(elaborated.kind, TirExprKind::Assign { .. })
                && !held_elsewhere(&elaborated);
            if tail == Tail::Discarded && discards && cx.carries_affine(elaborated.type_id) {
                out.extend(drop_discarded(elaborated, cx));
            } else {
                out.push(TirStmt::new(TirStmtKind::Expr(elaborated), span));
            }
        }

        TirStmtKind::TaskReturn { value } => {
            let value = elab_value_expr(value, cx);
            out.push(TirStmt::new(TirStmtKind::TaskReturn { value }, span));
        }

        // What the scope owns drops where the scope ends, past the use. A walk
        // that is left here never reaches that end.
        TirStmtKind::Yield { value, mut leave } => {
            let value = elab_value_expr(value, cx);
            if cx.walks {
                leave.stmts = cx.drop_scopes_from(0);
            }
            out.push(TirStmt::new(TirStmtKind::Yield { value, leave }, span));
        }

        TirStmtKind::WalkLoop {
            call,
            lent,
            mut body,
        } => {
            let call = elab_value_expr(call, cx);
            elab_walk_body(&mut body, lent, cx);
            out.push(TirStmt::new(
                TirStmtKind::WalkLoop { call, lent, body },
                span,
            ));
        }

        TirStmtKind::LeaveWalk { .. } => unreachable!("this pass alone emits it"),

        TirStmtKind::Return { value } => {
            let value = value.map(|v| elab_value_expr(v, cx));
            let drops = cx.drop_scopes_from(0);
            leave_after_drops(value, drops, span, cx, out, |value| TirStmtKind::Return {
                value,
            });
        }

        TirStmtKind::If {
            condition,
            mut then_block,
            else_block,
        } => {
            let condition = elab_value_expr(condition, cx);
            elab_block(&mut then_block, Tail::Discarded, cx);
            let else_block = else_block.map(|mut block| {
                elab_block(&mut block, Tail::Discarded, cx);
                block
            });
            out.push(TirStmt::new(
                TirStmtKind::If {
                    condition,
                    then_block,
                    else_block,
                },
                span,
            ));
        }

        TirStmtKind::Loop { mut body } => {
            elab_target_body(&mut body, None, Tail::Discarded, cx);
            out.push(TirStmt::new(TirStmtKind::Loop { body }, span));
        }

        TirStmtKind::LabeledBlock { label, mut block } => {
            elab_target_body(&mut block, Some(label.clone()), Tail::Discarded, cx);
            out.push(TirStmt::new(
                TirStmtKind::LabeledBlock { label, block },
                span,
            ));
        }

        TirStmtKind::Break { label, value } => {
            let value = value.map(|v| elab_value_expr(v, cx));
            // `break` drops what every scope it leaves declared.
            let depth = cx.target(label.as_deref()).broken;
            let drops = cx.drop_scopes_from(depth);
            leave_after_drops(value, drops, span, cx, out, |value| TirStmtKind::Break {
                label,
                value,
            });
        }

        TirStmtKind::Continue => {
            let depth = cx.target(None).continued;
            let drops = cx.drop_scopes_from(depth);
            leave_after_drops(None, drops, span, cx, out, |_| TirStmtKind::Continue);
        }

        TirStmtKind::VariadicForOf { .. } => {
            // Type-pack `for` expansion is resolved post-monomorphize; leave its
            // body untouched (it holds no affine value in practice).
            let mut stmt = stmt;
            if let TirStmtKind::VariadicForOf { iterable, .. } = &mut stmt.kind {
                elab_expr(iterable, true, cx);
            }
            out.push(stmt);
        }
    }
}

/// Emit `drops`, then the statement `leave` builds around `value`. With drops
/// to run, `value` is spilled ahead of them: it may refer to a value they
/// drop.
fn leave_after_drops(
    value: Option<TirExpr>,
    drops: Vec<TirStmt>,
    span: Span,
    cx: &mut Cx,
    out: &mut Vec<TirStmt>,
    leave: impl FnOnce(Option<TirExpr>) -> TirStmtKind,
) {
    let value = match value {
        Some(value) if !drops.is_empty() => {
            let ty = value.type_id;
            let (tmp, tmp_name) = cx.alloc_local(ty, "drop_spill");
            out.push(let_stmt(&tmp_name, tmp, ty, value));
            Some(local_ref(tmp, &tmp_name, ty))
        }
        value => value,
    };
    out.extend(drops);
    out.push(TirStmt::new(leave(value), span));
}

// ---------------------------------------------------------------------------
// Expression elaboration
// ---------------------------------------------------------------------------

/// Elaborate an expression whose value is transferred to its consumer: a
/// `let`, a `return`, an argument, a statement's own value.
fn elab_value_expr(mut expr: TirExpr, cx: &mut Cx) -> TirExpr {
    elab_expr(&mut expr, true, cx);
    expr
}

/// Elaborate the operands of one expression, in evaluation order. The
/// expression owns what it consumes only once every operand is evaluated. Until
/// the last one that may leave, a temporary holds each value already evaluated,
/// so the way out drops it.
fn elab_operands<'e>(
    operands: impl IntoIterator<Item = &'e mut TirExpr>,
    consuming: bool,
    cx: &mut Cx,
) {
    let mut operands: Vec<&mut TirExpr> = operands.into_iter().collect();
    let held = |operand: &TirExpr, cx: &Cx| consuming && cx.carries_affine(operand.type_id);
    let last_leaving = if operands.iter().any(|operand| held(operand, cx)) {
        let tt = cx.affine_types.tt.borrow();
        operands
            .iter()
            .rposition(|operand| divergence::tir_expr_may_leave(&tt, operand))
    } else {
        None
    };
    let mut holders = Vec::new();
    for (at, operand) in operands.iter_mut().enumerate() {
        elab_expr(operand, consuming, cx);
        if last_leaving.is_some_and(|last| at < last) && held(operand, cx) {
            holders.push(spill_temporary(operand, cx));
        } else if last_leaving == Some(at) {
            let handed_on = holders.drain(..).map(empty_place).collect();
            append_expr_drops(operand, handed_on, cx);
        }
    }
}

/// Elaborate `expr` in place, in evaluation order: empty every place an
/// affine value moves out of, spill every temporary it only references (see
/// [`spill_temporary`]), and elaborate each nested scope.
///
/// `consuming` is `true` when the position transfers ownership of the value
/// placed in it. A referencing position (`&x`, a `&self` receiver, a field read,
/// an operator operand, a `matches` test) transfers nothing.
///
/// The match is exhaustive so a new `TirExprKind` cannot silently escape
/// ownership accounting: a missed move drops twice, a missed reference leaks.
fn elab_expr(expr: &mut TirExpr, consuming: bool, cx: &mut Cx) {
    if !consuming && is_temporary(expr, cx) && cx.carries_affine(expr.type_id) {
        elab_expr(expr, true, cx);
        spill_temporary(expr, cx);
        return;
    }
    let type_id = expr.type_id;
    let span = expr.span;
    let mut dropped = None;
    let mut stores = false;
    let mut moving = None;
    match &mut expr.kind {
        TirExprKind::Move { .. } => {
            // A copyable value's move is a copy, which any position may read.
            assert!(
                consuming || !cx.carries_affine(type_id),
                "a move sits where its value is consumed: {span:?}"
            );
            unwrap_move(expr);
            take_moved(expr, cx);
        }
        TirExprKind::Local { .. } => {
            assert!(
                !consuming || !cx.carries_affine(type_id),
                "a place an affine value moves out of is marked `Move`: {span:?}"
            );
        }
        TirExprKind::ListViewOf { .. } => {
            unreachable!("synthesis::list_view expands every conversion before drops")
        }
        // The widened value is rebuilt from the one it consumes.
        TirExprKind::Widen { value } => elab_expr(value, true, cx),

        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: inner,
        } => elab_expr(inner, false, cx),
        // A dereference reads through a reference, which owns nothing.
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: inner,
        } => elab_expr(inner, false, cx),
        // Casts and projections keep the surrounding ownership context:
        // `&(h as Fields)` must still see `h` as referenced.
        TirExprKind::Unary { expr: inner, .. }
        | TirExprKind::Convert { expr: inner, .. }
        | TirExprKind::Reinterpret { expr: inner }
        | TirExprKind::TupleZip { expr: inner }
        | TirExprKind::TupleLen { expr: inner } => {
            elab_expr(inner, consuming, cx);
        }
        TirExprKind::TupleSpread { .. } => {
            unreachable!("instantiating a generic body expands every spread before drops")
        }
        // A payload cannot be emptied on its own, so taking it moves the
        // variant it is read from.
        TirExprKind::VariantPayload { expr: inner, .. } => {
            assert!(
                !consuming || !cx.carries_affine(type_id) || !is_place(inner, cx),
                "a payload an affine value moves out of is marked `Move`: {span:?}"
            );
            elab_expr(inner, consuming, cx);
        }
        TirExprKind::FieldAccess { expr: inner, .. } => {
            if consuming && cx.carries_affine(type_id) {
                assert!(
                    !is_place(inner, cx),
                    "a field an affine value moves out of is marked `Move`: {span:?}"
                );
                take_field(expr, cx);
            } else {
                // Reading a field that owns nothing leaves the aggregate whole.
                elab_expr(inner, false, cx);
            }
        }
        // Tag inspection / `matches` test: reads the discriminant only.
        TirExprKind::VariantTag { expr: inner } | TirExprKind::VariantTest { expr: inner, .. } => {
            elab_expr(inner, false, cx);
        }

        TirExprKind::Call { func, args, .. } => {
            // `is_moved` reads the place it tests; taking it would empty it.
            let consumes_args = !func.is_intrinsic(Intrinsic::IsMoved);
            elab_operands(args.iter_mut().map(|arg| &mut arg.expr), consumes_args, cx);
            moving = func.intrinsic().and_then(|intrinsic| {
                MovingBuiltin::of(
                    intrinsic,
                    args.first().map(|arg| &arg.expr),
                    cx.affine_types,
                )
            });
            if func.is_intrinsic(Intrinsic::Drop) {
                let (_, [arg]) = args.split_mut() else {
                    unreachable!("`builtin::drop` takes one value");
                };
                dropped = Some(arg.expr.take());
            }
        }
        TirExprKind::CmRawCall { args, .. } => elab_operands(args, true, cx),
        TirExprKind::IndirectCall { callee, args } => {
            elab_operands(iter::once(&mut **callee).chain(args), true, cx);
        }

        // Every operator takes its operands by reference.
        TirExprKind::Binary { left, right, .. } => {
            elab_expr(left, false, cx);
            // A short-circuit operand that does not run leaves its temporaries
            // empty, and dropping an empty place drops nothing.
            elab_expr(right, false, cx);
        }
        TirExprKind::Assign { target, value } => {
            elab_expr(target, false, cx);
            elab_expr(value, true, cx);
            stores = cx.carries_affine(target.type_id);
        }
        // An element read leaves its container whole.
        TirExprKind::Index { expr: base, index } => {
            elab_expr(base, false, cx);
            elab_expr(index, true, cx);
        }
        TirExprKind::GlobalVarSet { value, .. } => {
            elab_expr(value, true, cx);
        }

        TirExprKind::Block(block) => {
            let tail = match cx.yields(type_id) {
                Tail::Consumed if !consuming => Tail::Referenced,
                tail => tail,
            };
            elab_block(block, tail, cx);
        }
        TirExprKind::LabeledBlock { label, block, .. } => {
            elab_target_body(block, Some(label.clone()), cx.yields(type_id), cx);
        }
        TirExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            elab_expr(condition, true, cx);
            elab_block(then_branch, cx.yields(type_id), cx);
            if let Some(else_branch) = else_branch {
                elab_block(else_branch, cx.yields(type_id), cx);
            }
        }
        TirExprKind::Match {
            expr: scrutinee,
            arms,
        } => elab_match(scrutinee, arms, cx.yields(type_id), cx),
        TirExprKind::WithHandler { .. } => {
            unreachable!("effect dispatch desugars `with` ahead of drop elaboration")
        }
        TirExprKind::ContextSlot { .. } => {}
        TirExprKind::WithContext { installs, body } => {
            for install in installs {
                elab_expr(&mut install.record, true, cx);
            }
            elab_block(body, cx.yields(type_id), cx);
        }

        TirExprKind::StructLiteral { fields, .. } => {
            let owns_fields = !cx.affine_types.is_template(type_id);
            elab_operands(
                fields.iter_mut().map(|field| &mut field.value),
                owns_fields,
                cx,
            );
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            elab_operands(elements, true, cx);
        }
        TirExprKind::VariantConstruct { payload, .. } => {
            if let Some(payload) = payload {
                elab_expr(payload, true, cx);
            }
        }
        TirExprKind::TypePackExpansion { call_expr, .. } => {
            elab_expansion(call_expr, cx);
        }
        TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
            elab_expr(iterable, true, cx);
            elab_expansion(body, cx);
        }
        TirExprKind::GlobalVarGet { .. } => {}

        TirExprKind::Closure {
            params,
            body,
            body_locals,
            ..
        } => elab_closure(params, body, body_locals, cx),

        TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::FuncRef { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::EnumConstruct { .. } => {}
    }
    if let Some(value) = dropped {
        let drops = drop_discarded(value, cx);
        *expr = TirExpr::new(
            TirExprKind::Block(TirBlock::new(drops, span)),
            type_id,
            span,
        );
    }
    if stores {
        elab_store(expr, cx);
    }
    if let Some(builtin) = moving {
        elab_moving_builtin(expr, builtin, cx);
    }
}

/// A storage builtin that moves an affine element, the places `core` is
/// trusted rather than checked (WEP: Affine Types).
#[derive(Clone, Copy)]
enum MovingBuiltin {
    /// `replace(r, v)`: store `v` where `r` points and return what was there.
    /// It has no lowering of its own, so it expands for every type.
    Replace,
    /// `array_take`: reads a slot, and empties it where the element is affine.
    /// Like `replace`, it expands for every type.
    Take { elem: TypeId, affine: bool },
    /// `array_set`: drops what the slot held, and writes into the object a
    /// slot holding one holds.
    Set(TypeId),
    /// `array_move`: empties the source slots the destination does not cover.
    Move,
    /// `array_release`: drops what the slots held.
    Release(TypeId),
}

impl MovingBuiltin {
    /// The moving builtin `intrinsic` is, given its first argument `first`; an
    /// array builtin over an element that is not affine moves nothing.
    fn of(
        intrinsic: Intrinsic,
        first: Option<&TirExpr>,
        affine_types: AffineTypes,
    ) -> Option<MovingBuiltin> {
        match intrinsic {
            Intrinsic::Replace => return Some(MovingBuiltin::Replace),
            Intrinsic::ArrayTake
            | Intrinsic::ArraySet
            | Intrinsic::ArrayMove
            | Intrinsic::ArrayRelease => {}
            _ => return None,
        }
        let array = first.expect("an array builtin takes its array first");
        let elem = {
            let tt = affine_types.tt.borrow();
            match tt.get(tt.peel_refs(array.type_id)) {
                ResolvedType::BuiltinArray(elem) => *elem,
                other => unreachable!("an array builtin takes an array, not {other:?}"),
            }
        };
        let affine = affine_types.carried_by(elem);
        Some(match intrinsic {
            Intrinsic::ArrayTake => MovingBuiltin::Take { elem, affine },
            _ if !affine => return None,
            Intrinsic::ArraySet => MovingBuiltin::Set(elem),
            Intrinsic::ArrayMove => MovingBuiltin::Move,
            _ => MovingBuiltin::Release(elem),
        })
    }
}

/// Expand the call `expr` of `builtin`, its arguments elaborated already.
fn elab_moving_builtin(expr: &mut TirExpr, builtin: MovingBuiltin, cx: &mut Cx) {
    let span = expr.span;
    let type_id = expr.type_id;
    let TirExprKind::Call { func, args, .. } = &mut expr.kind else {
        unreachable!("a builtin is called");
    };
    let intrinsic = func.intrinsic().expect("a builtin");
    if let MovingBuiltin::Replace = builtin {
        let detached = detached_projection(&args[0].expr, &cx.affine_types.tt.borrow()).cloned();
        if let Some(place) = detached
            && !cx.carries_affine(place.type_id)
        {
            *expr = replace_projection(place, args[1].expr.clone(), span, cx);
            return;
        }
    }
    let mut stmts = Vec::new();
    let args: Vec<TirExpr> = std::mem::take(args)
        .into_vec()
        .into_iter()
        .map(|arg| {
            let ty = arg.expr.type_id;
            let (local, local_name) = cx.alloc_local(ty, "arg");
            stmts.push(let_stmt(&local_name, local, ty, arg.expr));
            local_ref(local, &local_name, ty)
        })
        .collect();
    let raw = |args: &[TirExpr]| builtin_call(intrinsic, args.to_vec(), type_id);
    let tail = match builtin {
        MovingBuiltin::Replace => Some(replace_through(&args[0], &args[1], &mut stmts, cx)),
        MovingBuiltin::Take { elem, affine } => {
            let read = read_slot(&args[0], args[1].clone(), elem);
            if affine {
                let (local, local_name) = cx.alloc_local(elem, "taken");
                stmts.push(let_stmt(&local_name, local, elem, read));
                stmts.push(release_slots(
                    &args[0],
                    args[1].clone(),
                    common::i32_const(1),
                ));
                Some(local_ref(local, &local_name, elem))
            } else {
                Some(read)
            }
        }
        MovingBuiltin::Set(elem) => {
            let (local, local_name) = cx.alloc_local(elem, "held");
            stmts.push(let_stmt(
                &local_name,
                local,
                elem,
                read_slot(&args[0], args[1].clone(), elem),
            ));
            let held = local_ref(local, &local_name, elem);
            if cx.affine_types.is_object(elem) {
                let repoint = expr_stmt(raw(&args));
                stmts.push(store_into_object(held, args[2].clone(), repoint, cx));
            } else {
                stmts.extend(drop_if_held(held, elem, cx));
                stmts.push(expr_stmt(raw(&args)));
            }
            None
        }
        MovingBuiltin::Move => {
            stmts.push(expr_stmt(raw(&args)));
            stmts.extend(vacate_moved(&args, cx));
            None
        }
        MovingBuiltin::Release(elem) => {
            let end = binary(
                TirBinaryOp::Add,
                args[1].clone(),
                args[2].clone(),
                TypeTable::I32,
            );
            stmts.extend(drop_slots(&args[0], args[1].clone(), end, elem, cx));
            stmts.push(expr_stmt(raw(&args)));
            None
        }
    };
    stmts.extend(tail.map(expr_stmt));
    *expr = TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        type_id,
        span,
    );
}

/// The field `reference` is a detached `&mut` of, if it is one: a copy of the
/// field, which a call argument stores back once the call returns. Bound to a
/// local, it would have no such point.
fn detached_projection<'e>(reference: &'e TirExpr, tt: &TypeTable) -> Option<&'e TirExpr> {
    let TirExprKind::Unary {
        op: TirUnaryOp::MutRef,
        expr: place,
    } = &reference.kind
    else {
        return None;
    };
    (matches!(
        place.kind,
        TirExprKind::FieldAccess { .. } | TirExprKind::Index { .. }
    ) && mut_ref_detaches(tt, place))
    .then_some(place)
}

/// `replace(&mut place, value)` as the copy in and out a call argument is:
/// the place read, `value` evaluated, then stored to the place. The place is
/// spelled twice, so its steps are hoisted first.
fn replace_projection(mut place: TirExpr, value: TirExpr, span: Span, cx: &mut Cx) -> TirExpr {
    let type_id = place.type_id;
    let mut stmts = Vec::new();
    let type_table = cx.affine_types.tt;
    let slots_mut = slots_mut(&cx.params_mut, cx.locals);
    hoist_place(
        &type_table.borrow(),
        &slots_mut,
        &mut place,
        &mut |step, storage| {
            let step_type = step.type_id;
            let (local, name) = cx.alloc_local(step_type, "place");
            stmts.push(TirStmt::new(
                TirStmtKind::Let {
                    name: name.clone(),
                    local_index: local,
                    is_mut: false,
                    type_id: step_type,
                    value: Some(step.take()),
                    storage,
                },
                synth_span(),
            ));
            *step = local_ref(local, &name, step_type);
        },
    );
    let (old, old_name) = cx.alloc_local(type_id, "replaced");
    let (new, new_name) = cx.alloc_local(type_id, "arg");
    stmts.extend([
        let_stmt(&old_name, old, type_id, detached(place.clone())),
        let_stmt(&new_name, new, type_id, value),
        expr_stmt(assign(place, local_ref(new, &new_name, type_id))),
        expr_stmt(local_ref(old, &old_name, type_id)),
    ]);
    TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        type_id,
        span,
    )
}

/// `array_get_value(array, index)`: the slot's value, which stays in it.
fn read_slot(array: &TirExpr, index: TirExpr, elem: TypeId) -> TirExpr {
    builtin_call(Intrinsic::ArrayGetValue, vec![array.clone(), index], elem)
}

/// `array_release(array, offset, len)`: the slots emptied, what they held
/// owned elsewhere.
fn release_slots(array: &TirExpr, offset: TirExpr, len: TirExpr) -> TirStmt {
    expr_stmt(builtin_call(
        Intrinsic::ArrayRelease,
        vec![array.clone(), offset, len],
        TypeTable::UNIT,
    ))
}

/// Empty the source slots of `array_move(dst, dst_offset, src, src_offset,
/// len)` that the destination range does not cover: what they held moved, so
/// a later drop of the source range drops nothing twice. Within one array the
/// ranges may overlap; across two the whole source range empties.
fn vacate_moved(args: &[TirExpr], cx: &Cx) -> Vec<TirStmt> {
    let [dst, dst_offset, src, src_offset, len] = args else {
        unreachable!("`array_move` takes five arguments");
    };
    let array = |reference: &TirExpr| {
        let tt = cx.affine_types.tt.borrow();
        let (ResolvedType::Ref(array) | ResolvedType::MutRef(array)) = *tt.get(reference.type_id)
        else {
            unreachable!("`array_move` takes its arrays by reference");
        };
        deref_expr(reference.clone(), array, synth_span())
    };
    let same_array = builtin_call(
        Intrinsic::RefEq,
        vec![array(dst), array(src)],
        TypeTable::BOOL,
    );
    let int = |op, left: &TirExpr, right: &TirExpr| {
        binary(op, left.clone(), right.clone(), TypeTable::I32)
    };
    let lesser = |a: TirExpr, b: TirExpr, op| {
        let less = binary(op, a.clone(), b.clone(), TypeTable::BOOL);
        builtin_call(Intrinsic::Select, vec![less, a, b], TypeTable::I32)
    };
    let min = |a, b| lesser(a, b, TirBinaryOp::Lt);
    let max = |a, b| lesser(a, b, TirBinaryOp::Gt);
    let span = synth_span();
    // Moving right leaves `src_offset..min(dst_offset, src_end)`; moving left
    // leaves `max(dst_end, src_offset)..src_end`.
    let src_end = int(TirBinaryOp::Add, src_offset, len);
    let right = release_slots(
        src,
        src_offset.clone(),
        min(int(TirBinaryOp::Sub, dst_offset, src_offset), len.clone()),
    );
    let left_start = max(int(TirBinaryOp::Add, dst_offset, len), src_offset.clone());
    let left = release_slots(
        src,
        left_start.clone(),
        binary(TirBinaryOp::Sub, src_end, left_start, TypeTable::I32),
    );
    let moves_right = binary(
        TirBinaryOp::Gt,
        dst_offset.clone(),
        src_offset.clone(),
        TypeTable::BOOL,
    );
    let moves_left = binary(
        TirBinaryOp::Lt,
        dst_offset.clone(),
        src_offset.clone(),
        TypeTable::BOOL,
    );
    let shifted = if_stmt(
        moves_right,
        TirBlock::new(vec![right], span),
        Some(TirBlock::new(
            vec![if_stmt(moves_left, TirBlock::new(vec![left], span), None)],
            span,
        )),
    );
    let across = release_slots(src, src_offset.clone(), len.clone());
    vec![if_stmt(
        same_array,
        TirBlock::new(vec![shifted], span),
        Some(TirBlock::new(vec![across], span)),
    )]
}

/// `replace(reference, value)` on the locals holding its arguments: what
/// `reference` points to is returned, and `value` takes its place. An object
/// keeps its identity, so references to it see the new content: the two
/// exchange what they hold, and `value`'s object, holding the old content, is
/// returned. Anything else is read out and the place repointed.
fn replace_through(
    reference: &TirExpr,
    value: &TirExpr,
    stmts: &mut Vec<TirStmt>,
    cx: &mut Cx,
) -> TirExpr {
    let type_id = value.type_id;
    let span = synth_span();
    let place = common::deref_expr(reference.clone(), type_id, span);
    if let Layout::Resource = cx.affine_types.layout(type_id) {
        stmts.push(expr_stmt(builtin_call(
            Intrinsic::SwapHandles,
            vec![place, value.clone()],
            TypeTable::UNIT,
        )));
        return value.clone();
    }
    if let Some(fields) = cx.affine_types.fields_written_in_place(type_id) {
        exchange_fields(fields, &place, value, stmts, cx);
        return value.clone();
    }
    let (local, name) = cx.alloc_local(type_id, "replaced");
    stmts.push(let_stmt(&name, local, type_id, detached(place.clone())));
    stmts.push(expr_stmt(assign(place, value.clone())));
    local_ref(local, &name, type_id)
}

/// A read of a place whose next write replaces what it held, which the read
/// therefore hands over as a `move` does.
fn detached(place: TirExpr) -> TirExpr {
    place.mark(|marks| marks.moves = true);
    place
}

/// Exchange what the places `a` and `b`, of one type with `fields`, hold. A
/// field whose assignment may write into the object it holds exchanges that
/// object's fields in turn: the handle taken from `a` would see the write.
fn exchange_fields(
    fields: Vec<(u32, TypeId)>,
    a: &TirExpr,
    b: &TirExpr,
    stmts: &mut Vec<TirStmt>,
    cx: &mut Cx,
) {
    for (index, field_ty) in fields {
        let tt = cx.affine_types.tt;
        let project =
            |of: &TirExpr| field_access(of.clone(), index, field_ty, synth_span(), &tt.borrow());
        let (in_a, in_b) = (project(a), project(b));
        if let Some(nested) = cx.affine_types.fields_written_in_place(field_ty) {
            exchange_fields(nested, &in_a, &in_b, stmts, cx);
            continue;
        }
        let (local, local_name) = cx.alloc_local(field_ty, "exchanged");
        stmts.push(let_taken_stmt(&local_name, local, field_ty, in_a.clone()));
        stmts.push(expr_stmt(assign(in_a, in_b.clone())));
        stmts.push(expr_stmt(assign(
            in_b,
            local_ref(local, &local_name, field_ty),
        )));
    }
}

/// Elaborate a closure body as the function it is. It reads captured values
/// through `Capture` and numbers its own locals, parameters first, so it gets
/// a frame of its own.
fn elab_closure(
    params: &[TirLocal],
    body: &mut TirExpr,
    body_locals: &mut Vec<TirLocal>,
    cx: &mut Cx,
) {
    let owned: Vec<Live> = params
        .iter()
        .enumerate()
        .filter(|(_, param)| cx.carries_affine(param.type_id))
        .map(|(index, param)| Live {
            local: index as u32,
            name: param.name.clone(),
            type_id: param.type_id,
            origin: Origin::Bound,
        })
        .collect();
    let mut probe = AffineProbe {
        affine_types: cx.affine_types,
        found: false,
    };
    probe.visit_expr(body);
    if owned.is_empty() && !probe.found {
        StripMoves.visit_expr(body);
        return;
    }
    let mut inner = Cx {
        affine_types: cx.affine_types,
        locals: body_locals,
        local_base: params.len() as u32,
        params_mut: params.iter().map(|param| param.is_mut).collect(),
        local_count: None,
        scopes: Vec::new(),
        owners: Vec::new(),
        declarations: Vec::new(),
        targets: Vec::new(),
        expanding: Vec::new(),
        glue: cx.glue,
        walks: false,
        module: cx.module.clone(),
        drop_self: None,
        moved_locals: moved_locals(|v| v.visit_expr(body)),
    };
    let yields = inner.yields(body.type_id);
    let mut block = into_block(body);
    elab_scope(&mut block, owned, ScopeKind::Block, yields, &mut inner);
    body.kind = TirExprKind::Block(block);
}

/// Whether `expr` names a place a move can empty: a local owning an affine
/// value, or a field of one. A field read through a reference owns nothing.
fn is_place(expr: &TirExpr, cx: &Cx) -> bool {
    let root = field_root(expr);
    matches!(root.kind, TirExprKind::Local { .. }) && cx.carries_affine(root.type_id)
}

/// The reference `expr`, a field of an object that reference points to,
/// reaches it through: a slot that object owns, though no move can empty it.
/// `None` where `expr` is no such field.
fn reference_under_field<'a>(expr: &'a mut TirExpr, cx: &Cx) -> Option<&'a mut TirExpr> {
    let (Step::Field, object) = step_mut(expr)? else {
        return None;
    };
    reference_under_place(object, cx)
}

/// The reference `object`, or the field chain rooted in it, starts from.
fn reference_under_place<'a>(object: &'a mut TirExpr, cx: &Cx) -> Option<&'a mut TirExpr> {
    if cx.affine_types.tt.borrow().is_reference(object.type_id) {
        return Some(object);
    }
    match step_mut(object)? {
        (Step::Field, inner) => reference_under_place(inner, cx),
        (Step::Deref, reference) => Some(reference),
        _ => None,
    }
}

/// Replace the place `expr` with its value, emptying the place:
/// `{ let $moved = place; place = null; $moved }`.
fn take_place(expr: &mut TirExpr, cx: &mut Cx) {
    let place = expr.clone();
    empty_after(expr, place, cx);
}

/// Replace `expr` with its value, computed before `place` is emptied.
fn empty_after(expr: &mut TirExpr, place: TirExpr, cx: &mut Cx) {
    let type_id = expr.type_id;
    let (local, name) = cx.alloc_local(type_id, "moved");
    wrap_in_block(expr, |value| {
        vec![
            let_stmt(&name, local, type_id, value),
            empty_place(place),
            expr_stmt(local_ref(local, &name, type_id)),
        ]
    });
}

/// Replace the move `expr` with the place it moves out of.
fn unwrap_move(expr: &mut TirExpr) {
    let TirExprKind::Move { expr: place } = std::mem::replace(&mut expr.kind, TirExprKind::Unit)
    else {
        unreachable!("`unwrap_move` takes a move");
    };
    *expr = *place;
}

/// Remove the moves of `function`, which no drop elaboration will read.
pub fn strip_moves(function: &mut TirFunction) {
    if let Some(body) = &mut function.body {
        StripMoves.visit_block(body);
    }
}

/// Remove the moves of a body drop elaboration leaves as it is, one owning no
/// affine value: a move there takes nothing.
struct StripMoves;

impl TirMutVisitor for StripMoves {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if matches!(expr.kind, TirExprKind::Move { .. }) {
            unwrap_move(expr);
        }
        self.walk_expr(expr);
    }
}

/// Take the value of the place `expr`, which a `Move` marked, emptying the
/// place. A payload cannot be emptied on its own, so taking it empties the
/// variant it is read from.
fn take_moved(expr: &mut TirExpr, cx: &mut Cx) {
    // An instance whose `affine` parameter is bound to a copyable type
    // has nothing to take.
    if !cx.carries_affine(expr.type_id) {
        elab_expr(expr, false, cx);
        return;
    }
    let span = expr.span;
    match &mut expr.kind {
        TirExprKind::Local { .. } => take_place(expr, cx),
        TirExprKind::FieldAccess { expr: base, .. } => {
            assert!(is_place(base, cx), "a field moves out of a place: {span:?}");
            elab_expr(base, false, cx);
            take_place(expr, cx);
        }
        TirExprKind::VariantPayload { expr: base, .. } => {
            assert!(
                is_place(base, cx),
                "a payload moves out of a place: {span:?}"
            );
            elab_expr(base, false, cx);
            let place = (**base).clone();
            empty_after(expr, place, cx);
        }
        _ => unreachable!("only a place moves: {span:?}"),
    }
}

/// Move the affine field `expr` reads out of the aggregate a temporary holds,
/// spilling it first, so its other fields drop when the statement ends. One
/// read through a reference moves nothing here: the move check reports it.
fn take_field(expr: &mut TirExpr, cx: &mut Cx) {
    let TirExprKind::FieldAccess { expr: base, .. } = &mut expr.kind else {
        unreachable!("`take_field` takes a field access");
    };
    if is_temporary(base, cx) {
        elab_expr(base, true, cx);
        let type_id = base.type_id;
        let (local, name) = spill_as_local(base, cx);
        let value = std::mem::replace(&mut **base, local_ref(local, &name, type_id));
        take_place(expr, cx);
        let TirExprKind::Block(block) = &mut expr.kind else {
            unreachable!("`take_place` leaves a block");
        };
        let spill = assign(local_ref(local, &name, type_id), value);
        block.stmts.insert(0, expr_stmt(spill));
        return;
    }
    elab_expr(base, false, cx);
}

/// The locals of one frame that a read moves out of, whole or by a field, a
/// closure's frame left out: its locals are numbered apart.
fn moved_locals(walk: impl FnOnce(&mut MovedLocals)) -> IndexSet<u32> {
    let mut moved = MovedLocals(IndexSet::default());
    walk(&mut moved);
    moved.0
}

struct MovedLocals(IndexSet<u32>);

impl TirRefVisitor for MovedLocals {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Closure { .. } => return,
            TirExprKind::Move { expr: moved } => {
                if let TirExprKind::Local { index, .. } = &field_root(moved).kind {
                    self.0.insert(*index);
                }
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// Whether evaluating `expr` produces a fresh value rather than reading a
/// place. Referencing such a value leaves it with no owner but the statement.
/// A block ending in a place it does not move reads that place: synthesized
/// code builds one to run statements ahead of a borrow.
fn is_temporary(expr: &TirExpr, cx: &Cx) -> bool {
    if let TirExprKind::Block(block) = &expr.kind {
        return !block.stmts.last().is_some_and(
            |stmt| matches!(&stmt.kind, TirStmtKind::Expr(tail) if is_place(tail, cx)),
        );
    }
    matches!(
        expr.kind,
        // A place given away is no longer its owner's.
        TirExprKind::Move { .. }
            | TirExprKind::Call { .. }
            | TirExprKind::CmRawCall { .. }
            | TirExprKind::IndirectCall { .. }
            | TirExprKind::StructLiteral { .. }
            | TirExprKind::TupleLiteral { .. }
            | TirExprKind::ArrayLiteral { .. }
            | TirExprKind::VariantConstruct { .. }
            | TirExprKind::LabeledBlock { .. }
            | TirExprKind::WithContext { .. }
            | TirExprKind::If { .. }
            | TirExprKind::Match { .. }
            | TirExprKind::Convert { .. }
            | TirExprKind::Reinterpret { .. }
    )
}

/// Move the referenced temporary `expr` into a fresh local, in place and so in
/// evaluation order (`{ $temp = expr; $temp }`), living until its owner ends.
/// Returns the local.
fn spill_temporary(expr: &mut TirExpr, cx: &mut Cx) -> TirExpr {
    let type_id = expr.type_id;
    let (local, name) = spill_as_local(expr, cx);
    let value = std::mem::replace(expr, local_ref(local, &name, type_id));
    wrap_in_block(expr, |read| {
        vec![
            expr_stmt(assign(local_ref(local, &name, type_id), value)),
            expr_stmt(read),
        ]
    });
    local_ref(local, &name, type_id)
}

/// Declare a local living until its owner ends, to hold the temporary `expr`
/// evaluates to; the caller assigns it. It is declared empty ahead of its owner
/// (see [`Cx::declarations`]).
fn spill_as_local(expr: &TirExpr, cx: &mut Cx) -> (u32, String) {
    let type_id = expr.type_id;
    let (local, name) = cx.alloc_local(type_id, "temp");
    own_temporary(local, &name, type_id, cx);
    (local, name)
}

/// Make `local` hold a temporary living until its owner ends; the caller
/// assigns it. It is declared empty ahead of that owner (see
/// [`Cx::declarations`]).
fn own_temporary(local: u32, name: &str, type_id: TypeId, cx: &mut Cx) {
    cx.locals[(local - cx.local_base) as usize].is_mut = true;
    let empty = TirExpr::new(TirExprKind::Null, type_id, synth_span());
    cx.declarations
        .push(let_mut_stmt(name, local, type_id, empty));
    let owner = *cx
        .owners
        .last()
        .expect("a temporary is spilled inside a statement");
    let (scope, origin) = match owner {
        Owner::Statement(scope) => (scope, Origin::Temporary),
        Owner::Scope(scope) => (scope, Origin::Bound),
    };
    cx.scopes[scope].lives.push(Live {
        local,
        name: name.to_string(),
        type_id,
        origin,
    });
}

/// Elaborate the store `expr` of an affine value. What the place held drops
/// once the stored value is computed, since computing it may read it. A place
/// holding an object takes the stored value's content, so every reference to
/// the place sees it, and the stored value's own object is zeroed. A null
/// place, one a move emptied, takes the stored reference.
fn elab_store(expr: &mut TirExpr, cx: &mut Cx) {
    let span = expr.span;
    let TirExprKind::Assign { target, value } = &mut expr.kind else {
        unreachable!("`elab_store` takes an assignment");
    };
    let type_id = target.type_id;
    let field_through_reference = reference_under_field(target, cx).is_some();
    let through = match &target.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: reference,
        } => Some((**reference).clone()),
        _ if is_place(target, cx) || field_through_reference => None,
        _ => return,
    };
    let mut target = (**target).clone();
    let value = value.take();
    let (local, name) = cx.alloc_local(type_id, "stored");
    let stored = local_ref(local, &name, type_id);
    let mut stmts = vec![let_stmt(&name, local, type_id, value)];
    // The store reads the place for its drop as well as writing it, so a
    // reference reaching it is read once, as a store through `*r` reads `r`.
    if let Some(reference) = reference_under_field(&mut target, cx) {
        *reference = read_once(reference.take(), &mut stmts, cx);
    }
    let is_object = cx.affine_types.is_object(type_id);
    match through {
        Some(reference) => {
            // Dropping a struct reads the reference per field.
            let reference = read_once(reference, &mut stmts, cx);
            let place = common::deref_expr(reference, type_id, span);
            if is_object {
                stmts.push(refuse_self_store(place.clone(), stored.clone(), cx));
            }
            stmts.extend(drop_if_held(place.clone(), type_id, cx));
            stmts.push(expr_stmt(assign(place, stored.clone())));
            if is_object {
                stmts.extend(zero_object(stored, cx));
            }
        }
        None if is_object => {
            let repoint = expr_stmt(assign(target.clone(), stored.clone()));
            stmts.push(store_into_object(target, stored, repoint, cx));
        }
        None => {
            stmts.extend(drop_if_held(target.clone(), type_id, cx));
            stmts.push(expr_stmt(assign(target, stored)));
        }
    }
    *expr = TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        TypeTable::UNIT,
        span,
    );
}

/// `reference` as a local: itself where it is one, else spilled into one by a
/// statement pushed onto `stmts`.
fn read_once(reference: TirExpr, stmts: &mut Vec<TirStmt>, cx: &mut Cx) -> TirExpr {
    if matches!(reference.kind, TirExprKind::Local { .. }) {
        return reference;
    }
    let ref_ty = reference.type_id;
    let (local, name) = cx.alloc_local(ref_ty, "store_ref");
    stmts.push(let_stmt(&name, local, ref_ty, reference));
    local_ref(local, &name, ref_ty)
}

/// Drop what the object `place` holds and move `stored`'s content into it, so
/// every reference to the place sees it, zeroing `stored`'s own object. Where a
/// move emptied `place`, `repoint` stores the reference instead.
fn store_into_object(place: TirExpr, stored: TirExpr, repoint: TirStmt, cx: &mut Cx) -> TirStmt {
    let span = place.span;
    let type_id = place.type_id;
    let mut write = drop_value(place.clone(), type_id, cx);
    let ref_ty = cx.affine_types.tt.borrow_mut().make_mut_ref(type_id);
    let into = common::deref_expr(
        common::mut_ref_expr(place.clone(), ref_ty, span),
        type_id,
        span,
    );
    write.push(expr_stmt(assign(into, stored.clone())));
    write.extend(zero_object(stored, cx));
    let moved = builtin_call(Intrinsic::IsMoved, vec![place], TypeTable::BOOL);
    if_stmt(
        moved,
        TirBlock::new(vec![repoint], span),
        Some(TirBlock::new(write, span)),
    )
}

/// Trap where a store through a reference would move `stored` into the object
/// it already is, `place`: the move into `stored` nulled the only place that
/// owned it, and a reference owns nothing (WEP: Affine Types).
fn refuse_self_store(place: TirExpr, stored: TirExpr, cx: &Cx) -> TirStmt {
    let type_name = cx.affine_types.tt.borrow().name(stored.type_id);
    let trap = panic_with(
        format!(
            "a store through a reference moves `{type_name}` into the object it was moved out \
             of, which nothing would own"
        ),
        cx,
    );
    if_stmt(
        builtin_call(Intrinsic::RefEq, vec![place, stored], TypeTable::BOOL),
        TirBlock::new(vec![expr_stmt(trap)], synth_span()),
        None,
    )
}

/// Zero `value`'s object, whose content moved into another: a box's handle
/// becomes 0 and a struct's affine fields null.
fn zero_object(value: TirExpr, cx: &Cx) -> Vec<TirStmt> {
    match cx.affine_types.layout(value.type_id) {
        Layout::Resource => vec![expr_stmt(builtin_call(
            Intrinsic::ZeroHandle,
            vec![value],
            TypeTable::UNIT,
        ))],
        Layout::Holder {
            parts: Parts::Fields(fields),
            ..
        } => affine_fields(&value, &fields, cx)
            .into_iter()
            .map(empty_place)
            .collect(),
        Layout::List { .. } | Layout::Array { .. } | Layout::Holder { .. } | Layout::Opaque => {
            Vec::new()
        }
    }
}

/// Elaborate `expr`, expanded once per pack element, as an owner of its own:
/// what it declares (its temporaries) drops once its value is computed.
fn elab_expansion(expr: &mut TirExpr, cx: &mut Cx) {
    let depth = cx.open_scope(Vec::new());
    cx.owners.push(Owner::Scope(depth));
    let first_declaration = cx.declarations.len();
    elab_expr(expr, true, cx);
    cx.owners.pop();
    let scope = cx.scopes.pop().expect("pushed above");
    let lives: Vec<Live> = scope.lives.into_iter().rev().collect();
    let drops = drop_lives(&lives, cx);
    append_expr_drops(expr, drops, cx);
    let declarations = cx.declarations.split_off(first_declaration);
    if declarations.is_empty() {
        return;
    }
    if !matches!(expr.kind, TirExprKind::Block(_)) {
        wrap_in_block(expr, |value| vec![expr_stmt(value)]);
    }
    let TirExprKind::Block(block) = &mut expr.kind else {
        unreachable!("wrapped above");
    };
    block.stmts.splice(0..0, declarations);
}

/// Replace `expr` with a block of the same type, built from its value.
fn wrap_in_block(expr: &mut TirExpr, build: impl FnOnce(TirExpr) -> Vec<TirStmt>) {
    let type_id = expr.type_id;
    let span = expr.span;
    let value = expr.take();
    *expr = TirExpr::new(
        TirExprKind::Block(TirBlock::new(build(value), span)),
        type_id,
        span,
    );
}

/// Elaborate a `match`: its scrutinee, then each arm as a scope declaring the
/// arm's bindings. Entering an arm consumes a scrutinee that moved or is a
/// temporary: the parts no binding takes drop, and the scrutinee is emptied,
/// before the body runs. A temporary is spilled first, so an arm that does not
/// consume leaves it for its statement to drop.
/// Each arm's value goes where the match's does, `yields`: an arm whose block
/// ends in a value the match does not take discards it.
fn elab_match(scrutinee: &mut TirExpr, arms: &mut [TirMatchArm], yields: Tail, cx: &mut Cx) {
    // An arm that does not consume the scrutinee owns nothing it binds.
    let bindings: Vec<Vec<Live>> = arms
        .iter()
        .map(|arm| {
            if arm.consumes {
                cx.affine_types.pattern_bindings(&arm.pattern)
            } else {
                Vec::new()
            }
        })
        .collect();
    let patterns: Vec<(&TirPattern, bool)> = arms
        .iter()
        .map(|arm| (&arm.pattern, arm.consumes))
        .collect();
    let extracts = bindings.iter().any(|arm_bindings| !arm_bindings.is_empty());
    let place = consumed_scrutinee(scrutinee, &patterns, extracts, cx);
    let mut taken = IndexSet::default();
    for (arm, arm_bindings) in arms.iter_mut().zip(bindings) {
        let consumed = place.clone().filter(|_| arm.consumes);
        if let Some(guard) = arm.guard.as_mut() {
            elab_expr(guard, true, cx);
        }
        let mut block = into_block(&mut arm.body);
        elab_scope(&mut block, arm_bindings, ScopeKind::Block, yields, cx);
        // Inserted once the body is elaborated: emptying the scrutinee is a
        // move, not a store that drops what it replaces.
        if let Some(place) = consumed {
            let entry = if matches!(arm.pattern, TirPattern::Wildcard)
                && owns_nothing_but(place.type_id, &taken, cx)
            {
                vec![empty_place(place)]
            } else {
                consume_matched(&arm.pattern, place, cx)
            };
            block.stmts.splice(0..0, entry);
        }
        if let TirPattern::Variant {
            case_index,
            bindings,
            ..
        } = &arm.pattern
            && arm.guard.is_none()
            && !bindings.iter().any(TirPattern::is_refutable)
        {
            taken.insert(*case_index);
        }
        // An arm whose value is discarded may have dropped it, ending in no
        // value of its own type.
        let type_id = if yields == Tail::Discarded {
            tir::block_result_type(&cx.affine_types.tt.borrow(), &block)
        } else {
            arm.body.type_id
        };
        arm.body = TirExpr::new(TirExprKind::Block(block), type_id, arm.body.span);
    }
}

/// Elaborate the scrutinee of `patterns`, each paired with whether it
/// consumes, answering the place a consuming pattern empties: the place a move
/// names, or the local a value no place holds spills into. A place read without
/// a move is only borrowed, so no consuming pattern may bind an affine value out
/// of it. A temporary every pattern consumes whole, binding all it holds, needs
/// no local. `extracts`: whether a consuming pattern binds an affine value out
/// of it.
fn consumed_scrutinee(
    scrutinee: &mut TirExpr,
    patterns: &[(&TirPattern, bool)],
    extracts: bool,
    cx: &mut Cx,
) -> Option<TirExpr> {
    // A moved place stays put until a pattern consuming it is entered.
    let moved = matches!(scrutinee.kind, TirExprKind::Move { .. });
    if moved {
        unwrap_move(scrutinee);
    }
    if !cx.carries_affine(scrutinee.type_id) {
        elab_expr(scrutinee, false, cx);
        return None;
    }
    if is_place(scrutinee, cx) {
        assert!(
            moved || !extracts,
            "a scrutinee an affine value moves out of is marked `Move`: {:?}",
            scrutinee.span
        );
        elab_expr(scrutinee, false, cx);
        return moved.then(|| scrutinee.clone());
    }
    assert!(!moved, "only a place moves: {:?}", scrutinee.span);
    // A value read through a reference (`*self`), or a block ending in a place,
    // is still its owner's: entering an arm drops none of it.
    if !is_temporary(scrutinee, cx) {
        elab_expr(scrutinee, extracts, cx);
        return None;
    }
    // `drop_unbound` reads its place only to build the drops, so a probe
    // answers whether there are any.
    let probe = TirExpr::new(TirExprKind::Null, scrutinee.type_id, synth_span());
    let leaves = patterns.iter().any(|(pattern, consumes)| {
        !consumes || !drop_unbound(pattern, probe.clone(), cx).is_empty()
    });
    elab_expr(scrutinee, true, cx);
    leaves.then(|| spill_temporary(scrutinee, cx))
}

/// Whether a variant of `type_id` in none of the cases `taken` has nothing to
/// drop, as an `Option` that is no `Some` has not.
fn owns_nothing_but(type_id: TypeId, taken: &IndexSet<u32>, cx: &Cx) -> bool {
    let Layout::Holder {
        parts: Parts::Cases(cases),
        drop_impl: None,
        ..
    } = cx.affine_types.layout(type_id)
    else {
        return false;
    };
    cases
        .iter()
        .all(|(_, index, payload)| taken.contains(index) || !cx.carries_affine(*payload))
}

/// What entering `pattern`, which matched `place`, does to it: the parts no
/// binding takes drop, and the place is emptied.
fn consume_matched(pattern: &TirPattern, place: TirExpr, cx: &mut Cx) -> Vec<TirStmt> {
    let mut stmts = drop_unbound(pattern, place.clone(), cx);
    stmts.push(empty_place(place));
    stmts
}

/// Drop each part of `place` that `pattern`, which it matched, binds nothing
/// of: what a by-value pattern leaves of its scrutinee (WEP: Affine Types).
fn drop_unbound(pattern: &TirPattern, place: TirExpr, cx: &mut Cx) -> Vec<TirStmt> {
    let type_id = place.type_id;
    if !cx.carries_affine(type_id) {
        return Vec::new();
    }
    // The `self` of a `Drop::drop` body gives up its fields one by one.
    let destructures = match cx.affine_types.layout(type_id) {
        Layout::Holder {
            drop_impl: None, ..
        } => true,
        Layout::Holder { .. } => {
            matches!(place.kind, TirExprKind::Local { index, .. } if cx.drop_self == Some(index))
        }
        Layout::Resource | Layout::List { .. } | Layout::Array { .. } | Layout::Opaque => false,
    };
    match pattern {
        TirPattern::Binding { .. } | TirPattern::Narrow { name: Some(_), .. } => Vec::new(),
        TirPattern::Struct { fields, .. } if destructures => {
            let listed: IndexMap<u32, &TirPattern> = fields
                .iter()
                .map(|field| (field.field_index, &field.pattern))
                .collect();
            drop_unbound_fields(&place, |index| listed.get(&index).copied(), cx)
        }
        TirPattern::Tuple(elements, _) => {
            drop_unbound_fields(&place, |index| elements.get(index as usize), cx)
        }
        TirPattern::Variant {
            case_index,
            bindings,
            payload_type,
            ..
        } if destructures => {
            assert!(bindings.len() <= 1, "a case has one payload");
            let payload = TirExpr::new(
                TirExprKind::VariantPayload {
                    expr: Box::new(place),
                    case_index: *case_index,
                    payload_type: *payload_type,
                },
                *payload_type,
                synth_span(),
            );
            match bindings.first() {
                Some(binding) => drop_unbound(binding, payload, cx),
                None if cx.carries_affine(*payload_type) => {
                    drop_if_held(payload, *payload_type, cx)
                }
                None => Vec::new(),
            }
        }
        TirPattern::Or(alternatives) if !cx.affine_types.pattern_bindings(pattern).is_empty() => {
            drop_unbound_alternatives(alternatives, place, cx)
        }
        // What implements `Drop` gives up no part, which the move check holds.
        TirPattern::Struct { .. } | TirPattern::Variant { .. } | TirPattern::Or(_) => {
            assert!(
                cx.affine_types.pattern_bindings(pattern).is_empty(),
                "nothing moves out of a type that implements `Drop`: {pattern:?}"
            );
            drop_if_held(place, type_id, cx)
        }
        TirPattern::Wildcard
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::Narrow { name: None, .. }
        | TirPattern::PerInstance { .. } => drop_if_held(place, type_id, cx),
    }
}

/// Drop each affine field of `place` that its pattern, which
/// `listed` answers by field index, binds nothing of. A field the pattern
/// leaves out binds nothing.
fn drop_unbound_fields<'p>(
    place: &TirExpr,
    listed: impl Fn(u32) -> Option<&'p TirPattern>,
    cx: &mut Cx,
) -> Vec<TirStmt> {
    let Layout::Holder {
        parts: Parts::Fields(fields),
        ..
    } = cx.affine_types.layout(place.type_id)
    else {
        unreachable!("a struct or tuple pattern matches a holder of fields");
    };
    let mut stmts = Vec::new();
    for field in affine_fields(place, &fields, cx) {
        let TirExprKind::FieldAccess { field_index, .. } = field.kind else {
            unreachable!("`affine_fields` projects each field");
        };
        let field_ty = field.type_id;
        stmts.extend(match listed(field_index) {
            Some(pattern) => drop_unbound(pattern, field, cx),
            None => drop_if_held(field, field_ty, cx),
        });
    }
    stmts
}

/// Drop what the alternative of an or-pattern that matched `place` binds
/// nothing of, through a `match` that finds which one it was.
fn drop_unbound_alternatives(
    alternatives: &[TirPattern],
    place: TirExpr,
    cx: &mut Cx,
) -> Vec<TirStmt> {
    let arms = alternatives
        .iter()
        .map(|alternative| {
            let drops = drop_unbound(alternative, place.clone(), cx);
            let mut pattern = alternative.clone();
            BindNothing.visit_pattern(&mut pattern);
            block_arm(pattern, drops)
        })
        .collect();
    vec![match_stmt(place, arms)]
}

/// Turn each binding of a pattern into a wildcard, so matching it again stores
/// into no local the arm's own match bound.
struct BindNothing;

impl TirMutVisitor for BindNothing {
    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        if matches!(pattern, TirPattern::Binding { .. }) {
            *pattern = TirPattern::Wildcard;
        }
        self.walk_pattern(pattern);
    }
}

/// `body`, an arm's or a closure's, as a block, leaving a unit in its place.
fn into_block(body: &mut TirExpr) -> TirBlock {
    let span = body.span;
    let taken = std::mem::replace(body, TirExpr::new(TirExprKind::Unit, body.type_id, span));
    match taken.kind {
        TirExprKind::Block(block) => block,
        _ => TirBlock::new(vec![expr_stmt(taken)], span),
    }
}
