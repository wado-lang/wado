//! Body globalization — hoist a constant, read-only aggregate `let` into a
//! shared module global, so Wasm 3.0 GC builds it once at instantiation. Two
//! gates carry the soundness: the initializer must be a side-effect-free
//! constant with no free locals, and every use a reading position — including
//! the callee's parameter or the field a by-value constant lands in, uncopied.

use cranelift_entity::EntityRef;
use std::cell::{OnceCell, RefCell};
use std::sync::RwLockReadGuard;

use crate::call_args::CallArgs;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::nir::{FuncRef, NirFunction, NirGlobal, NirUnaryOp};
use crate::nir_arena::{
    BlockId, BlockNode, Body, ExprBody, ExprId, ExprKind, ExprNode, NodeRef, Operand, StmtId,
    StmtKind, StmtNode,
};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;
use crate::tir::{ArrayElementAccess, BuiltinDeclarations, ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::arena_query::{
    MarkerBuiltins, RareRuns, bare_promoted_local, bare_promoted_reads, buried_promoted_reads,
    cold_functions_of, collect_reads, expr_mentions_local, is_local, promoted_local_reads,
    promoted_reads_at, reachable_nodes, strip_refs,
};
use crate::ast::Visibility;
use crate::compiler_trace;
use crate::name::{CONST_OBJ_GLOBAL_PREFIX, MODULES_INIT_FUNCTION, is_module_init_function};
use crate::nir::aggregate_fields;
use crate::nir::{FuncId, StructDecls};
use crate::nir_arena::ArenaCallArg;
use crate::nir_value_graph::builder::is_const_value;
use crate::nir_value_graph::{ValueId, ValueKind, null_kind};
use crate::niri::is_ctfe_eligible;
use crate::optimize::arena_query::{
    collect_pattern_bindings, holds_reference, projected_const_field,
};
use crate::optimize::mod_ref::compute_fn_effects;
use crate::optimize::shared_escape::SharedEscape;
use crate::primitive::PrimitiveType;
use crate::rarity::Rarity;
use crate::tir::GlobalInit;
use crate::token::Span;
use crate::wir_build::packed_array_is_eager;
use crate::wir_optimize::array::{ARRAY_NEW_FIXED_LIMIT, ConstOperand, data_promotion_pays};

/// A hoisting candidate, identified by its owning function. Resolved in an
/// immutable analysis phase, applied in a later mutation phase to avoid
/// `RefCell` borrow conflicts.
struct Candidate {
    func_idx: usize,
    ty: TypeId,
    module_source: ModuleSource,
    kind: CandidateKind,
    /// Initializer cannot become a Wasm constant ([`needs_lazy_guard`]), so
    /// `wir_optimize::const_global` cannot delete the assignment and the
    /// candidate needs the lazy-init guard. An eager-promotable one keeps the
    /// unguarded shape so its promotion is unchanged.
    guarded: bool,
}

enum CandidateKind {
    /// A `let` binding whose value is a closed constant aggregate. Sibling
    /// const bindings the value reads (`sibling_lets`, in source order) are
    /// moved into the hoisted initializer block at mutation time, so the
    /// global's set value stays self-contained (eager-promotable, dedupable)
    /// exactly like the pre-normal-form builder-temp block.
    LetBinding {
        stmt: StmtId,
        local_index: u32,
        sibling_lets: Vec<StmtId>,
    },
    /// A constant aggregate literal referenced via `&` directly at an
    /// expression position (typically a call argument) with no enclosing
    /// `let` — e.g. the synthesized `serde` field key in
    /// `st.field(&"id_str", &self.id_str)`. Hoisted in place: the
    /// `Unary::Ref`'s inner literal is wrapped in a
    /// `{ GlobalVarSet(G, <literal>); GlobalVarGet(G) }` block, so it's
    /// nameable and promotable to an eager Wasm constant just like a hoisted
    /// `let`, without moving it out of its original call site.
    InlineRef {
        /// The `Unary { op: Ref, .. }` node whose inner operand is hoisted.
        ref_expr: ExprId,
        sibling_lets: Vec<StmtId>,
    },
    /// A constant aggregate handed to a call *by value* — `append(name,
    /// b"application/json")`. The value-copy planner leaves such an argument
    /// uncopied because the literal is fresh, so hoisting it is sound only
    /// when the callee cannot write the value it receives; see
    /// [`Gate::callee_param_readonly`]. Hoisted in place like [`Self::InlineRef`],
    /// wrapping the argument itself instead of a `&`'s operand. A constant
    /// written straight into a field takes the same shape; see
    /// [`field_value_candidate`].
    InPlaceValue {
        /// The node whose value is hoisted.
        value_expr: ExprId,
        sibling_lets: Vec<StmtId>,
    },
}

impl CandidateKind {
    /// The `let`s this candidate detaches into its own initializer.
    fn sibling_lets(&self) -> &[StmtId] {
        match self {
            CandidateKind::LetBinding { sibling_lets, .. }
            | CandidateKind::InlineRef { sibling_lets, .. }
            | CandidateKind::InPlaceValue { sibling_lets, .. } => sibling_lets,
        }
    }

    /// What the candidate hoists, for the developer trace.
    fn what(&self) -> String {
        match self {
            CandidateKind::LetBinding { local_index, .. } => format!("local {local_index}"),
            CandidateKind::InlineRef { .. } => "an `&` literal".to_string(),
            CandidateKind::InPlaceValue { .. } => "a value in place".to_string(),
        }
    }

    /// The `let` this candidate replaces, for the kind that has one.
    fn own_stmt(&self) -> Option<StmtId> {
        match self {
            CandidateKind::LetBinding { stmt, .. } => Some(*stmt),
            CandidateKind::InlineRef { .. } | CandidateKind::InPlaceValue { .. } => None,
        }
    }
}

/// `entries` holds the functions the program enters, by store position.
pub fn globalize_const_objects(
    project: &mut NirPackage,
    entries: &IndexSet<usize>,
    exec: &Executor,
) -> bool {
    // A global is built at instantiation by the start function, which wasmtime
    // compiles as one body whose cost grows faster than its length. A cold
    // object is built when its path runs, rarely, so it stays where it is.
    let markers = MarkerBuiltins::of(project);
    let cold_functions = cold_functions_of(project, entries, markers);
    let is_uninitialized = project.intern_intrinsic(Intrinsic::IsUninitialized);

    // Phase 1 — analysis (all immutable borrows).
    let fn_effects = compute_fn_effects(project, exec);
    let hoistable_pure: Vec<bool> = project
        .functions
        .iter()
        .zip(&fn_effects)
        .map(|(f, e)| e.is_pure() && is_ctfe_eligible(&f.borrow()))
        .collect();
    let instruction_leaf: Vec<bool> = project
        .functions
        .iter()
        .map(|f| {
            project
                .builtin_declarations
                .get(&*f.borrow())
                .is_some_and(|declaration| !declaration.stores_unseen())
        })
        .collect();
    // Fixed per function, and asked of every `Call` node on every walk of the
    // fixpoint, so it is classified once here rather than per query.
    let element_access: Vec<Option<(usize, ArrayElementAccess)>> = project
        .functions
        .iter()
        .map(|f| project.builtin_declarations.element_access(&*f.borrow()))
        .collect();
    // Asked of every argument of every call, and fixed per function, so the
    // declaration lookup happens once here rather than per argument.
    let immediate_params: Vec<IndexSet<usize>> = project
        .functions
        .iter()
        .map(|f| project.builtin_declarations.immediate_params(&*f.borrow()))
        .collect();
    let types = project.type_table.borrow();
    let type_table: &TypeTable = &types;
    let shared_escape = SharedEscape::new(project, type_table, exec);
    let funcs = &project.functions;
    let structs = &StructDecls::new(&project.structs);
    let string_inline_max_bytes = project.string_inline_max_bytes;
    // Each visit memoizes its callee verdicts afresh: a memo seeds a cycle with
    // a provisional answer, so one shared across visits would answer by which
    // visit asked first.
    let per_function = exec.map_indices(funcs.len(), |fi| {
        let f = funcs[fi].borrow();
        let mut found = Vec::new();
        let Some(body) = f
            .body
            .as_ref()
            .filter(|_| !skip_function(&f) && !cold_functions[fi])
        else {
            return found;
        };
        let gate = Gate {
            owner: FuncId::new(fi),
            shared_escape: &shared_escape,
            immediate_params: &immediate_params,
            funcs,
            type_table,
            hoistable_pure: &hoistable_pure,
            instruction_leaf: &instruction_leaf,
            declarations: &project.builtin_declarations,
            element_access: &element_access,
            structs,
            param_readonly: RefCell::new(IndexMap::default()),
            param_writes_through: RefCell::new(IndexMap::default()),
            ref_param_leaks: RefCell::new(IndexMap::default()),
            string_inline_max_bytes,
        };
        compiler_trace!("const_object_globalization", "fn {}", f.name);
        collect_candidates(body, &gate, markers, fi, &f.module_source, &mut found);
        found
    });
    drop(shared_escape);
    drop(types);
    // Phase 2 — mutation. Number from the count of pre-existing `$const_obj_*`
    // globals so names stay unique across invocations.
    let mut next = project
        .globals
        .iter()
        .filter(|g| g.name.starts_with(CONST_OBJ_GLOBAL_PREFIX))
        .count();
    let per_function: Vec<Vec<(String, Candidate)>> = per_function
        .into_iter()
        .map(|candidates| {
            candidates
                .into_iter()
                .map(|cand| {
                    let name = format!("{CONST_OBJ_GLOBAL_PREFIX}{next}");
                    next += 1;
                    (name, cand)
                })
                .collect()
        })
        .collect();
    if per_function.iter().all(Vec::is_empty) {
        return false;
    }
    let functions = &project.functions;
    exec.for_each(&per_function, |hoists| {
        let Some((_, first)) = hoists.first() else {
            return;
        };
        let mut func = functions[first.func_idx].borrow_mut();
        let func = &mut *func;
        let body = func.body.as_mut().expect("candidate function has a body");
        for (name, cand) in hoists {
            compiler_trace!(
                "const_object_globalization",
                "  {} hoists {} as {name} (guarded={})",
                func.name,
                cand.kind.what(),
                cand.guarded,
            );
            hoist_candidate(body, name, cand, is_uninitialized);
        }
    });
    let types = project.type_table.borrow();
    for (name, cand) in per_function.into_iter().flatten() {
        let Candidate {
            ty, module_source, ..
        } = cand;
        project.globals.push(NirGlobal {
            name,
            ty,
            // The hoisted value is written by the `GlobalVarSet` this pass
            // emits at the use site, so the storage starts at a placeholder.
            init: GlobalInit::Deferred(ExprBody::wrapping_value(
                null_kind(ty, &types),
                ty,
                Span::new(0, 0, 1, 1),
            )),
            wado_mutable: false,
            visibility: Visibility::Private,
            module_source,
            span: Span::new(0, 0, 1, 1),
            locals: Vec::new(),
            // The hoist leaves the value where the body already read it, so a
            // lazy `array.new_data` global would cost a guard branch on every
            // execution of that place.
            prefer_fixed_string_repr: true,
            // Synthesized storage for a hoisted literal, not a user parameter.
            param_name: None,
        });
    }
    true
}

/// Rewrite `body` so `cand`'s value lives in the global `name`.
fn hoist_candidate(body: &mut Body, name: &str, cand: &Candidate, is_uninitialized: FuncId) {
    let Candidate {
        ty,
        module_source,
        kind,
        guarded,
        ..
    } = cand;
    let (ty, guard) = (*ty, guarded.then_some(is_uninitialized));
    match kind {
        CandidateKind::LetBinding {
            local_index,
            sibling_lets,
            ..
        } => {
            // Rewrite reads first (the let's own value is const and references
            // no local index, so it is untouched), then replace the binding.
            rewrite_reads(body, *local_index, module_source, name, ty);
            assert!(
                replace_let_with_set(body, *local_index, module_source, name, ty, guard),
                "[NIR] const_object_globalization: LetBinding candidate's `let` \
                 (local {local_index}) went missing between collection and mutation"
            );
            inline_sibling_lets(body, sibling_lets, module_source, name);
            debug_assert!(
                !reads_local(body, *local_index),
                "[NIR] const_object_globalization: local {local_index} is still read \
                 after its `let` became a `GlobalVarSet`"
            );
        }
        CandidateKind::InlineRef {
            ref_expr,
            sibling_lets,
        } => {
            hoist_inline_ref(body, *ref_expr, module_source, name, ty, guard);
            substitute_sibling_lets(body, sibling_lets, module_source, name);
        }
        CandidateKind::InPlaceValue {
            value_expr,
            sibling_lets,
        } => {
            hoist_in_place_value(body, *value_expr, module_source, name, ty, guard);
            substitute_sibling_lets(body, sibling_lets, module_source, name);
        }
    }
}

/// Find every hoisting candidate in `body`: a qualifying `let` binding
/// ([`let_stmt_qualifies`]), an unnested `Unary { op: Ref, expr: <closed
/// const aggregate> }` node, or a value in place ([`in_place_value_candidates`]).
/// None is recursed into further.
fn collect_candidates(
    body: &Body,
    gate: &Gate<'_>,
    markers: MarkerBuiltins,
    func_idx: usize,
    module_source: &ModuleSource,
    out: &mut Vec<Candidate>,
) {
    let single_decl_locals = locals_declared_once(body);
    let siblings = sibling_const_locals(body, gate, &single_decl_locals);
    let mut read_locals = IndexSet::default();
    collect_reads(body, &mut read_locals);
    promoted_local_reads(body, &mut read_locals);
    let buried = buried_promoted_reads(body);
    let aliases = Aliases::of(body);
    let leaked_ref_args = ref_args_that_escape(body, &aliases, gate);
    let (immediate_args, immediate_locals) = immediate_operands(body, gate);
    let first = out.len();
    let cold = RareRuns::of(body, markers, Rarity::Cold);
    let mut stack = vec![NodeRef::Block(body.root())];
    while let Some(node) = stack.pop() {
        if let NodeRef::Block(block) = node {
            stack.extend(cold.hot(body, block).iter().map(|&s| NodeRef::Stmt(s)));
            continue;
        }
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let {
                local_index,
                type_id,
                ..
            } = &body.stmts[s].kind
            && single_decl_locals.contains(local_index)
            && !immediate_locals.contains(local_index)
            && let Some(sibling_lets) =
                let_stmt_qualifies(body, s, gate, &aliases, &siblings, &read_locals, &buried)
        {
            // A sibling `let` moves into the initializer at mutation time,
            // so it decides the guard as much as the candidate's own value.
            let kind = CandidateKind::LetBinding {
                stmt: s,
                local_index: *local_index,
                sibling_lets,
            };
            let guarded = std::iter::once(s)
                .chain(kind.sibling_lets().iter().copied())
                .any(|st| stmt_needs_lazy_guard(body, st, gate));
            out.push(Candidate {
                func_idx,
                ty: *type_id,
                module_source: module_source.clone(),
                kind,
                guarded,
            });
            continue;
        }
        if let NodeRef::Expr(id) = node
            && let ExprKind::Unary {
                op: NirUnaryOp::Ref,
                expr: Operand::Expr(inner),
            } = &body.exprs[id].kind
        {
            let inner = *inner;
            let inner_ty = body.exprs[inner].type_id;
            if !leaked_ref_args.contains(&id)
                && !immediate_args.contains(&id)
                && is_closed_const_aggregate(body, inner, gate, &siblings)
                // A reference that survives the call is in `leaked_ref_args`, so
                // what reaches here is read and dropped.
                && worth_hoisting(body, inner, gate, Reach::Transient)
                && let Some(sibling_lets) =
                    substitutable_sibling_lets(body, Operand::Expr(inner), &siblings)
            {
                let kind = CandidateKind::InlineRef {
                    ref_expr: id,
                    sibling_lets,
                };
                let guarded = needs_lazy_guard(body, inner, gate);
                out.push(Candidate {
                    func_idx,
                    ty: inner_ty,
                    module_source: module_source.clone(),
                    kind,
                    guarded,
                });
                continue;
            }
        }
        if let NodeRef::Expr(id) = node {
            let hoisted = in_place_value_candidates(body, id, gate, &siblings);
            if !hoisted.is_empty() {
                for &value_expr in &hoisted {
                    let Some(sibling_lets) =
                        substitutable_sibling_lets(body, Operand::Expr(value_expr), &siblings)
                    else {
                        continue;
                    };
                    let kind = CandidateKind::InPlaceValue {
                        value_expr,
                        sibling_lets,
                    };
                    let guarded = needs_lazy_guard(body, value_expr, gate);
                    out.push(Candidate {
                        func_idx,
                        ty: body.exprs[value_expr].type_id,
                        module_source: module_source.clone(),
                        kind,
                        guarded,
                    });
                }
                // The hoisted values keep their subtrees verbatim inside the
                // global's initializer, so a nested candidate there would nest
                // one global's `GlobalVarSet` inside another's — the shape the
                // `let`/`&` cases avoid by not recursing either.
                body.for_each_child(node, |c| {
                    if !matches!(c, NodeRef::Expr(e) if hoisted.contains(&e)) {
                        stack.push(c);
                    }
                });
                continue;
            }
        }
        body.for_each_child(node, |c| stack.push(c));
    }
    // A `let` listed as some candidate's sibling is detached into that
    // candidate's initializer, so it cannot also be hoisted on its own.
    let claimed: IndexSet<StmtId> = out[first..]
        .iter()
        .flat_map(|c| c.kind.sibling_lets())
        .copied()
        .collect();
    let collected = out.split_off(first);
    out.extend(
        collected
            .into_iter()
            .filter(|c| c.kind.own_stmt().is_none_or(|s| !claimed.contains(&s))),
    );
}

/// Whether the constant bound to `idx` is handed to a callee that delivers its
/// referent's storage back out, or writes through it. [`is_readonly_body`] only
/// sees the caller, where `$b."…build"()` reads.
fn local_leaks_through_call(body: &Body, idx: u32, gate: &Gate<'_>) -> bool {
    reachable_nodes(body).into_iter().any(|node| {
        let NodeRef::Expr(e) = node else {
            return false;
        };
        match &body.exprs[e].kind {
            ExprKind::Call { func_id, args, .. } => args.iter().enumerate().any(|(pos, arg)| {
                match operand_refs_local(body, arg.expr, idx, gate) {
                    // An element read hands back the element and writes
                    // nothing through the spine, exactly as the subscript node
                    // it lowers from did; the element handle's own uses decide.
                    // The spine may be the local itself — a `[…]` literal binds
                    // a raw `Array<T>` (WEP 2026-08-24) — or a field of it.
                    Some(_) if gate.reads_element(*func_id) => false,
                    None => false,
                    Some(_)
                        if gate.instruction_passes_through(
                            *func_id,
                            pos,
                            body.operand_type(arg.expr),
                            body.exprs[e].type_id,
                        ) =>
                    {
                        false
                    }
                    Some(RefShape::Direct) => gate.callee_ref_param_leaks(*func_id, pos),
                    Some(RefShape::Derived) => {
                        gate.callee_ref_param_leaks(*func_id, pos)
                            || gate.callee_param_writes_through(*func_id, pos)
                    }
                }
            }),
            // No callee body to ask, so the reference is assumed to escape.
            ExprKind::IndirectCall { args, .. } => args
                .iter()
                .any(|&a| operand_refs_local(body, a, idx, gate).is_some()),
            ExprKind::CmRawCall { args, .. } => args
                .iter()
                .any(|&a| operand_refs_local(body, a, idx, gate).is_some()),
            _ => false,
        }
    })
}

/// How an argument names local `idx`'s storage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefShape {
    /// The local itself, or an explicit `&` / `&mut` / `*` of it. A write
    /// through one is spelled in the caller, so [`is_readonly_body`] sees it.
    Direct,
    /// A handle reached by projection or accessor. Nothing in the caller marks
    /// it mutable — `&mut xs[i]` reduces to the accessor result — so only the
    /// callee says whether it writes.
    Derived,
}

/// [`refs_local`] over an operand. A promoted argument is still an argument.
fn operand_refs_local(body: &Body, op: Operand, idx: u32, gate: &Gate<'_>) -> Option<RefShape> {
    match op.as_expr() {
        Some(e) => refs_local(body, e, idx, gate),
        // Only the shape that fills the slot whole: a value that merely reads
        // the local (`f(x.len())`) computes from it rather than handing it over.
        None => (bare_promoted_local(body, op) == Some(idx)).then_some(RefShape::Direct),
    }
}

/// Whether `expr` hands over a handle into local `idx`. A step is followed only
/// while the value stays reference-typed: `xs[0]` on a list of structs yields
/// the element's handle, while `xs.len()` computes a scalar and hands over none.
fn refs_local(body: &Body, expr: ExprId, idx: u32, gate: &Gate<'_>) -> Option<RefShape> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => (*index == idx).then_some(RefShape::Direct),
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: inner,
        } => operand_refs_local(body, *inner, idx, gate),
        ExprKind::FieldAccess { expr: base, .. }
        | ExprKind::Index { expr: base, .. }
        | ExprKind::Cast { expr: base, .. } => (gate.is_reference_type(body.exprs[expr].type_id)
            && operand_refs_local(body, *base, idx, gate).is_some())
        .then_some(RefShape::Derived),
        // `xs[i]` reaches this pass as a receiverless `array_get_value(&xs.repr,
        // i)` once `container_sroa` has run, so the receiver is not the only
        // argument that can carry the handle out. Which of them does is the
        // callee's answer: a result is a handle into `idx` only where the
        // parameter holding it delivers its referent's storage back out.
        ExprKind::Call { func_id, args, .. } => (gate.is_reference_type(body.exprs[expr].type_id)
            && args.iter().enumerate().any(|(pos, arg)| {
                operand_refs_local(body, arg.expr, idx, gate).is_some()
                    && gate.callee_ref_param_leaks(*func_id, pos)
            }))
        .then_some(RefShape::Derived),
        _ => None,
    }
}

/// The `&<literal>` nodes whose referent escapes the reference, reached either
/// directly or through a local bound to it (`let r = &LIT; f(r)`).
///
/// A reference only reads while the callee keeps it one: `List::from(elements)`
/// keeps the array as the list's spine, so hoisting the fresh literal it
/// referenced hands every caller the same object to mutate.
fn ref_args_that_escape(body: &Body, aliases: &Aliases, gate: &Gate<'_>) -> IndexSet<ExprId> {
    let mut out: IndexSet<ExprId> = IndexSet::default();
    // The `&` node itself, seen through a cast: `&LIT as &T` hands over the
    // same referent.
    let ref_node = |body: &Body, mut e: ExprId| loop {
        match &body.exprs[e].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Ref,
                ..
            } => return Some(e),
            ExprKind::Cast {
                expr: Operand::Expr(inner),
                ..
            } => e = *inner,
            _ => return None,
        }
    };
    for node in reachable_nodes(body) {
        match node {
            // `let r = &LIT;` — the reference reaches a call through `r`, or `r` is
            // used other than to read: `let mut it = *r` shares the referent.
            NodeRef::Stmt(st) => {
                if let StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } = &body.stmts[st].kind
                    && let Some(e) = value.as_expr().and_then(|v| ref_node(body, v))
                    && (local_leaks_through_call(body, *local_index, gate)
                        || !is_readonly_body(body, aliases, *local_index, gate))
                {
                    out.insert(e);
                }
            }
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Call { func_id, args, .. } => {
                    for (pos, arg) in args.iter().enumerate() {
                        // The `&<literal>` shape is the only candidate, and it
                        // is a node test; ask the callee's escape fixpoint only
                        // for those, or it memoizes a verdict for every
                        // parameter in the program.
                        let Some(arg_expr) = arg.expr.as_expr() else {
                            continue;
                        };
                        if let Some(ref_expr) = ref_node(body, arg_expr)
                            && gate.callee_ref_param_leaks(*func_id, pos)
                            && !gate.instruction_passes_through(
                                *func_id,
                                pos,
                                body.exprs[arg_expr].type_id,
                                body.exprs[e].type_id,
                            )
                        {
                            out.insert(ref_expr);
                        }
                    }
                }
                // An indirect call names no callee, so there is no body to ask
                // and every reference handed over is assumed to escape.
                ExprKind::IndirectCall { args, .. } | ExprKind::CmRawCall { args, .. } => {
                    out.extend(
                        args.iter()
                            .filter_map(|a| a.as_expr().and_then(|a| ref_node(body, a))),
                    );
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// Every operand feeding a parameter the callee lowers to a Wasm immediate:
/// the argument expressions, and the locals a `let` delivers to one.
fn immediate_operands(body: &Body, gate: &Gate<'_>) -> (IndexSet<ExprId>, IndexSet<u32>) {
    let mut exprs: IndexSet<ExprId> = IndexSet::default();
    let mut locals: IndexSet<u32> = IndexSet::default();
    for node in reachable_nodes(body) {
        let NodeRef::Expr(e) = node else {
            continue;
        };
        let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
            continue;
        };
        for (pos, arg) in args.iter().enumerate() {
            if !gate.is_immediate_param(*func_id, pos) {
                continue;
            }
            if let Some(arg_expr) = arg.expr.as_expr() {
                exprs.insert(arg_expr);
                if let ExprKind::Local { index, .. } = &body.exprs[arg_expr].kind {
                    locals.insert(*index);
                }
            }
            if let Some(local) = bare_promoted_local(body, arg.expr) {
                locals.insert(local);
            }
        }
    }
    (exprs, locals)
}

/// The operands of `expr` that hoist where they stand: the arguments of a call,
/// or a value written into a field.
fn in_place_value_candidates(
    body: &Body,
    expr: ExprId,
    gate: &Gate<'_>,
    siblings: &SiblingConsts,
) -> Vec<ExprId> {
    match &body.exprs[expr].kind {
        ExprKind::Call { func_id, args, .. } => {
            call_arg_candidates(body, expr, *func_id, args, gate, siblings)
        }
        ExprKind::StructLiteral {
            struct_type,
            fields,
            ..
        } => fields
            .iter()
            .filter_map(|f| {
                let field = (*struct_type, f.field_index);
                field_value_candidate(body, field, f.value, gate, siblings)
            })
            .collect(),
        ExprKind::Assign { target, value } => match &body.exprs[*target].kind {
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => {
                let field = (body.operand_type(*expr), *field_index);
                field_value_candidate(body, field, *value, gate, siblings)
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `value` if it qualifies as what a field holds: a closed constant aggregate,
/// in a field nothing in the program writes through. That is the check a
/// callee's stashed parameter answers to, and inlining the callee is what
/// leaves the constant here.
///
/// The struct around it may die or scalarize, so unlike a stashed argument a
/// constant pays only if it owns storage.
fn field_value_candidate(
    body: &Body,
    (holder, index): (TypeId, u32),
    value: Operand,
    gate: &Gate<'_>,
    siblings: &SiblingConsts,
) -> Option<ExprId> {
    let value = value.as_expr()?;
    (is_closed_const_aggregate(body, value, gate, siblings)
        && worth_hoisting(body, value, gate, Reach::Transient)
        && gate.shared_escape.field_shareable(holder, index))
    .then_some(value)
}

fn is_closed_const_aggregate(
    body: &Body,
    expr: ExprId,
    gate: &Gate<'_>,
    siblings: &SiblingConsts,
) -> bool {
    gate.is_reference_type(body.exprs[expr].type_id)
        && is_closed_const_over(body, Operand::Expr(expr), gate, &siblings.set)
}

/// The arguments of `call`, a call to `func_id`, that qualify.
///
/// An argument qualifies when it is a closed constant aggregate (the gate the
/// `let` and `&` cases use) *and* the callee's matching parameter is read-only
/// in the callee's own body. That second gate is what makes sharing sound: a
/// fresh literal is handed over uncopied, so a callee that writes its parameter
/// would write the shared global.
fn call_arg_candidates(
    body: &Body,
    call: ExprId,
    func_id: FuncId,
    args: &[ArenaCallArg],
    gate: &Gate<'_>,
    siblings: &SiblingConsts,
) -> Vec<ExprId> {
    args.iter()
        .enumerate()
        .filter(|(_, arg)| !arg.is_mut)
        .filter_map(|(pos, arg)| Some((pos, arg.expr.as_expr()?)))
        .filter(|&(_, arg)| {
            // A `&`-wrapped literal is the `InlineRef` case; leave it there.
            !matches!(
                body.exprs[arg].kind,
                ExprKind::Unary {
                    op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                    ..
                }
            )
        })
        .filter(|&(pos, arg)| {
            if gate.is_immediate_param(func_id, pos)
                || !is_closed_const_aggregate(body, arg, gate, siblings)
            {
                return false;
            }
            // A callee that only reads the argument lets it die with the call.
            // One that stashes it is exactly why the constant would otherwise
            // join the live set once per call, and is `shared_escape`'s case.
            let reach = if gate.callee_param_readonly(func_id, pos) {
                Reach::Transient
            } else if (gate.shared_escape).arg_shareable(body, (gate.owner, call), func_id, pos) {
                Reach::Retained
            } else {
                return false;
            };
            worth_hoisting(body, arg, gate, reach)
        })
        .map(|(_, arg)| arg)
        .collect()
}

/// Rewrite an `InPlaceValue` candidate: the node `E` becomes
/// `{ GlobalVarSet(name, E); GlobalVarGet(name) }`. The original subtree moves
/// into the set, keeping its evaluation position, and its user now reads the
/// named global — which `wir_optimize::const_global` promotes to a Wasm
/// instantiation-time constant when `E` is const-expressible.
fn hoist_in_place_value(
    body: &mut Body,
    value_expr: ExprId,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
    guarded: Option<FuncId>,
) {
    let span = body.exprs[value_expr].span;
    let inner_kind = std::mem::replace(
        &mut body.exprs[value_expr].kind,
        ExprKind::GlobalVarGet {
            module_source: module_source.clone(),
            name: name.to_string(),
        },
    );
    let inner = body.exprs.push(ExprNode {
        kind: inner_kind,
        type_id: ty,
        span,
    });

    let wrap_block = set_then_get_block(body, inner, module_source, name, ty, guarded, span);
    body.exprs[value_expr].kind = ExprKind::plain_block(wrap_block, ty, "globalize");
}

/// `{ GlobalVarSet(name, inner); GlobalVarGet(name) }` — the block that gives
/// `inner` a name without moving where it runs.
fn set_then_get_block(
    body: &mut Body,
    inner: ExprId,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
    guarded: Option<FuncId>,
    span: Span,
) -> BlockId {
    let set_expr = body.exprs.push(ExprNode {
        kind: ExprKind::GlobalVarSet {
            module_source: module_source.clone(),
            name: name.to_string(),
            value: Operand::Expr(inner),
        },
        type_id: TypeTable::UNIT,
        span,
    });
    let set_stmt = match guarded {
        Some(is_uninitialized) => guard_set_on_uninit(
            body,
            set_expr,
            module_source,
            name,
            ty,
            is_uninitialized,
            span,
        ),
        None => body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(set_expr)),
            span,
        }),
    };
    let get_expr = body.exprs.push(ExprNode {
        kind: ExprKind::GlobalVarGet {
            module_source: module_source.clone(),
            name: name.to_string(),
        },
        type_id: ty,
        span,
    });
    let get_stmt = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(Operand::Expr(get_expr)),
        span,
    });
    body.blocks.push(BlockNode {
        stmts: vec![set_stmt, get_stmt],
        span,
    })
}

/// Local indices declared by exactly one `let` statement in `body`.
/// `rewrite_reads`/`replace_let_with_set` operate on a local index across the
/// whole body, so a locally-reused index (e.g. from `labeled_block_fusion`
/// threading one arm into several mutually exclusive branches) must not be
/// hoisted — it would leave some branches reading a global only a different
/// branch ever sets.
fn locals_declared_once(body: &Body) -> IndexSet<u32> {
    let mut seen: IndexSet<u32> = IndexSet::default();
    let mut dupes: IndexSet<u32> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
            && !seen.insert(*local_index)
        {
            dupes.insert(*local_index);
        }
    });
    seen.retain(|idx| !dupes.contains(idx));
    seen
}

/// Rewrite an `InlineRef` candidate in place: `Unary { op: Ref, expr: E }`
/// becomes `Unary { op: Ref, expr: { GlobalVarSet(name, E); GlobalVarGet(name) } }`.
/// `E` itself is untouched (moved, not copied) — it still runs exactly where
/// it always did, but under a name `wir_optimize::const_global` can promote
/// to a Wasm-instantiation-time constant, dropping the runtime assignment
/// entirely when `E` is const-expressible.
fn hoist_inline_ref(
    body: &mut Body,
    ref_expr: ExprId,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
    guarded: Option<FuncId>,
) {
    let ExprKind::Unary {
        expr: Operand::Expr(inner),
        ..
    } = body.exprs[ref_expr].kind
    else {
        unreachable!("InlineRef candidate must still be a Unary{{ op: Ref, .. }} node")
    };
    let span = body.exprs[ref_expr].span;

    let wrap_block = set_then_get_block(body, inner, module_source, name, ty, guarded, span);
    let block_expr = body.exprs.push(ExprNode {
        kind: ExprKind::plain_block(wrap_block, ty, "globalize"),
        type_id: ty,
        span,
    });
    let ExprKind::Unary { expr, .. } = &mut body.exprs[ref_expr].kind else {
        unreachable!("checked above")
    };
    *expr = Operand::Expr(block_expr);
}

/// Skip synthesized init functions and [ABI bridges](NirFunction::is_abi_bridge).
fn skip_function(f: &NirFunction) -> bool {
    f.is_abi_bridge()
        || is_module_init_function(&f.name)
        || f.name == MODULES_INIT_FUNCTION
        || f.value_copy_type().is_some()
        // `wir_build::register_globals` asserts no `NirGlobal` has a WASI
        // `module_source` — a plain helper function can live in a
        // `wasi:*`-namespaced file even though its own CM-binding glue is
        // excluded above, so this still needs its own check.
        || f.module_source.is_binding()
}

// ---------------------------------------------------------------------------
// Phase 1 — candidate collection
// ---------------------------------------------------------------------------

/// True when `stmt` is a `let` binding [`collect_candidates`] hoists whole.
/// Also consulted inline by [`collect_candidates`]'s own walk to decide
/// whether to recurse into that same `let`'s value looking for a nested
/// `&`-literal: the whole binding already subsumes it, and hoisting both
/// would nest one global's `GlobalVarSet` inside another's initializer — a
/// shape nothing downstream (`wir_optimize::const_global`'s
/// single-assignment classifier, in particular) is prepared to see.
fn let_stmt_qualifies(
    body: &Body,
    stmt: StmtId,
    gate: &Gate<'_>,
    aliases: &Aliases,
    siblings: &SiblingConsts,
    read_locals: &IndexSet<u32>,
    buried: &IndexSet<u32>,
) -> Option<Vec<StmtId>> {
    let StmtKind::Let {
        name,
        local_index,
        value: Some(value),
        type_id,
        ..
    } = &body.stmts[stmt].kind
    else {
        return None;
    };
    let (local_index, value, type_id) = (*local_index, *value, *type_id);
    let decline = |why: &str| -> Option<Vec<StmtId>> {
        compiler_trace!(
            "const_object_globalization",
            "  {name}#{local_index} declined: {why}"
        );
        None
    };
    if !gate.is_reference_type(type_id) {
        return decline("not a reference type");
    }
    // Such an initializer names storage that already exists, so its global
    // aliases the candidate holding that storage instead of saving one.
    if references_one_binding(body, value) {
        return decline("initializer only references another binding");
    }
    if !is_closed_const_over(body, value, gate, &siblings.set) {
        return decline("initializer is not a closed constant");
    }
    if let Some(why) = readonly_body_violation(body, aliases, local_index, gate) {
        return decline(why);
    }
    if aliases
        .binding_names(body, local_index)
        .into_iter()
        .any(|name| local_leaks_through_call(body, name, gate))
    {
        return decline("storage leaks through a call");
    }
    if storage_leaves_body(
        body,
        &aliases.delivered_roots(body, local_index, gate),
        gate,
    ) {
        return decline("storage leaves the function");
    }
    // An unread binding is dead code on its way out, not a hoist target:
    // hoisting it manufactures a live global no WIR cleanup deletes.
    if !read_locals.contains(&local_index) {
        return decline("never read");
    }
    if buried.contains(&local_index) {
        return decline("read is buried under a promoted local");
    }
    let Some((used_siblings, lets)) = confined_sibling_lets(body, value, siblings) else {
        return decline("a sibling const is read from outside the initializer");
    };
    // The gates above declined anything a callee keeps and anything the body
    // delivers, so a binding reaching here dies with its body.
    let pays = worth_hoisting_operand(body, value, gate, Reach::Transient)
        || used_siblings.iter().any(|l| {
            siblings
                .defs
                .get(l)
                .is_some_and(|&d| worth_hoisting_operand(body, d, gate, Reach::Transient))
        });
    if !pays {
        return decline("not worth a global");
    }
    Some(lets)
}

/// The sibling-const bindings `value` reads and the `let`s that define them, in
/// source order — `None` when a sibling is read from outside `value` too.
///
/// A sibling's `let` moves into the hoisted initializer, so every read of it
/// has to be confined to `value`: the `GlobalVarSet` still evaluates at the
/// candidate's flow position, and confinement is what rules out another alias
/// mutating the shared object behind the global. One whole-body and one
/// in-`value` tally (not one per sibling) settle it. A `let` already nested
/// inside `value` travels with it, so relisting it would lift it out of its own
/// scope, ahead of the sibling it reads.
fn confined_sibling_lets(
    body: &Body,
    value: Operand,
    siblings: &SiblingConsts,
) -> Option<(IndexSet<u32>, Vec<StmtId>)> {
    let used = seeded_locals_read(body, value, siblings);
    if !used.is_empty() {
        let body_reads = count_reads_of(body, NodeRef::Block(body.root()), &used);
        let value_reads = value
            .as_expr()
            .map(|e| count_reads_of(body, NodeRef::Expr(e), &used))
            .unwrap_or_default();
        for &l in &used {
            if body_reads.get(&l).copied().unwrap_or(0) != value_reads.get(&l).copied().unwrap_or(0)
            {
                return None;
            }
        }
    }
    let mut lets: Vec<StmtId> = used
        .iter()
        .filter_map(|l| siblings.let_stmts.get(l).copied())
        .collect();
    if !lets.is_empty() {
        let nested = stmts_within_operand(body, value);
        lets.retain(|s| !nested.contains(s));
    }
    lets.sort_by_key(|s| s.index());
    Some((used, lets))
}

/// Sibling `let`s a hoisted expression can absorb by substitution: each defines
/// an expression and is read exactly once inside `value`.
///
/// Substitution keeps the initializer one closed expression, which is what
/// `wir_optimize::const_global` promotes to an instantiation-time constant.
/// Wrapping it in a block instead leaves a runtime assignment, so the hoist
/// buys nothing. Two reads name one shared object that duplicating the
/// definition would split in two, so only a single read qualifies.
fn substitutable_sibling_lets(
    body: &Body,
    value: Operand,
    siblings: &SiblingConsts,
) -> Option<Vec<StmtId>> {
    let (used, lets) = confined_sibling_lets(body, value, siblings)?;
    let reads = value
        .as_expr()
        .map(|e| count_reads_of(body, NodeRef::Expr(e), &used))
        .unwrap_or_default();
    for &l in &used {
        if reads.get(&l).copied().unwrap_or(0) != 1
            || !matches!(siblings.defs.get(&l), Some(Operand::Expr(_)))
        {
            return None;
        }
    }
    Some(lets)
}

/// Replace each sibling's single read inside the freshly planted
/// `GlobalVarSet` with the expression it binds, then drop its `let`.
fn substitute_sibling_lets(
    body: &mut Body,
    sibling_lets: &[StmtId],
    module_source: &ModuleSource,
    name: &str,
) {
    if sibling_lets.is_empty() {
        return;
    }
    let mut defs: IndexMap<u32, ExprId> = IndexMap::default();
    for &s in sibling_lets {
        let StmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &body.stmts[s].kind
        else {
            continue;
        };
        let Some(def) = value.as_expr() else { continue };
        defs.insert(*local_index, def);
    }
    body.detach_stmts(sibling_lets);
    let mut stack = vec![NodeRef::Expr(find_global_var_set(
        body,
        module_source,
        name,
    ))];
    while let Some(node) = stack.pop() {
        if let NodeRef::Expr(e) = node
            && let ExprKind::Local { index, .. } = &body.exprs[e].kind
            && let Some(&def) = defs.get(index)
        {
            body.exprs[e].kind = body.exprs[def].kind.clone();
            continue;
        }
        body.for_each_child(node, |c| stack.push(c));
    }
}

/// The `GlobalVarSet` a hoist just planted, which every sibling rewrite folds
/// its moved definitions into.
fn find_global_var_set(body: &Body, module_source: &ModuleSource, name: &str) -> ExprId {
    if let Some(e) = body.find_in_nodes_under(NodeRef::Block(body.root()), |node| {
        if let NodeRef::Expr(e) = node
            && let ExprKind::GlobalVarSet {
                name: n,
                module_source: ms,
                ..
            } = &body.exprs[e].kind
            && n == name
            && ms == module_source
        {
            return Some(e);
        }
        None
    }) {
        return e;
    }
    panic!(
        "[NIR] const_object_globalization: GlobalVarSet for {name} went missing \
         between planting and the sibling rewrite"
    );
}

fn stmts_within_operand(body: &Body, value: Operand) -> IndexSet<StmtId> {
    let mut out = IndexSet::default();
    let Some(e) = value.as_expr() else {
        return out;
    };
    body.for_each_node_under(NodeRef::Expr(e), |node| {
        if let NodeRef::Stmt(s) = node {
            out.insert(s);
        }
    });
    out
}

/// Sibling bindings a candidate initializer may read: declared once, never
/// mutated (assigned, `&mut`-referenced, `mut`-argument, or mutating-method
/// receiver), reference-typed, and bound to a closed constant aggregate.
/// Seeded to a fixpoint so a sibling may itself read an earlier sibling.
#[derive(Default)]
struct SiblingConsts {
    set: IndexSet<u32>,
    defs: IndexMap<u32, Operand>,
    let_stmts: IndexMap<u32, StmtId>,
}

fn sibling_const_locals(
    body: &Body,
    gate: &Gate<'_>,
    declared_once: &IndexSet<u32>,
) -> SiblingConsts {
    let mutated = mutated_locals(body, gate);
    let mut sc = SiblingConsts::default();
    loop {
        let mut changed = false;
        body.for_each_reachable_node(|node| {
            if let NodeRef::Stmt(s) = node
                && let StmtKind::Let {
                    local_index,
                    value: Some(value),
                    type_id,
                    ..
                } = &body.stmts[s].kind
                && declared_once.contains(local_index)
                && !mutated.contains(local_index)
                && !sc.set.contains(local_index)
                && gate.is_reference_type(*type_id)
                && is_closed_const_over(body, *value, gate, &sc.set)
            {
                sc.set.insert(*local_index);
                sc.defs.insert(*local_index, *value);
                sc.let_stmts.insert(*local_index, s);
                changed = true;
            }
        });
        if !changed {
            break;
        }
    }
    sc
}

/// Locals that may be mutated anywhere in `body`: an `Assign` target root, a
/// `&mut` root, a `mut` call argument root, or the receiver root of a
/// method not proven non-mutating. The complement is safe to share behind an
/// immutable global.
fn mutated_locals(body: &Body, gate: &Gate<'_>) -> IndexSet<u32> {
    let root_of = |e: ExprId| -> Option<u32> {
        let mut cur = e;
        loop {
            match &body.exprs[cur].kind {
                ExprKind::Local { index, .. } => return Some(*index),
                ExprKind::FieldAccess { expr: inner, .. }
                | ExprKind::Index { expr: inner, .. }
                | ExprKind::Unary { expr: inner, .. }
                | ExprKind::Cast { expr: inner, .. } => cur = inner.as_expr()?,
                _ => return None,
            }
        }
    };
    let mut out: IndexSet<u32> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(id) = node {
            match &body.exprs[id].kind {
                ExprKind::Assign { target, .. } => {
                    if let Some(r) = root_of(*target) {
                        out.insert(r);
                    }
                }
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: inner,
                } => {
                    if let Some(r) = inner.as_expr().and_then(root_of) {
                        out.insert(r);
                    }
                }
                ExprKind::Call { func_id, args, .. } => {
                    // A receiver is written unless the callee is known not to
                    // mutate `self`; every other arg only by `is_mut`.
                    let receiver_reaches = gate.callee_mutates_self(*func_id) != Some(false);
                    for (a, reaches_storage) in args.with_storage_reach(receiver_reaches) {
                        if reaches_storage && let Some(r) = a.expr.as_expr().and_then(root_of) {
                            out.insert(r);
                        }
                    }
                }
                _ => {}
            }
        }
    });
    out
}

/// The sibling-const locals read anywhere inside `value`, closed over what each
/// of their definitions reads in turn — a hoist that takes `a` has to take the
/// `b` that `a` is built from, or it leaves `b` allocating where it stood and
/// the initializer naming a local out of scope.
fn seeded_locals_read(body: &Body, value: Operand, siblings: &SiblingConsts) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    let mut pending = vec![value];
    while let Some(op) = pending.pop() {
        let Some(e) = op.as_expr() else { continue };
        let mut found = IndexSet::default();
        body.for_each_node_under(NodeRef::Expr(e), |node| {
            if let NodeRef::Expr(id) = node
                && let ExprKind::Local { index, .. } = &body.exprs[id].kind
                && siblings.set.contains(index)
            {
                found.insert(*index);
            }
            promoted_reads_at(body, node, &mut found);
        });
        for idx in found {
            if siblings.set.contains(&idx) && out.insert(idx) {
                pending.extend(siblings.defs.get(&idx).copied());
            }
        }
    }
    out
}

/// Tally reads of each local in `wanted` under `node`, in a single walk.
/// How many times each wanted local is read under `node`, skeleton and value
/// pool alike. The confinement check compares a whole-body count against an
/// in-initializer one, so a read either walk misses would let a sibling escape
/// unseen.
fn count_reads_of(body: &Body, node: NodeRef, wanted: &IndexSet<u32>) -> IndexMap<u32, usize> {
    let mut counts: IndexMap<u32, usize> = IndexMap::default();
    body.for_each_node_under(node, |node| {
        if let NodeRef::Expr(id) = node
            && let ExprKind::Local { index, .. } = &body.exprs[id].kind
            && wanted.contains(index)
        {
            *counts.entry(*index).or_default() += 1;
        }
        body.for_each_operand(node, |op| {
            let Some(v) = op.as_value() else {
                return;
            };
            let mut leaves = IndexSet::default();
            body.values.collect_opaque_locals(v, &mut leaves);
            for idx in leaves.intersection(wanted) {
                *counts.entry(*idx).or_default() += 1;
            }
        });
    });
    counts
}

/// Whether `op` is a closed constant, the locals in `consts` counting as ones.
fn is_closed_const_over(body: &Body, op: Operand, gate: &Gate<'_>, consts: &IndexSet<u32>) -> bool {
    let mut bound = Bound {
        consts,
        bound_here: IndexSet::default(),
    };
    is_globalizable_const_operand(body, op, gate, &mut bound)
}

/// The locals that hold a closed constant: the ones known beforehand, and the
/// ones the walk binds itself, kept apart so a question does not copy the first.
struct Bound<'a> {
    consts: &'a IndexSet<u32>,
    bound_here: IndexSet<u32>,
}

impl Bound<'_> {
    fn contains(&self, local: &u32) -> bool {
        self.bound_here.contains(local) || self.consts.contains(local)
    }
}

fn is_globalizable_const_operand(
    body: &Body,
    op: Operand,
    gate: &Gate<'_>,
    bound: &mut Bound<'_>,
) -> bool {
    match op {
        // A promoted operand is a closed constant only if its value graph node is
        // a constant literal. A freeze can plant a runtime-dependent pure value — e.g. `depth * 2` over a
        // recursion parameter — into an `Operand::Value`; hoisting such a `let`
        // into a shared global would re-initialize it per activation, so an outer
        // recursive frame would observe an inner frame's value. Only a genuine
        // constant is safe.
        Operand::Value(v) => is_const_value(&body.values, v),
        Operand::Expr(e) => is_globalizable_const(body, e, gate, bound),
    }
}

/// Recursively true when `expr` is a closed constant aggregate value.
fn is_globalizable_const(
    body: &Body,
    expr: ExprId,
    gate: &Gate<'_>,
    bound: &mut Bound<'_>,
) -> bool {
    match &body.exprs[expr].kind {
        ExprKind::EnumConstruct { .. } => true,
        // A packed `Array<u8>` (a `String` / `List<u8>` literal's `repr`) is a
        // closed constant with no free locals.
        ExprKind::PackedArray(_) => true,
        ExprKind::Local { index, .. } => bound.contains(index),
        ExprKind::StructLiteral { fields, .. } => {
            // Each field's operand must itself be a closed constant. A promoted
            // `Operand::Value` field must be checked (not skipped): `filter_map`
            // over `as_expr` would silently drop a runtime-dependent promoted
            // field, wrongly classifying the aggregate as const.
            let field_ops: Vec<Operand> = fields.iter().map(|f| f.value).collect();
            field_ops
                .iter()
                .all(|&op| is_globalizable_const_operand(body, op, gate, bound))
        }
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
            let elements = elements.clone();
            elements
                .iter()
                .all(|&e| is_globalizable_const_operand(body, e, gate, bound))
        }
        ExprKind::VariantConstruct { payload, .. } => {
            is_globalizable_const_operand(body, *payload, gate, bound)
        }
        // The global then holds the projected field, not the aggregate it came
        // out of.
        ExprKind::FieldAccess { .. } => projected_const_field(body, expr)
            .is_some_and(|op| is_globalizable_const_operand(body, op, gate, bound)),
        // A pure call on closed constants is itself a closed constant
        // expression: same arguments, same result, and collapsing repeats is
        // unobservable. `FnEffect` (see `mod_ref`) is what establishes that.
        ExprKind::Call { func_id, args, .. } if gate.is_hoistable_pure(*func_id) => {
            let arg_ops: Vec<Operand> = args.iter().map(|a| a.expr).collect();
            arg_ops
                .iter()
                .all(|&op| is_globalizable_const_operand(body, op, gate, bound))
        }
        // Transparent value wrappers.
        ExprKind::Unary {
            op: NirUnaryOp::Deref | NirUnaryOp::Ref | NirUnaryOp::Neg,
            expr: inner,
        }
        | ExprKind::Cast { expr: inner, .. } => {
            is_globalizable_const_operand(body, *inner, gate, bound)
        }
        // The builder-temp block an array / list literal leaves.
        ExprKind::LabeledBlock { block, .. } => block_is_const(body, *block, gate, bound),
        _ => false,
    }
}

fn block_is_const(body: &Body, block: BlockId, gate: &Gate<'_>, bound: &mut Bound<'_>) -> bool {
    let stmts = &body.blocks[block].stmts;
    let Some((last, init)) = stmts.split_last() else {
        return false;
    };
    let (last, init) = (*last, init.to_vec());
    for stmt in init {
        let StmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &body.stmts[stmt].kind
        else {
            return false;
        };
        let (local_index, value) = (*local_index, *value);
        if !is_globalizable_const_operand(body, value, gate, bound) {
            return false;
        }
        bound.bound_here.insert(local_index);
    }
    match &body.stmts[last].kind {
        StmtKind::Expr(e) => e
            .as_expr()
            .is_some_and(|e| is_globalizable_const(body, e, gate, bound)),
        _ => false,
    }
}

/// Whether `value` reduces to one local read, under any number of `&`, `*` and
/// casts, none of which allocate.
fn references_one_binding(body: &Body, value: Operand) -> bool {
    let Some(mut expr) = value.as_expr() else {
        return false;
    };
    loop {
        let inner = match &body.exprs[expr].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Deref | NirUnaryOp::Ref,
                expr: inner,
            }
            | ExprKind::Cast { expr: inner, .. } => *inner,
            ExprKind::Local { .. } => return true,
            _ => return false,
        };
        let Some(inner) = inner.as_expr() else {
            return false;
        };
        expr = inner;
    }
}

fn worth_hoisting_operand(body: &Body, op: Operand, gate: &Gate<'_>, reach: Reach) -> bool {
    op.as_expr()
        .is_some_and(|e| worth_hoisting(body, e, gate, reach))
}

/// Whether hoisting `expr` pays for the global it costs. A [`Reach::Retained`]
/// constant pays whatever its shape, a transient one only if it owns storage.
fn worth_hoisting(body: &Body, expr: ExprId, gate: &Gate<'_>, reach: Reach) -> bool {
    let allocates = || {
        let ty = body.exprs[expr].type_id;
        gate.is_reference_type(ty) && (reach == Reach::Retained || gate.owns_heap_storage(ty))
    };
    match &body.exprs[expr].kind {
        ExprKind::Call { func_id, .. } if gate.is_hoistable_pure(*func_id) => allocates(),
        // A packed `Array<u8>` allocates and fills a GC array exactly as an
        // `ArrayLiteral` does — it is the repr a `String` / `List<u8>` literal
        // leaves behind once its aggregate is scalarized away.
        ExprKind::PackedArray(_)
        | ExprKind::StructLiteral { .. }
        | ExprKind::TupleLiteral { .. }
        | ExprKind::ArrayLiteral { .. }
        | ExprKind::VariantConstruct { .. } => allocates(),
        ExprKind::Unary { expr: inner, .. } | ExprKind::Cast { expr: inner, .. } => {
            worth_hoisting_operand(body, *inner, gate, reach)
        }
        // Answered by the projected field, never by the receiver:
        // `String { .. }.used` is a scalar though the struct owns an array.
        ExprKind::FieldAccess { .. } => projected_const_field(body, expr)
            .is_some_and(|op| worth_hoisting_operand(body, op, gate, reach)),
        ExprKind::LabeledBlock { block, .. } => {
            let stmts = body.blocks[*block].stmts.clone();
            stmts.iter().any(|&s| match &body.stmts[s].kind {
                StmtKind::Let { value, .. } => {
                    value.is_some_and(|value| worth_hoisting_operand(body, value, gate, reach))
                }
                StmtKind::Expr(value) => value
                    .as_expr()
                    .is_some_and(|e| worth_hoisting(body, e, gate, reach)),
                _ => false,
            })
        }
        _ => false,
    }
}

/// What a constant is priced as once the use that names it has run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Dying before the next collection and never costing a trace: nothing
    /// keeps it past the use, or it sits in a field of a struct that may die or
    /// scalarize, so only owning storage makes hoisting pay.
    Transient,
    /// A callee stores it into the heap, so every evaluation adds one more
    /// object to the live set.
    Retained,
}

// ---------------------------------------------------------------------------
// Read-only gate
// ---------------------------------------------------------------------------

struct Gate<'a> {
    /// The function whose body is asked about.
    owner: FuncId,
    /// The program-wide answer to what [`Gate::callee_param_readonly`] refuses:
    /// a parameter the callee stashes away, where nothing ever writes what it
    /// lands in.
    shared_escape: &'a SharedEscape<'a>,
    /// Which positions each function lowers to a Wasm immediate, by
    /// `func_id.index()`. Declared with `#[immediate(p)]`, never inferred.
    immediate_params: &'a [IndexSet<usize>],
    funcs: &'a [FuncRef],
    type_table: &'a TypeTable,
    /// Indexed by `func_id.index()`.
    hoistable_pure: &'a [bool],
    /// Indexed by `func_id.index()`: a builtin whose declaration says where it
    /// stores (`array.get`, `array.copy`, a linear-memory load), as opposed to
    /// one that may store where nothing shows and to a function with no
    /// declaration at all. See [`Gate::instruction_arg_captures`].
    instruction_leaf: &'a [bool],
    declarations: &'a BuiltinDeclarations,
    /// Indexed by `func_id.index()`: the position of the array the callee
    /// reaches an element of and how, or `None` when it is not an accessor.
    element_access: &'a [Option<(usize, ArrayElementAccess)>],
    structs: &'a StructDecls<'a>,
    /// `(callee index, parameter position)` → [`Gate::callee_param_readonly`].
    /// Each verdict costs two walks of the callee body, and one helper taking a
    /// constant is typically called from many sites.
    param_readonly: RefCell<IndexMap<(usize, usize), bool>>,
    /// Memoized [`Self::callee_param_writes_through`], keyed like
    /// `param_readonly`: its by-value arm walks the callee body.
    param_writes_through: RefCell<IndexMap<(usize, usize), bool>>,
    /// Memoized [`Self::callee_ref_param_leaks`], keyed like `param_readonly`:
    /// the walk behind it is a fixpoint over the callee body, and every `&`
    /// argument at every call site in every optimizer iteration asks again.
    ref_param_leaks: RefCell<IndexMap<(usize, usize), bool>>,
    /// The opt-level's `NirPackage::string_inline_max_bytes`, the eager
    /// `array.new_fixed` bound `translate_packed_array` applies to a `let`-shape
    /// global's value.
    string_inline_max_bytes: usize,
}

impl Gate<'_> {
    fn is_reference_type(&self, ty: TypeId) -> bool {
        holds_reference(self.type_table, ty)
    }

    /// The callee `func_id` names. Every per-function table here is collected
    /// from `project.functions`, which is the list a `FuncId` indexes.
    fn func(&self, func_id: FuncId) -> RwLockReadGuard<'_, NirFunction> {
        self.funcs[func_id.index()].borrow()
    }

    /// Whether `func_id` lowers its parameter at `pos` to a Wasm immediate.
    fn is_immediate_param(&self, func_id: FuncId, pos: usize) -> bool {
        self.immediate_params[func_id.index()].contains(&pos)
    }

    /// Whether a value of `ty` owns heap storage worth building only once: it
    /// transitively owns a GC array, as `String` and `List` do. Hoisting costs a
    /// global, a guard branch, and an object live for the whole program. For a
    /// transient aggregate of scalars that buys back a couple of field stores,
    /// and in return position it takes the value from `multi_value_return`.
    fn owns_heap_storage(&self, ty: TypeId) -> bool {
        let mut seen = IndexSet::default();
        self.owns_heap_storage_inner(ty, &mut seen)
    }

    fn owns_heap_storage_inner(&self, ty: TypeId, seen: &mut IndexSet<TypeId>) -> bool {
        if !seen.insert(ty) {
            return false;
        }
        let tt = self.type_table;
        let inner = match tt.get(ty) {
            ResolvedType::BuiltinArray(_) => return true,
            // Nothing to own.
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Function { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => return false,
            // Transparent wrappers.
            ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner)
            | ResolvedType::Newtype {
                base_type: inner, ..
            } => Some(*inner),
            ResolvedType::Variant { def, type_args } => {
                return tt
                    .variant_instance_payloads(*def, type_args)
                    .is_none_or(|payloads| {
                        payloads.into_iter().any(|p| {
                            tt.contains_type_param(p) || self.owns_heap_storage_inner(p, seen)
                        })
                    });
            }
            // Struct / tuple: decided by the fields below. Anything else cannot
            // be walked here, so assume it owns storage.
            _ => None,
        };
        if let Some(inner) = inner {
            return self.owns_heap_storage_inner(inner, seen);
        }
        match aggregate_fields(ty, tt, self.structs) {
            Some((fields, _)) => fields
                .into_iter()
                .any(|f| self.owns_heap_storage_inner(f.type_id, seen)),
            None => true,
        }
    }

    fn is_hoistable_pure(&self, func_id: FuncId) -> bool {
        self.hoistable_pure[func_id.index()]
    }

    /// `Some(true)` when `func`'s `self` parameter is `&mut self`,
    /// `Some(false)` when it is `&self` / by-value. `None` where the callee
    /// declares no parameter at all, which is no receiver to answer about.
    fn callee_mutates_self(&self, func_id: FuncId) -> Option<bool> {
        let f = self.func(func_id);
        Some(f.params.first()?.writes_caller(self.type_table))
    }

    /// Whether the callee takes its receiver by `&self` — the only receiver
    /// convention that neither writes the caller's storage (`&mut self`) nor
    /// takes it over (a by-value `self`).
    fn callee_refs_self(&self, func_id: FuncId) -> bool {
        self.func(func_id)
            .params
            .first()
            .is_some_and(|p0| matches!(self.type_table.get(p0.type_id), ResolvedType::Ref(_)))
    }

    /// The position of the array `func_id` reaches an element of, when it is
    /// one of the array element accessors.
    fn element_accessor(&self, func_id: FuncId) -> Option<usize> {
        self.element_access[func_id.index()].map(|(array, _)| array)
    }

    /// Whether `func_id` reaches an array element without writing through it.
    /// `array_get_ref_mut` is excluded: a mutable element handle is a write.
    fn reads_element(&self, func_id: FuncId) -> bool {
        matches!(
            self.element_access[func_id.index()],
            Some((_, ArrayElementAccess::Read))
        )
    }

    /// Whether a handle handed to `func_id`'s parameter `param_pos` merely
    /// passes through a plain Wasm instruction, which has nowhere to keep it.
    /// One taking the parameter mutably writes the caller's storage itself.
    ///
    /// A builtin is one function whatever types it is called at, so `arg_ty`
    /// and `result_ty`, the types at the call site, name the operand and the
    /// result.
    fn instruction_passes_through(
        &self,
        func_id: FuncId,
        param_pos: usize,
        arg_ty: TypeId,
        result_ty: TypeId,
    ) -> bool {
        let declared_mut = self
            .declarations
            .mut_params(&*self.func(func_id))
            .is_some_and(|params| params.contains(&param_pos));
        !declared_mut && !self.instruction_arg_captures(func_id, arg_ty, result_ty)
    }

    /// Whether the callee may write through parameter `param_pos`. Boxing
    /// erases `&` / `&mut` from the parameter type, so the body — not the
    /// passing mode — is what answers.
    fn callee_param_writes_through(&self, func_id: FuncId, param_pos: usize) -> bool {
        let key = (func_id.index(), param_pos);
        if let Some(&cached) = self.param_writes_through.borrow().get(&key) {
            return cached;
        }
        // A cycle answers the conservative way while the real verdict is in
        // flight, as `callee_ref_param_leaks` does.
        self.param_writes_through.borrow_mut().insert(key, true);
        let verdict = self.compute_param_writes_through(func_id, param_pos);
        self.param_writes_through.borrow_mut().insert(key, verdict);
        verdict
    }

    fn compute_param_writes_through(&self, func_id: FuncId, param_pos: usize) -> bool {
        let f = self.func(func_id);
        let Some(param) = f.params.get(param_pos) else {
            return true;
        };
        if param.writes_caller(self.type_table) {
            return true;
        }
        f.body
            .as_ref()
            .is_none_or(|body| !is_readonly_body(body, &Aliases::of(body), param.local_index, self))
    }

    /// Whether parameter `param_pos` is taken by value and never written or
    /// consumed inside the callee — the precondition for handing it a shared
    /// global instead of a fresh object.
    ///
    /// A bodyless callee answers `false`: nothing here can prove what it does
    /// with the value. A `&` / `&mut` parameter answers `false` too — a
    /// by-value argument never lands there, and `&mut` writes the caller's
    /// storage outright.
    fn callee_param_readonly(&self, func_id: FuncId, param_pos: usize) -> bool {
        let key = (func_id.index(), param_pos);
        if let Some(&cached) = self.param_readonly.borrow().get(&key) {
            return cached;
        }
        // The callee's own read-only walk asks this of the callees it passes
        // the parameter on to, so a cycle answers the conservative way while
        // the verdict is in flight, as `callee_ref_param_leaks` does.
        self.param_readonly.borrow_mut().insert(key, false);
        let verdict = self.compute_param_readonly(func_id, param_pos);
        self.param_readonly.borrow_mut().insert(key, verdict);
        verdict
    }

    /// Whether the callee's parameter at `param_pos` — a reference — delivers its
    /// referent's storage out of the callee. A bodyless one counts as leaking.
    ///
    /// The walk asks the same question of the callees it hands the reference on
    /// to, so a recursive helper re-enters this query for a key already in
    /// flight. Seeding the memo with the leaking verdict cuts the cycle the
    /// conservative way.
    fn callee_ref_param_leaks(&self, func_id: FuncId, param_pos: usize) -> bool {
        let key = (func_id.index(), param_pos);
        if let Some(&cached) = self.ref_param_leaks.borrow().get(&key) {
            return cached;
        }
        self.ref_param_leaks.borrow_mut().insert(key, true);
        let verdict = self.compute_ref_param_leaks(func_id, param_pos);
        self.ref_param_leaks.borrow_mut().insert(key, verdict);
        verdict
    }

    /// Whether handing a reference to `func_id`'s parameter at `pos` keeps it a
    /// read: the callee takes it by shared reference and does not deliver it
    /// anywhere its own caller can reach.
    ///
    /// This is the argument-position dual of [`Self::callee_refs_self`]. A
    /// `&mut` parameter is excluded — the callee may write through it, which
    /// the shared global must never see.
    fn callee_only_refs_arg(&self, func_id: FuncId, pos: usize) -> bool {
        let shared_ref = {
            let f = self.func(func_id);
            let Some(param) = f.params.get(pos) else {
                return false;
            };
            f.body.is_some()
                && !param.writes_caller(self.type_table)
                && matches!(self.type_table.get(param.type_id), ResolvedType::Ref(_))
        };
        shared_ref && !self.callee_ref_param_leaks(func_id, pos)
    }

    /// Whether passing a value of `arg_ty` to a Wasm-instruction callee, whose
    /// result here is a `result_ty`, lets a reference reachable from it survive
    /// the call.
    ///
    /// A plain instruction has no place to put one: the operand stack does not
    /// outlive the call, and every store it can perform travels through a
    /// `&mut` operand, which the caller side excludes. Two channels are left,
    /// and each gets a gate: what it returns must be a primitive, and what it
    /// moves elementwise (`array.copy`) means the argument may only be a
    /// primitive or an array of them.
    fn instruction_arg_captures(&self, func_id: FuncId, arg_ty: TypeId, result_ty: TypeId) -> bool {
        if !self.instruction_leaf[func_id.index()] || self.is_reference_type(result_ty) {
            return true;
        }
        let tt = self.type_table;
        let mut ty = arg_ty;
        loop {
            let resolved = tt.get(ty);
            if let ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) = resolved {
                ty = *inner;
                continue;
            }
            if !holds_reference(tt, ty) {
                return false;
            }
            let ResolvedType::BuiltinArray(elem) = resolved else {
                return true;
            };
            return !matches!(
                tt.get(*elem),
                ResolvedType::Primitive(_) | ResolvedType::Unit
            );
        }
    }

    fn compute_ref_param_leaks(&self, func_id: FuncId, param_pos: usize) -> bool {
        let f = self.func(func_id);
        let Some(param) = f.params.get(param_pos) else {
            return true;
        };
        f.body.as_ref().is_none_or(|body| {
            param_storage_escapes(body, &Aliases::of(body), param.local_index, self)
        })
    }

    fn compute_param_readonly(&self, func_id: FuncId, param_pos: usize) -> bool {
        let f = self.func(func_id);
        // A bodyless declaration keeps no parameters past lowering, so nothing
        // here reads a type. `shared_escape` answers for one, from what it said.
        let Some(param) = f.params.get(param_pos) else {
            return false;
        };
        if self.type_table.is_spelled_reference(param.type_id) {
            return false;
        }
        let Some(body) = f.body.as_ref() else {
            return false;
        };
        let aliases = Aliases::of(body);
        is_readonly_body(body, &aliases, param.local_index, self)
            && !param_storage_escapes(body, &aliases, param.local_index, self)
    }
}

/// True when every use of local `idx` in `body` — and of every local its
/// storage reaches — keeps it immutable.
///
/// A reference-typed projection bound out of the aggregate aliases it: `let s =
/// writer.buf;` hands `writer`'s array handle to `s`, and a write through `s`
/// is a write to `writer` that no use of `writer` shows. [`param_storage_escapes`]
/// follows the same aliases, [`Aliases::projection_roots`], to where they go.
fn is_readonly_body(body: &Body, aliases: &Aliases, idx: u32, gate: &Gate<'_>) -> bool {
    readonly_body_violation(body, aliases, idx, gate).is_none()
}

/// [`is_readonly_body`], naming for the developer trace the check that rejected
/// `idx`.
fn readonly_body_violation(
    body: &Body,
    aliases: &Aliases,
    idx: u32,
    gate: &Gate<'_>,
) -> Option<&'static str> {
    if !aliases
        .binding_names(body, idx)
        .into_iter()
        .all(|name| block_readonly(body, body.root(), name, gate))
    {
        return Some("written after the binding");
    }
    // The aliases answer a narrower question. `block_readonly` also rejects a
    // bare whole-value read, which is a consuming use of the constant but
    // ordinary for a local that merely names part of it.
    let others: Vec<u32> = aliases
        .projection_roots(body, idx, gate)
        .into_iter()
        .filter(|&root| root != idx)
        .collect();
    written_through(body, &others, gate).then_some("an alias of the binding is written")
}

/// Whether a write reaches the storage one of `roots` names: an assignment
/// through it, a `&mut` of it or of one of its projections, or a call that
/// mutates it as a receiver. Filling the local itself only renames it.
fn written_through(body: &Body, roots: &[u32], gate: &Gate<'_>) -> bool {
    if roots.is_empty() {
        return false;
    }
    let rooted = |e: ExprId| projection_root_of(body, e, gate).is_some_and(|r| roots.contains(&r));
    reachable_nodes(body).into_iter().any(|node| {
        let NodeRef::Expr(e) = node else {
            return false;
        };
        match &body.exprs[e].kind {
            ExprKind::Assign { target, .. } => {
                assign_target_local(body, *target).is_none() && rooted(*target)
            }
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } => inner.as_expr().is_some_and(rooted),
            ExprKind::Call { func_id, args, .. } => args.receiver().is_some_and(|recv| {
                recv.expr
                    .as_expr()
                    .is_some_and(|r| rooted(strip_refs(body, r)))
                    && gate.callee_mutates_self(*func_id) != Some(false)
            }),
            _ => false,
        }
    })
}

/// Whether the callee hands the *storage* of by-value parameter `idx` back out,
/// by returning a projection of it, stashing it, or passing it on by value.
/// [`is_readonly_body`] does not cover this: returning a field of the callee's
/// own copy is legitimate and even counts as owned, a premise hoisting
/// invalidates. A reference or a scalar projection is not an escape.
fn param_storage_escapes(body: &Body, aliases: &Aliases, idx: u32, gate: &Gate<'_>) -> bool {
    let roots = aliases.projection_roots(body, idx, gate);
    storage_leaves_body(body, &roots, gate) || storage_passed_on(body, &roots, gate)
}

/// Whether the storage a root names outlives the body's own locals: delivered
/// by a `return`, by the body's tail, by a `break` (whose block's value this
/// walk does not follow further), or stored into a place that is not a root.
/// A binding hoisted into a global hands the global to whoever receives it.
fn storage_leaves_body(body: &Body, roots: &[u32], gate: &Gate<'_>) -> bool {
    let delivers = |op: Operand| delivers_projection_operand(body, op, roots, gate);
    body.block_tail(body.root()).is_some_and(delivers)
        || body
            .find_in_nodes_under(NodeRef::Block(body.root()), |node| {
                let leaves = match node {
                    NodeRef::Stmt(s) => match &body.stmts[s].kind {
                        StmtKind::Return { value } | StmtKind::Break { value, .. } => {
                            value.is_some_and(delivers)
                        }
                        // A binding names storage inside the body, and the
                        // rest deliver nothing but through a node this walk
                        // reaches on its own.
                        StmtKind::Let { .. }
                        | StmtKind::LetDestructure { .. }
                        | StmtKind::Expr(_)
                        | StmtKind::If { .. }
                        | StmtKind::Loop { .. }
                        | StmtKind::LabeledBlock { .. }
                        | StmtKind::Continue => false,
                    },
                    // Assigning into a local is naming, not escaping: that
                    // local is already one of `roots`, so its own uses are
                    // walked too. Any other target is a place that outlives
                    // the reference.
                    NodeRef::Expr(e) => match &body.exprs[e].kind {
                        ExprKind::Assign { target, value } => {
                            delivers(*value)
                                && !assign_target_local(body, *target)
                                    .is_some_and(|l| roots.contains(&l))
                        }
                        _ => false,
                    },
                    NodeRef::Block(_) | NodeRef::Pat(_) => false,
                };
                leaves.then_some(())
            })
            .is_some()
}

/// Whether a call is handed the storage a root names in a way that lets it
/// keep the storage or hand it back.
fn storage_passed_on(body: &Body, roots: &[u32], gate: &Gate<'_>) -> bool {
    let escapes = |op: Operand| delivers_projection_operand(body, op, roots, gate);
    body.find_in_nodes_under(NodeRef::Block(body.root()), |node| {
        if let NodeRef::Expr(e) = node {
            match &body.exprs[e].kind {
                // A by-value `self` receiver hands the storage to the callee,
                // which may return or store it in turn; `&self` only reads it.
                ExprKind::Call { func_id, args, .. } => {
                    let (receiver, _) = args.split();
                    // Handing the storage on as a `&` reference is not an
                    // escape when the callee keeps it one — the same question
                    // this walk answers, asked of the callee. Nor is a handle
                    // the callee takes by value and only reads, as a field
                    // `sroa_param` split out of a `&` arrives. A Wasm
                    // instruction has no way to keep it at all.
                    for (pos, a) in args.rest_positioned() {
                        if !escapes(a.expr) {
                            continue;
                        }
                        let arg_ty = body.operand_type(a.expr);
                        if !a.is_mut
                            && (gate.callee_only_refs_arg(*func_id, pos)
                                || gate.callee_param_readonly(*func_id, pos)
                                || !gate.instruction_arg_captures(
                                    *func_id,
                                    arg_ty,
                                    body.exprs[e].type_id,
                                ))
                        {
                            continue;
                        }
                        return Some(());
                    }
                    if let Some(receiver) = receiver
                        && escapes(receiver.expr)
                        && !gate.callee_refs_self(*func_id)
                    {
                        return Some(());
                    }
                }
                ExprKind::IndirectCall { args, .. } => {
                    if args.iter().any(|&a| escapes(a)) {
                        return Some(());
                    }
                }
                _ => {}
            }
        }
        None
    })
    .is_some()
}

/// One binding site: a source, and the locals it binds or fills.
struct AliasSite {
    value: Operand,
    binds: Vec<u32>,
    /// The locals whose storage evaluating `value` can produce, found the
    /// first time [`Aliases::projection_roots`] asks.
    yields: OnceCell<Vec<u32>>,
}

/// A body's binding sites, gathered once: every local of a body asks which
/// others alias it, and a generated body holds thousands of them.
struct Aliases {
    sites: Vec<AliasSite>,
}

impl Aliases {
    fn of(body: &Body) -> Aliases {
        Aliases {
            sites: alias_sites(body),
        }
    }

    /// `idx` and every local bound from one of these names whole (`licm`
    /// hoists a loop's read into one). A use of any of them is a use of the
    /// binding.
    fn binding_names(&self, body: &Body, idx: u32) -> Vec<u32> {
        alias_closure(idx, &self.sites, |site, names| {
            site.value.as_expr().is_some_and(|e| {
                matches!(body.exprs[e].kind, ExprKind::Local { index, .. } if names.contains(&index))
            })
        })
    }

    /// `idx` plus every local bound from a source that *contains* a
    /// reference-typed projection of one of them. All may name the same
    /// storage, so a write through any is one of `idx`'s. Containment is the
    /// test because nothing says which part flows out: `let r = if c { s.a }
    /// else { s.b };` binds one of two, and `let r = f(s.a);` whatever `f`
    /// hands back.
    fn projection_roots(&self, body: &Body, idx: u32, gate: &Gate<'_>) -> Vec<u32> {
        alias_closure(idx, &self.sites, |site, roots| {
            site.yields
                .get_or_init(|| yielded_roots(body, site.value, gate))
                .iter()
                .any(|y| roots.contains(y))
        })
    }

    /// `idx` plus every local bound from a source that *delivers* the storage
    /// of one of them ([`delivers_projection`]). What a call hands back is not
    /// followed: [`local_leaks_through_call`] refuses a callee that returns
    /// what it was given.
    fn delivered_roots(&self, body: &Body, idx: u32, gate: &Gate<'_>) -> Vec<u32> {
        alias_closure(idx, &self.sites, |site, roots| {
            delivers_projection_operand(body, site.value, roots, gate)
        })
    }
}

/// Every place locals are bound or filled from a source: a `let`, a
/// destructuring `let`, a `match` arm over its scrutinee, or an assignment to
/// the whole local.
fn alias_sites(body: &Body) -> Vec<AliasSite> {
    let mut sites = Vec::new();
    let mut site = |value: Operand, binds: Vec<u32>| {
        if !binds.is_empty() {
            sites.push(AliasSite {
                value,
                binds,
                yields: OnceCell::new(),
            });
        }
    };
    body.for_each_reachable_node(|node| {
        match node {
            NodeRef::Stmt(s) => match &body.stmts[s].kind {
                StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } => site(*value, vec![*local_index]),
                StmtKind::Let { value: None, .. } => {}
                StmtKind::LetDestructure { pattern, value, .. } => {
                    let mut binds = Vec::new();
                    collect_pattern_bindings(body, *pattern, &mut binds);
                    site(*value, binds);
                }
                StmtKind::Expr(_)
                | StmtKind::Return { .. }
                | StmtKind::Break { .. }
                | StmtKind::If { .. }
                | StmtKind::Loop { .. }
                | StmtKind::LabeledBlock { .. }
                | StmtKind::Continue => {}
            },
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Match { expr, arms } => {
                    let mut binds = Vec::new();
                    for arm in arms {
                        collect_pattern_bindings(body, arm.pattern, &mut binds);
                    }
                    site(*expr, binds);
                }
                // A local re-assigned from a projection names the same storage
                // as one bound by `let` — the shape `licm` leaves when it
                // hoists a field read out of a loop and refreshes it after each
                // call that could have changed it.
                ExprKind::Assign { target, value } => {
                    let binds = assign_target_local(body, *target).into_iter().collect();
                    site(*value, binds);
                }
                _ => {}
            },
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
    });
    sites
}

/// `idx` plus every local a site binds once `reaches` says its source can name
/// the storage of one already collected, to a fixpoint.
fn alias_closure(
    idx: u32,
    sites: &[AliasSite],
    mut reaches: impl FnMut(&AliasSite, &[u32]) -> bool,
) -> Vec<u32> {
    let mut roots = vec![idx];
    loop {
        let before = roots.len();
        for s in sites {
            if s.binds.iter().any(|b| !roots.contains(b)) && reaches(s, &roots) {
                for &b in &s.binds {
                    if !roots.contains(&b) {
                        roots.push(b);
                    }
                }
            }
        }
        if roots.len() == before {
            return roots;
        }
    }
}

/// The local an assignment targets whole, or `None` for a projection, an index
/// or a deref — those name storage the local merely points at.
fn assign_target_local(body: &Body, target: ExprId) -> Option<u32> {
    match &body.exprs[target].kind {
        ExprKind::Local { index, .. } => Some(*index),
        _ => None,
    }
}

fn delivers_projection_operand(body: &Body, op: Operand, roots: &[u32], gate: &Gate<'_>) -> bool {
    op.as_expr()
        .is_some_and(|e| delivers_projection(body, e, roots, gate))
}

/// Whether evaluating `expr` yields the storage of a root — directly, or as the
/// value a branch delivers.
///
/// `return if c { s.tag } else { s.inner.blob };` hands out a projection just as
/// plainly as `return s.tag;` does, and `analyze::is_owned_value` treats such a
/// branch result as owned, so the caller keeps no copy of it. A block's value is
/// its tail expression, an `if`'s is the tail of whichever branch runs, and a
/// `match`/`switch`'s is its arm's — the same rule the freshness side follows.
fn delivers_projection(body: &Body, expr: ExprId, roots: &[u32], gate: &Gate<'_>) -> bool {
    if gate.is_reference_type(body.exprs[expr].type_id)
        && projection_root_of(body, expr, gate).is_some_and(|r| roots.contains(&r))
    {
        return true;
    }
    match &body.exprs[expr].kind {
        ExprKind::LabeledBlock { block, .. } => block_tail_delivers(body, *block, roots, gate),
        ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            block_tail_delivers(body, *then_branch, roots, gate)
                || else_branch.is_some_and(|eb| block_tail_delivers(body, eb, roots, gate))
        }
        ExprKind::Match { arms, .. } => arms
            .iter()
            .any(|arm| delivers_projection_operand(body, arm.body, roots, gate)),
        ExprKind::Switch { arms, default, .. } => {
            arms.iter()
                .any(|&a| block_tail_delivers(body, a, roots, gate))
                || block_tail_delivers(body, *default, roots, gate)
        }
        // An aggregate built around the storage hands it out with itself.
        ExprKind::StructLiteral { fields, .. } => fields
            .iter()
            .any(|f| delivers_projection_operand(body, f.value, roots, gate)),
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => elements
            .iter()
            .any(|&e| delivers_projection_operand(body, e, roots, gate)),
        ExprKind::VariantConstruct { payload, .. } => {
            delivers_projection_operand(body, *payload, roots, gate)
        }
        _ => false,
    }
}

/// The value a block falls off its end with. A `break`-delivered value is
/// checked where the `break` is.
fn block_tail_delivers(body: &Body, block: BlockId, roots: &[u32], gate: &Gate<'_>) -> bool {
    body.block_tail(block)
        .is_some_and(|op| delivers_projection_operand(body, op, roots, gate))
}

/// Every local whose storage evaluating `op` can produce: the root of each
/// reference-typed projection in its subtree. A scalar projection (`s.used`)
/// copies its value out and does not count.
fn yielded_roots(body: &Body, op: Operand, gate: &Gate<'_>) -> Vec<u32> {
    let mut out = Vec::new();
    let Some(expr) = op.as_expr() else {
        return out;
    };
    body.for_each_node_under(NodeRef::Expr(expr), |node| {
        if let NodeRef::Expr(e) = node
            && gate.is_reference_type(body.exprs[e].type_id)
            && let Some(root) = projection_root_of(body, e, gate)
            && !out.contains(&root)
        {
            out.push(root);
        }
    });
    out
}

/// The local a projection chain (`x`, `x.f`, `x[i].f`) is rooted at, or `None`
/// when `expr` is not one.
fn projection_root_of(body: &Body, expr: ExprId, gate: &Gate<'_>) -> Option<u32> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::FieldAccess { expr: base, .. }
        | ExprKind::Index { expr: base, .. }
        | ExprKind::Cast { expr: base, .. } => base
            .as_expr()
            .and_then(|e| projection_root_of(body, e, gate)),
        // A reference and a deref both name the referent's storage, not a copy of
        // it: whether the caller keeps a copy is the ownership analysis's call,
        // and for a fresh literal it elides one.
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: base,
        } => base
            .as_expr()
            .and_then(|e| projection_root_of(body, e, gate)),
        // An element accessor names the array's storage as an `Index` node
        // does; it is the same projection, spelled as a call.
        ExprKind::Call { func_id, args, .. } => {
            let array = gate.element_accessor(*func_id)?;
            projection_root_of(body, args[array].expr.as_expr()?, gate)
        }
        _ => None,
    }
}

fn block_readonly(body: &Body, block: BlockId, idx: u32, gate: &Gate<'_>) -> bool {
    body.blocks[block]
        .stmts
        .clone()
        .iter()
        .all(|&s| stmt_readonly(body, s, idx, gate))
}

fn stmt_readonly(body: &Body, stmt: StmtId, idx: u32, gate: &Gate<'_>) -> bool {
    match &body.stmts[stmt].kind {
        // A second name for the binding, not a copy of it: `Aliases::binding_names`
        // judges what is done through it as it judges the binding.
        StmtKind::Let {
            value: Some(value),
            skip_value_copy: true,
            ..
        } if value.as_expr().is_some_and(|e| is_local(body, e, idx)) => true,
        StmtKind::Expr(e) => e
            .as_expr()
            .is_none_or(|e| expr_readonly(body, e, idx, gate)),
        StmtKind::Let { value, .. }
        | StmtKind::Return { value }
        | StmtKind::Break { value, .. } => {
            value.is_none_or(|v| expr_readonly_operand(body, v, idx, gate))
        }
        StmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let (condition, then_block, else_block) = (*condition, *then_block, *else_block);
            expr_readonly_operand(body, condition, idx, gate)
                && block_readonly(body, then_block, idx, gate)
                && else_block.is_none_or(|eb| block_readonly(body, eb, idx, gate))
        }
        StmtKind::Loop { body: b } | StmtKind::LabeledBlock { block: b, .. } => {
            block_readonly(body, *b, idx, gate)
        }
        StmtKind::LetDestructure { value, .. } => expr_readonly_operand(body, *value, idx, gate),
        StmtKind::Continue => true,
    }
}

fn expr_readonly_operand(body: &Body, op: Operand, idx: u32, gate: &Gate<'_>) -> bool {
    op.as_expr()
        .is_none_or(|e| expr_readonly(body, e, idx, gate))
}

fn expr_readonly(body: &Body, expr: ExprId, idx: u32, gate: &Gate<'_>) -> bool {
    match &body.exprs[expr].kind {
        // A bare whole-value read not intercepted by a `&` parent is a
        // consuming use. Reject.
        ExprKind::Local { index, .. } => *index != idx,

        ExprKind::Call { func_id, args, .. } => {
            let callee_id = *func_id;
            let receiver = args.receiver().map(|a| a.expr);
            // Paired with its own `is_mut`, not with a position: an argument
            // promoted to `Operand::Value` carries no `ExprId`, so counting
            // surviving expressions would put every later argument against the
            // wrong parameter.
            let rest: Vec<(Operand, ArgUse)> = args
                .rest_positioned()
                .map(|(pos, a)| {
                    let arg_use = if a.is_mut {
                        ArgUse::WritesThrough
                    } else {
                        ArgUse::Param(callee_id, pos, body.exprs[expr].type_id)
                    };
                    (a.expr, arg_use)
                })
                .collect();
            if let Some(receiver) = receiver {
                let recv = receiver.as_expr().map(|e| strip_refs(body, e));
                if recv.is_some_and(|r| is_local(body, r, idx)) {
                    if gate.callee_mutates_self(callee_id) != Some(false) {
                        return false;
                    }
                } else if receiver
                    .as_expr()
                    .is_some_and(|e| expr_mentions_local(body, e, idx))
                {
                    if gate.callee_mutates_self(callee_id) != Some(false) {
                        return false;
                    }
                    if !expr_readonly_operand(body, receiver, idx, gate) {
                        return false;
                    }
                } else if !expr_readonly_operand(body, receiver, idx, gate) {
                    return false;
                }
            }
            rest.iter()
                .all(|&(arg, arg_use)| call_arg_readonly_operand(body, arg, idx, gate, arg_use))
        }
        ExprKind::IndirectCall { callee, args, .. } => {
            let callee = *callee;
            let args = args.clone();
            expr_readonly_operand(body, callee, idx, gate)
                // An indirect callee's parameters are unknown, so every
                // argument is treated as one that could be written.
                && args.iter().all(|&a| {
                    call_arg_readonly_operand(body, a, idx, gate, ArgUse::WritesThrough)
                })
        }

        // `&mut <…xs…>` — a mutable reference into the binding escapes.
        ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr: inner,
        } => !inner
            .as_expr()
            .is_some_and(|e| expr_mentions_local(body, e, idx)),

        // `&<…xs…>` — a `&` reference reads. What the reference is then bound to
        // is an alias [`is_readonly_body`] follows through
        // [`Aliases::projection_roots`], so a write through it is still caught.
        ExprKind::Unary {
            op: NirUnaryOp::Ref,
            expr: inner,
        } => {
            let inner = *inner;
            inner.as_expr().is_some_and(|e| is_local(body, e, idx))
                || expr_readonly_operand(body, inner, idx, gate)
        }

        // Pure scalar reads.
        ExprKind::Binary { left, right, .. } => {
            let (left, right) = (*left, *right);
            expr_readonly_operand(body, left, idx, gate)
                && expr_readonly_operand(body, right, idx, gate)
        }
        ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary {
            op: NirUnaryOp::Neg | NirUnaryOp::Not | NirUnaryOp::BitNot,
            expr: inner,
        } => expr_readonly_operand(body, *inner, idx, gate),

        // Reads through projections.
        ExprKind::Index { expr: base, index } => {
            let (base, index) = (*base, *index);
            (base.as_expr().is_some_and(|e| is_local(body, e, idx))
                || expr_readonly_operand(body, base, idx, gate))
                && expr_readonly_operand(body, index, idx, gate)
        }
        ExprKind::FieldAccess { expr: base, .. } => {
            let base = *base;
            base.as_expr().is_some_and(|e| is_local(body, e, idx))
                || expr_readonly_operand(body, base, idx, gate)
        }

        // A write whose target touches the binding escapes.
        ExprKind::Assign { target, value } => {
            let (target, value) = (*target, *value);
            !expr_mentions_local(body, target, idx) && expr_readonly_operand(body, value, idx, gate)
        }

        ExprKind::LabeledBlock { block: b, .. } => block_readonly(body, *b, idx, gate),
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            let (condition, then_branch, else_branch) = (*condition, *then_branch, *else_branch);
            expr_readonly_operand(body, condition, idx, gate)
                && block_readonly(body, then_branch, idx, gate)
                && else_branch.is_none_or(|eb| block_readonly(body, eb, idx, gate))
        }
        ExprKind::Match { expr: scrut, arms } => {
            let scrut = *scrut;
            let arms: Vec<(Option<Operand>, Operand)> =
                arms.iter().map(|a| (a.guard, a.body)).collect();
            expr_readonly_operand(body, scrut, idx, gate)
                && arms.iter().all(|(guard, arm_body)| {
                    guard.is_none_or(|g| expr_readonly_operand(body, g, idx, gate))
                        && expr_readonly_operand(body, *arm_body, idx, gate)
                })
        }
        ExprKind::Switch {
            scrutinee,
            arms,
            default,
            ..
        } => {
            let scrutinee = *scrutinee;
            let arms = arms.clone();
            let default = *default;
            expr_readonly_operand(body, scrutinee, idx, gate)
                && arms.iter().all(|&a| block_readonly(body, a, idx, gate))
                && block_readonly(body, default, idx, gate)
        }

        // Building an aggregate reads its elements. One holding the binding's
        // storage aliases it, and [`storage_leaves_body`] and the alias walk
        // answer for where the aggregate goes.
        ExprKind::StructLiteral { fields, .. } => fields
            .iter()
            .all(|f| expr_readonly_operand(body, f.value, idx, gate)),
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => elements
            .iter()
            .all(|&e| expr_readonly_operand(body, e, idx, gate)),
        ExprKind::VariantConstruct { payload, .. } => {
            expr_readonly_operand(body, *payload, idx, gate)
        }

        // Any other expression kind: a non-whitelisted use. Reject if it
        // mentions the binding.
        _ => !expr_mentions_local(body, expr, idx),
    }
}

/// Where an argument lands.
#[derive(Clone, Copy)]
enum ArgUse {
    /// A parameter that writes the caller's storage: the argument's own
    /// `ArenaCallArg::is_mut`, or any argument of a callee nothing is known
    /// about.
    WritesThrough,
    /// The callee's parameter at this position, which answers for itself, in a
    /// call with a result of this type.
    Param(FuncId, usize, TypeId),
}

fn call_arg_readonly_operand(
    body: &Body,
    op: Operand,
    idx: u32,
    gate: &Gate<'_>,
    arg_use: ArgUse,
) -> bool {
    op.as_expr()
        .is_none_or(|e| call_arg_readonly(body, e, idx, gate, arg_use))
}

/// A binding handed to a call as an argument. `&` is a read; `&mut`
/// escapes; passing the binding itself is a read only where the parameter only
/// reads it: by value, through a plain instruction, or, for a binding that is
/// itself a `&`, by a shared reference the callee does not deliver.
fn call_arg_readonly(body: &Body, arg: ExprId, idx: u32, gate: &Gate<'_>, arg_use: ArgUse) -> bool {
    match &body.exprs[arg].kind {
        ExprKind::Local { index, .. } => {
            *index != idx
                || matches!(arg_use, ArgUse::Param(callee, pos, result_ty)
                    if gate.callee_param_readonly(callee, pos)
                        || gate.callee_only_refs_arg(callee, pos)
                        || gate.instruction_passes_through(callee, pos, body.exprs[arg].type_id, result_ty))
        }
        ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr: inner,
        } => !inner
            .as_expr()
            .is_some_and(|e| expr_mentions_local(body, e, idx)),
        ExprKind::Unary {
            op: NirUnaryOp::Ref,
            expr: inner,
        } => {
            let inner = *inner;
            inner.as_expr().is_some_and(|e| is_local(body, e, idx))
                || expr_readonly_operand(body, inner, idx, gate)
        }
        // A *projection* of the binding — `writer.buf` — reads it, which
        // `expr_readonly` rightly allows. Handing that read to a parameter that
        // takes `&mut` is not a read: `sroa_param` rewrites a `&mut S`
        // parameter whose struct has a single field into that field, so the
        // write that used to travel through `&mut S` travels through the
        // projection and lands in the shared global. Any other parameter
        // cannot write it: a callee that writes a by-value parameter is handed
        // its own copy, and one that hands the storage back out is
        // [`local_leaks_through_call`]'s to refuse.
        _ => {
            if matches!(arg_use, ArgUse::WritesThrough) && expr_mentions_local(body, arg, idx) {
                return false;
            }
            expr_readonly(body, arg, idx, gate)
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 2 — mutation
// ---------------------------------------------------------------------------

/// Rewrite every `Local(local_index)` read into a `GlobalVarGet`.
fn rewrite_reads(
    body: &mut Body,
    local_index: u32,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
) {
    let mut targets = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(id) = node
            && matches!(&body.exprs[id].kind, ExprKind::Local { index, .. } if *index == local_index)
        {
            targets.push(id);
        }
    });
    for id in targets {
        body.exprs[id].kind = ExprKind::GlobalVarGet {
            module_source: module_source.clone(),
            name: name.to_string(),
        };
        body.exprs[id].type_id = ty;
    }
    rewrite_promoted_reads(body, local_index, module_source, name, ty);
}

/// Whether any reachable read of `idx` survives, in the skeleton or the value
/// pool. The globalization drops the local's `let`, so one that does would
/// extract a `local.get` of a local nothing defines.
fn reads_local(body: &Body, idx: u32) -> bool {
    let mut reads = IndexSet::default();
    collect_reads(body, &mut reads);
    promoted_local_reads(body, &mut reads);
    reads.contains(&idx)
}

/// How many of `node`'s operand slots hold `value`. Counted before any is
/// replaced: a read minted for a slot that is not there would linger in the
/// append-only arena as an orphan.
fn operand_slots_holding(body: &Body, node: NodeRef, value: ValueId) -> usize {
    let mut slots = 0;
    body.for_each_operand(node, |op| {
        if op.as_value() == Some(value) {
            slots += 1;
        }
    });
    slots
}

/// Rewrite the reads that live in the value pool: an operand that is exactly
/// `Opaque(Local local_index)` becomes a fresh `GlobalVarGet` expression.
/// Candidacy already refused a local buried inside a compound value
/// ([`buried_promoted_reads`]), so these are all of them.
///
/// One expression id per slot: the same node in two operand slots would break
/// the single-parent invariant.
fn rewrite_promoted_reads(
    body: &mut Body,
    local_index: u32,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
) {
    let promoted = bare_promoted_reads(body, local_index);
    if promoted.is_empty() {
        return;
    }
    for node in reachable_nodes(body) {
        for &value in &promoted {
            for _ in 0..operand_slots_holding(body, node, value) {
                let span = body.span_of(node);
                let read = body.exprs.push(ExprNode {
                    kind: ExprKind::GlobalVarGet {
                        module_source: module_source.clone(),
                        name: name.to_string(),
                    },
                    type_id: ty,
                    span,
                });
                body.replace_value_operand_once(node, value, Operand::Expr(read));
            }
        }
    }
}

/// Move a candidate's sibling const `let`s into the hoisted set's value,
/// rebuilding the self-contained initializer block the pre-normal-form shape
/// carried: `G = *$b` (sibling `$b` outside) becomes
/// `G = { let $b = <literal>; *$b }`. Confinement (checked at candidacy)
/// guarantees the moved bindings have no other readers.
fn inline_sibling_lets(
    body: &mut Body,
    sibling_lets: &[StmtId],
    module_source: &ModuleSource,
    name: &str,
) {
    if sibling_lets.is_empty() {
        return;
    }
    body.detach_stmts(sibling_lets);
    let e = find_global_var_set(body, module_source, name);
    let ExprKind::GlobalVarSet { value, .. } = &body.exprs[e].kind else {
        unreachable!("find_global_var_set matched a GlobalVarSet")
    };
    let value = *value;
    let span = body.exprs[e].span;
    let value_ty = match value {
        Operand::Expr(ve) => body.exprs[ve].type_id,
        Operand::Value(_) => TypeTable::UNIT,
    };
    let tail = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(value),
        span,
    });
    let mut stmts: Vec<StmtId> = sibling_lets.to_vec();
    stmts.push(tail);
    let block = body.blocks.push(BlockNode { stmts, span });
    let block_expr = body.exprs.push(ExprNode {
        kind: ExprKind::plain_block(block, value_ty, "sibling_lets"),
        type_id: value_ty,
        span,
    });
    let ExprKind::GlobalVarSet { value, .. } = &mut body.exprs[e].kind else {
        unreachable!("matched above");
    };
    *value = Operand::Expr(block_expr);
}

/// True when `expr` cannot end as a Wasm constant instruction, so
/// `wir_optimize::const_global` cannot delete the assignment and the candidate
/// needs a lazy-init guard. Four shapes qualify: a call, never const-expressible;
/// a `PackedArray` outside the eager `array.new_fixed` bound; an `ArrayLiteral`
/// past `ARRAY_NEW_FIXED_LIMIT`, which becomes a build sequence; and one
/// `promote_constant_arrays_to_data` will rewrite to `array.new_data`.
fn needs_lazy_guard(body: &Body, expr: ExprId, gate: &Gate<'_>) -> bool {
    body.find_in_nodes_under(NodeRef::Expr(expr), |node| {
        let NodeRef::Expr(id) = node else { return None };
        match &body.exprs[id].kind {
            ExprKind::Call { .. } | ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => {
                Some(())
            }
            ExprKind::PackedArray(data) => {
                (!packed_array_is_eager(data, gate.string_inline_max_bytes, true)).then_some(())
            }
            ExprKind::ArrayLiteral { elements } => (elements.len() > ARRAY_NEW_FIXED_LIMIT
                || array_literal_promotes_to_data(body, elements, gate))
            .then_some(()),
            _ => None,
        }
    })
    .is_some()
}

/// Whether `promote_constant_arrays_to_data` will rewrite this literal to
/// `array.new_data` — every element packable, and the packed bytes smaller
/// than the same elements as inline operands. Mirrors the decision the WIR
/// pass makes on the lowered form, through the shared
/// [`crate::wir_optimize::array::data_promotion_pays`].
///
/// A pure scalar element is born as `Operand::Value`, so both its constant and
/// its type are read off the operand; a `Null` is a ref the promotion cannot
/// pack, and a non-constant element leaves the literal on the fixed path.
fn array_literal_promotes_to_data(body: &Body, elements: &[Operand], gate: &Gate<'_>) -> bool {
    let type_table = gate.type_table;
    let mut width = None;
    let mut operand_bytes = 0;
    for element in elements {
        let Operand::Value(v) = element else {
            return false;
        };
        let (elem_width, operand) = match body.values.kind(*v) {
            ValueKind::Bool(b) => (1, ConstOperand::I32(i32::from(*b))),
            ValueKind::Char(c) => (4, ConstOperand::I32(*c as i32)),
            ValueKind::Int(value, ty) => {
                let width = match type_table.get(*ty) {
                    ResolvedType::Primitive(p) => p.data_width(),
                    // An enum or flags case lowers to the `u32` discriminant.
                    ResolvedType::Enum { .. } | ResolvedType::Flags { .. } => Some(4),
                    _ => None,
                };
                let (width, operand) = match width {
                    Some(8) => (8, ConstOperand::I64(*value as i64)),
                    Some(w) => (w, ConstOperand::I32(*value as i32)),
                    None => return false,
                };
                (width, operand)
            }
            ValueKind::Float(_, ty) => match type_table.get(*ty) {
                ResolvedType::Primitive(PrimitiveType::F32) => (4, ConstOperand::F32),
                ResolvedType::Primitive(PrimitiveType::F64) => (8, ConstOperand::F64),
                _ => return false,
            },
            _ => return false,
        };
        if *width.get_or_insert(elem_width) != elem_width {
            return false;
        }
        operand_bytes += operand.encoded_bytes();
    }
    width.is_some_and(|w| data_promotion_pays(elements.len(), w, operand_bytes))
}

fn stmt_needs_lazy_guard(body: &Body, stmt: StmtId, gate: &Gate<'_>) -> bool {
    let StmtKind::Let {
        value: Some(value), ..
    } = &body.stmts[stmt].kind
    else {
        unreachable!(
            "[NIR] const_object_globalization: guard candidates are `let` bindings with a value"
        );
    };
    value
        .as_expr()
        .is_some_and(|e| needs_lazy_guard(body, e, gate))
}

/// Wrap a hoisted `GlobalVarSet` in `if builtin::is_uninitialized(<global>)`.
/// The unguarded form is only correct because `wir_optimize::const_global`
/// promotes a const-expressible initializer into the eager `init` and deletes
/// the assignment; one [`needs_lazy_guard`] calls non-promotable would re-run on
/// every activation. The guard also pins the semantics to the first execution of
/// the expression it replaced, so a trapping callee still traps there.
fn guard_set_on_uninit(
    body: &mut Body,
    set: ExprId,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
    is_uninitialized: FuncId,
    span: Span,
) -> StmtId {
    let global_get = body.exprs.push(ExprNode {
        kind: ExprKind::GlobalVarGet {
            module_source: module_source.clone(),
            name: name.to_string(),
        },
        type_id: ty,
        span,
    });
    let cond = body.exprs.push(ExprNode {
        kind: ExprKind::call(
            is_uninitialized,
            vec![ty],
            CallArgs::free(vec![ArenaCallArg {
                expr: global_get.into(),
                is_mut: false,
            }]),
        ),
        type_id: TypeTable::BOOL,
        span,
    });
    let set_stmt = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(set.into()),
        span,
    });
    let then_block = body.blocks.push(BlockNode {
        stmts: vec![set_stmt],
        span,
    });
    body.stmts.push(StmtNode {
        kind: StmtKind::If {
            condition: cond.into(),
            then_block,
            else_block: None,
        },
        span,
    })
}

/// Replace the `let local_index = value` statement with an inline
/// `GlobalVarSet(name, value)`, searching the whole body exhaustively —
/// matching [`collect_candidates`]'s reach, so this always finds whatever it
/// collected. Returns `false` if not found; the caller asserts on this,
/// since a miss would leave the local's reads pointing at a global that's
/// never set.
fn replace_let_with_set(
    body: &mut Body,
    local_index: u32,
    module_source: &ModuleSource,
    name: &str,
    ty: TypeId,
    guarded: Option<FuncId>,
) -> bool {
    let mut stack = vec![NodeRef::Block(body.root())];
    while let Some(node) = stack.pop() {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let {
                local_index: li,
                value: Some(value),
                ..
            } = &body.stmts[s].kind
            && *li == local_index
        {
            let value = *value;
            let span = body.stmts[s].span;
            let set = body.exprs.push(ExprNode {
                kind: ExprKind::GlobalVarSet {
                    module_source: module_source.clone(),
                    name: name.to_string(),
                    value,
                },
                type_id: TypeTable::UNIT,
                span,
            });
            if let Some(is_uninitialized) = guarded {
                let guard =
                    guard_set_on_uninit(body, set, module_source, name, ty, is_uninitialized, span);
                body.stmts[s].kind = body.stmts[guard].kind.clone();
            } else {
                body.stmts[s].kind = StmtKind::Expr(set.into());
            }
            return true;
        }
        body.for_each_child(node, |c| stack.push(c));
    }
    false
}
