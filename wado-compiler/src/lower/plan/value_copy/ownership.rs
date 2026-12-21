//! Return-convention (ownership) analysis over monomorphized TIR (WEP
//! 2026-05-21). A function *returns owned* when every value it can return is
//! freshly materialized rather than a shared projection of a `&`/global
//! parameter, so the value-copy fold can consume its result as a move.
//!
//! Runs caller-side at insertion time, so copies are placed precisely instead
//! of copying every call result and recovering it later. That is deliberate: the
//! fold materializes only at owner-entry sites, leaving a mutable-place accessor
//! like `arr[i].field.push(x)` aliased, which copy-on-extract cannot do.

use super::callgraph::CallGraph;
use super::confine::ConfinedParams;
use super::funcset::{FuncKeyMap, FuncKeySet};
use super::needs_value_copy;
use super::place::{arg_at, carries_storage, param_position, place_root, unwrap_ref};
use super::retention::CallRetention;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::lower::plan::value_copy::analyze::{is_owned_value, returned_value};
use crate::lower::plan::value_copy::place::ReturnPaths;
use crate::lower::plan::value_copy::{analyze, hands_out_payload};
use crate::parallel::Executor;
use crate::tir::{
    BuiltinDeclarations, CallArg, FunctionKind, FunctionRef, LetStorage, TirExpr, TirExprKind,
    TirFunction, TirParam, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

/// Oracle the freshness checker consults for a call's return convention.
pub struct OwnedCalls<'a> {
    returns_owned: &'a FuncKeySet,
    returns_projection: &'a FuncKeyMap<Vec<usize>>,
    builtins: &'a BuiltinDeclarations,
    retention: &'a CallRetention,
    indirect_owned_returns: Option<&'a IndexSet<TypeId>>,
}

impl<'a> OwnedCalls<'a> {
    pub fn new(
        returns_owned: &'a FuncKeySet,
        returns_projection: &'a FuncKeyMap<Vec<usize>>,
        builtins: &'a BuiltinDeclarations,
        retention: &'a CallRetention,
    ) -> Self {
        Self {
            returns_owned,
            returns_projection,
            builtins,
            retention,
            indirect_owned_returns: None,
        }
    }

    /// Attach the indirect-call verdict (see [`compute_indirect_owned_returns`]).
    /// Left off during the return-convention fixpoint, whose own result it is
    /// derived from; the fold attaches it.
    pub fn with_indirect(mut self, indirect_owned_returns: &'a IndexSet<TypeId>) -> Self {
        self.indirect_owned_returns = Some(indirect_owned_returns);
        self
    }

    /// Whether an indirect call yielding `return_type` is owned. Every callable
    /// value is a closure functor by this point, so the question is whether
    /// every closure `$call` of that return type returns owned.
    pub fn indirect_is_owned(&self, return_type: TypeId) -> bool {
        self.indirect_owned_returns
            .is_some_and(|set| set.contains(&return_type))
    }

    /// Whether a call to `func` yields an owned (fresh) value. A body-less
    /// declaration answers from its `#[storage]`: one whose result is not
    /// part of its arguments is fresh. A body function is owned iff the
    /// fixpoint proved it so, and a callee nothing describes defaults to
    /// shared.
    pub fn is_owned(&self, func: &FunctionRef) -> bool {
        if self.builtins.declares(func) {
            return self.builtins.part_of_params(func).is_none();
        }
        self.returns_owned.contains(&func.module_source, &func.name)
    }

    /// The parameters `func` returns a projection of, by position, so a call to
    /// it is fresh exactly when *those* arguments are. A body function answers
    /// from the fixpoint; a body-less declaration from `part_of_args`, which
    /// says the result is a component of its arguments — and a component of a
    /// place nothing else reaches is one nothing else reaches.
    pub fn projected_params(&self, func: &FunctionRef) -> Option<&'a [usize]> {
        if self.builtins.declares(func) {
            return self.builtins.part_of_params(func);
        }
        self.returns_projection
            .get(&func.module_source, &func.name)
            .map(Vec::as_slice)
    }

    /// The arguments a call to `func` hands back a projection of, as
    /// [`Self::projected_params`] names them.
    pub fn projected_args<'e>(
        &self,
        func: &'e FunctionRef,
        args: &'e [CallArg],
    ) -> Option<impl Iterator<Item = &'e TirExpr>> {
        let params = self.projected_params(func)?;
        Some(params.iter().map(move |&p| arg_at(func, args, p)))
    }

    /// [`Self::projected_args`], each `&` of a call result the callee keeps
    /// nowhere replaced by that result: storage nothing else reaches, so what
    /// the callee projects back is as fresh as the result
    /// (`f().into_iter()`, whose `into_iter(&self)` returns `*self`). A
    /// referenced place, or a reference the callee keeps, stays reachable after
    /// the call.
    pub fn handed_back<'e>(
        &self,
        func: &'e FunctionRef,
        args: &'e [CallArg],
    ) -> Option<impl Iterator<Item = &'e TirExpr>> {
        let params = self.projected_params(func)?;
        let retained = self.retention.of_call(func, args.len(), false);
        Some(params.iter().map(move |&p| {
            let arg = arg_at(func, args, p);
            let inner = unwrap_ref(arg);
            if matches!(inner.kind, TirExprKind::Call { .. })
                && !retained.keeps(u32::try_from(p).unwrap())
            {
                inner
            } else {
                arg
            }
        }))
    }
}

/// Per-function return conventions the fold consults: `returns_owned` (every
/// returned value is freshly materialized) and `returns_projection` (the
/// parameters the returned values that are not owned project, so the call is
/// fresh exactly when those arguments are).
pub struct ReturnConventions {
    pub returns_owned: FuncKeySet,
    pub returns_projection: FuncKeyMap<Vec<usize>>,
}

/// Functions whose every value-return either aliases the receiver / first
/// parameter (a *shared* projection, through `array_get_value` and nested
/// accessor calls) or is owned, and at least one aliases it. An owned result is
/// storage no one else reaches, so what the result may share is the receiver's
/// alone. Because it admits shared projections it must NOT feed the move /
/// owned decision; the read-only-share analysis and pattern lowering consume it.
pub fn compute_receiver_alias(
    project: &FlatPackage,
    bindings: &Bindings<'_>,
    call_graph: &CallGraph,
    return_paths: &ReturnPaths,
    type_table: &TypeTable,
    builtins: &BuiltinDeclarations,
    oracle: &OwnedCalls,
    confined: &ConfinedParams,
) -> FuncKeySet {
    let mut set = FuncKeySet::default();
    // A body's fresh locals do not depend on `set`: one revisited until its
    // cycle settles computes them once.
    let mut fresh_of: IndexMap<u32, IndexSet<u32>> = IndexMap::default();
    call_graph.solve(project, |id| {
        let func = project.functions[id as usize].borrow();
        if set.contains(&func.module_source, &func.name) {
            return false;
        }
        // Nothing to alias means no conflicts to track.
        if func.params.is_empty() || !carries_storage(func.return_type, type_table) {
            return false;
        }
        let Some(body) = &func.body else { return false };
        let fresh = fresh_of.entry(id).or_insert_with(|| {
            compute_fresh_locals(
                bindings.of(id),
                &confined.shared_locals(&func),
                oracle,
                type_table,
            )
        });
        let mut returns = ReceiverReturns {
            set: &set,
            builtins,
            type_table,
            oracle,
            fresh,
            hands_out_payload: hands_out_payload(&func, return_paths),
            every_alias_or_owned: true,
            saw_alias: false,
        };
        returns.visit_block(body);
        if returns.saw_alias && returns.every_alias_or_owned {
            set.insert(func.module_source.clone(), func.name.clone());
            true
        } else {
            false
        }
    });
    set
}

/// Classifies a body's returns for [`compute_receiver_alias`].
struct ReceiverReturns<'a> {
    set: &'a FuncKeySet,
    builtins: &'a BuiltinDeclarations,
    type_table: &'a TypeTable,
    oracle: &'a OwnedCalls<'a>,
    fresh: &'a IndexSet<u32>,
    hands_out_payload: bool,
    every_alias_or_owned: bool,
    saw_alias: bool,
}

impl TirRefVisitor for ReceiverReturns<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Return { value: Some(v) } = &stmt.kind {
            let v = returned_value(v, self.hands_out_payload, self.type_table);
            if is_receiver_projection(v, 0, self.set, self.builtins) {
                self.saw_alias = true;
            } else if !is_owned_value(v, self.fresh, self.oracle, self.type_table) {
                self.every_alias_or_owned = false;
            }
        }
        self.walk_stmt(stmt);
    }

    /// A closure's `return`s deliver its own result, not this function's.
    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr_in_frame(expr);
    }
}

/// Whether `expr` aliases the storage of parameter `param`: a projection chain,
/// a member read of one, or a call to a receiver-aliasing callee whose
/// receiver / first argument is one.
///
/// A deref may peel only the parameter's own reference, the rule
/// [`is_projection_of_param`] follows. Deeper in the chain it reads a reference
/// *stored in* that storage and lands on that reference's referent, a
/// different place.
/// Answering the wrong place is not the safe side. `last_use::source_path`
/// makes a binding a share candidate gated on the place this names, so a place
/// nothing writes reads as no conflict and the copy is dropped.
fn is_receiver_projection(
    expr: &TirExpr,
    param: u32,
    set: &FuncKeySet,
    builtins: &BuiltinDeclarations,
) -> bool {
    let recurse = |inner| is_receiver_projection(inner, param, set, builtins);
    match &expr.kind {
        TirExprKind::Local { index, .. } => *index == param,
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: inner,
        } => matches!(inner.kind, TirExprKind::Local { index, .. } if index == param),
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: inner,
        }
        | TirExprKind::FieldAccess { expr: inner, .. }
        | TirExprKind::VariantPayload { expr: inner, .. }
        | TirExprKind::Convert { expr: inner, .. }
        | TirExprKind::Reinterpret { expr: inner }
        | TirExprKind::Index { expr: inner, .. } => recurse(inner),
        // A builtin hands out a parameter its result is part of, which need
        // not be the first: `struct_field_get(v, i)` reads `v`. It aliases
        // `param` only when every one it may hand out does.
        TirExprKind::Call { func, args, .. } if builtins.declares(&**func) => builtins
            .part_of_params(&**func)
            .is_some_and(|params| params.iter().all(|&p| recurse(arg_at(func, args, p)))),
        TirExprKind::Call { func, args, .. } if set.contains(&func.module_source, &func.name) => {
            recurse(arg_at(func, args, 0))
        }
        _ => false,
    }
}

/// The two return conventions, component by component. Seeds the callees that
/// have no body to settle — a value-copy helper clones, and a declaration's
/// `#[storage]` says whether its result is owned — then settles each strongly connected component of the
/// call graph with its callees already decided: a body function is owned when
/// every value it returns is owned, and projects parameters `P` when every
/// value it returns that is not owned is a projection of some of `P`.
/// A parameter its callers pass uncopied (`confined`) is not owned.
///
/// Inside a component `owned` is assumed and then disproved, not built up: a
/// cycle whose members return each other's result has no base to build from,
/// and the returns that avoid the cycle are what decide it either way.
pub fn compute_return_conventions(
    project: &FlatPackage,
    bindings: &Bindings<'_>,
    call_graph: &CallGraph,
    return_paths: &ReturnPaths,
    builtins: &BuiltinDeclarations,
    retention: &CallRetention,
    confined: &ConfinedParams,
) -> ReturnConventions {
    let type_table = project.type_table.borrow();

    let mut owned = FuncKeySet::default();
    for func in &project.functions {
        let func = func.borrow();
        let is_helper = matches!(func.kind, FunctionKind::ValueCopy { .. });
        if is_helper || (func.body.is_none() && builtins.returns_owned(&*func)) {
            owned.insert(func.module_source.clone(), func.name.clone());
        }
    }
    let mut projection = FuncKeyMap::default();

    for component in call_graph.sccs() {
        settle_component(
            &component,
            project,
            bindings,
            call_graph,
            return_paths,
            &type_table,
            builtins,
            retention,
            confined,
            &mut owned,
            &mut projection,
        );
    }

    ReturnConventions {
        returns_owned: owned,
        returns_projection: projection,
    }
}

/// Settle one component: assume every member holds both conventions, then drop
/// the ones a walk of their returns refutes, re-checking each member that calls
/// a dropped one. Every callee outside the component is already decided, so a
/// member's verdict only ever moves down and the loop terminates.
fn settle_component(
    component: &[u32],
    project: &FlatPackage,
    bindings: &Bindings<'_>,
    call_graph: &CallGraph,
    return_paths: &ReturnPaths,
    type_table: &TypeTable,
    builtins: &BuiltinDeclarations,
    retention: &CallRetention,
    confined: &ConfinedParams,
    owned: &mut FuncKeySet,
    projection: &mut FuncKeyMap<Vec<usize>>,
) {
    let members: Vec<u32> = component
        .iter()
        .copied()
        .filter(|&id| project.functions[id as usize].borrow().body.is_some())
        .collect();
    if members.is_empty() {
        return;
    }
    let in_component: IndexSet<u32> = members.iter().copied().collect();
    // Only `owned` is assumed. It is the stronger verdict, so a cycle resolves
    // as optimistically through it, and the parameters a member projects have
    // no value to assume — the first walk of each is what proposes them.
    for &id in &members {
        let func = project.functions[id as usize].borrow();
        owned.insert(func.module_source.clone(), func.name.clone());
    }

    let mut queue: std::collections::VecDeque<u32> = members.iter().copied().collect();
    let mut queued: IndexSet<u32> = in_component.clone();
    while let Some(id) = queue.pop_front() {
        queued.swap_remove(&id);
        let func = project.functions[id as usize].borrow();
        let held_owned = owned.contains(&func.module_source, &func.name);
        let held_projection = projection.get(&func.module_source, &func.name).cloned();
        if !held_owned && held_projection.is_none() {
            continue;
        }
        let (ret_owned, ret_projection) = {
            let oracle = OwnedCalls::new(owned, projection, builtins, retention);
            let hands_out_payload = hands_out_payload(&func, return_paths);
            function_return_convention(
                &func,
                bindings.of(id),
                &confined.shared_locals(&func),
                &oracle,
                type_table,
                hands_out_payload,
            )
        };
        let mut dropped = false;
        if held_owned && !ret_owned {
            owned.remove(&func.module_source, &func.name);
            dropped = true;
        }
        // A walk that names other parameters than the ones held refutes both,
        // the same as naming none: the verdict is which arguments to test.
        match (held_projection, ret_projection) {
            (Some(held), found) if found.as_ref() != Some(&held) => {
                projection.remove(&func.module_source, &func.name);
                owned.remove(&func.module_source, &func.name);
                dropped = true;
            }
            (None, Some(found)) => {
                projection.insert(func.module_source.clone(), func.name.clone(), found);
            }
            (Some(_), _) | (None, None) => {}
        }
        if !dropped {
            continue;
        }
        for &caller in call_graph.callers_of(id) {
            if in_component.contains(&caller) && queued.insert(caller) {
                queue.push_back(caller);
            }
        }
    }
}

/// Return types for which *every* possible indirect-call target returns owned.
/// `lower::plan::closure` turns every callable value into a functor whose
/// `$call` is an ordinary function, so those are the complete target set, and
/// an indirect call reaches only targets of its own return type. Derived from
/// `returns_owned` after that fixpoint settles, never feeding back into it.
pub fn compute_indirect_owned_returns(
    project: &FlatPackage,
    returns_owned: &FuncKeySet,
) -> IndexSet<TypeId> {
    let mut owned_returns: IndexSet<TypeId> = IndexSet::default();
    let mut shared_returns: IndexSet<TypeId> = IndexSet::default();
    for func in &project.functions {
        let func = func.borrow();
        if !func.is_closure_call() {
            continue;
        }
        if returns_owned.contains(&func.module_source, &func.name) {
            owned_returns.insert(func.return_type);
        } else {
            shared_returns.insert(func.return_type);
        }
    }
    owned_returns.retain(|ty| !shared_returns.contains(ty));
    owned_returns
}

/// Whether every returned value is owned, and which parameters the ones that
/// are not project (`return *self`, `return builtin::hole_get(t, i)`, the
/// payload `unwrap` binds out of `self`). Judged against the callee convention
/// `oracle` and the fresh-local set (Let bindings and match-arm bindings that
/// destructure an owned source). `shared` are the by-value parameters the
/// callers pass uncopied.
fn function_return_convention(
    func: &TirFunction,
    bindings: &BindingCollector<'_>,
    shared: &IndexSet<u32>,
    oracle: &OwnedCalls,
    type_table: &TypeTable,
    hands_out_payload: bool,
) -> (bool, Option<Vec<usize>>) {
    let body = func.body.as_ref().expect("members have bodies");
    let fresh = compute_fresh_locals(bindings, shared, oracle, type_table);
    let mut walker = ReturnWalker {
        projector: Projector {
            bindings,
            fresh: &fresh,
            oracle,
            type_table,
        },
        hands_out_payload,
        all_owned: true,
        projected: Some(IndexSet::default()),
    };
    walker.visit_block(body);
    let projected = walker.projected.filter(|ps| !ps.is_empty()).map(|ps| {
        let mut ps: Vec<usize> = ps.into_iter().collect();
        ps.sort_unstable();
        ps
    });
    (walker.all_owned, projected)
}

/// Walk every `return value` and classify its operand: owned, or a projection of
/// parameters (`return *self`). Only `return` delivers a function's
/// result — Wado value-returning functions always use an explicit `return`. A
/// `break value` is internal to a loop or a labeled-block expression (e.g. the
/// `break: $b` inside a `[1,2,3]` sequence literal that is itself the payload of
/// a returned `Ok(...)`), so its freshness is judged by `is_owned_value` on the
/// enclosing return expression, not here — checking it against the
/// function-level fresh set would spuriously poison the return.
struct ReturnWalker<'a> {
    projector: Projector<'a>,
    hands_out_payload: bool,
    all_owned: bool,
    /// The parameters the not-owned returns project, or `None` once one of
    /// them projects none.
    projected: Option<IndexSet<usize>>,
}

impl TirRefVisitor for ReturnWalker<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Return { value: Some(v) } = &stmt.kind {
            let p = &self.projector;
            let v = returned_value(v, self.hands_out_payload, p.type_table);
            if !is_owned_value(v, p.fresh, p.oracle, p.type_table) {
                self.all_owned = false;
                let found = p
                    .projected(v, &mut IndexSet::default())
                    .filter(|ps| !ps.is_empty());
                self.projected = match (self.projected.take(), found) {
                    (Some(mut held), Some(found)) => {
                        held.extend(found);
                        Some(held)
                    }
                    _ => None,
                };
            }
        }
        self.walk_stmt(stmt);
    }

    /// A closure's `return`s deliver its own result, not this function's.
    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr_in_frame(expr);
    }
}

/// Which parameters a value is a projection of, so it is fresh exactly when
/// those arguments are.
struct Projector<'a> {
    bindings: &'a BindingCollector<'a>,
    fresh: &'a IndexSet<u32>,
    oracle: &'a OwnedCalls<'a>,
    type_table: &'a TypeTable,
}

impl Projector<'_> {
    /// The parameters `expr` projects, by position: a field / index / payload /
    /// cast chain rooted at one, a binding of such a chain, a call handing
    /// such a chain back, or a match whose arms yield one. An owned value
    /// projects none. `None` is a value that names storage other than a
    /// parameter's. `visiting` holds the bindings being resolved, which a
    /// cycle through them adds nothing to.
    ///
    /// Only the parameter's own reference may be peeled (`*self`): a deref
    /// deeper in the chain reads a reference *stored in* that storage, and its
    /// referent is somebody else's — a template shape holds each hole as a `&V`
    /// field, so `*v.h0` leaves `v` entirely however fresh `v` is.
    fn projected(&self, expr: &TirExpr, visiting: &mut IndexSet<u32>) -> Option<IndexSet<usize>> {
        if is_owned_value(expr, self.fresh, self.oracle, self.type_table) {
            return Some(IndexSet::default());
        }
        let param = |index: u32| {
            param_position(self.bindings.params, index).map(|p| std::iter::once(p).collect())
        };
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                if let Some(p) = param(*index) {
                    return Some(p);
                }
                if !visiting.insert(*index) {
                    return Some(IndexSet::default());
                }
                let sources = self.bindings.sources_of(*index);
                let projected = if sources.is_empty() {
                    None
                } else {
                    self.union(sources, visiting)
                };
                visiting.swap_remove(index);
                projected
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => match inner.kind {
                TirExprKind::Local { index, .. } => param(index),
                _ => None,
            },
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Index { expr: inner, .. } => self.projected(inner, visiting),
            TirExprKind::Call { func, args, .. } => {
                let handed_back = self.oracle.projected_args(func, args)?.collect();
                self.union(handed_back, visiting)
            }
            TirExprKind::Match { arms, .. } => self.union(
                arms.iter()
                    .filter(|arm| !self.type_table.is_never(arm.body.type_id))
                    .map(|arm| &arm.body)
                    .collect(),
                visiting,
            ),
            _ => None,
        }
    }

    fn union(&self, exprs: Vec<&TirExpr>, visiting: &mut IndexSet<u32>) -> Option<IndexSet<usize>> {
        let mut all = IndexSet::default();
        for e in exprs {
            all.extend(self.projected(e, visiting)?);
        }
        Some(all)
    }
}

/// Fresh (owned-rooted) locals: a `let` bound to an owned value or binding
/// storage of its own, or a match-arm binding that destructures an owned
/// scrutinee. Optimistic least fixpoint — every bound local starts owned and is
/// dropped once a source proves shared (a source may reference another local
/// whose ownership is still shrinking).
fn compute_fresh_locals(
    collector: &BindingCollector<'_>,
    shared: &IndexSet<u32>,
    oracle: &OwnedCalls,
    type_table: &TypeTable,
) -> IndexSet<u32> {
    let mut fresh: IndexSet<u32> = collector
        .let_sources
        .keys()
        .chain(&collector.owned_lets)
        .copied()
        .collect();
    for (local, _) in &collector.match_sources {
        fresh.insert(*local);
    }
    // A by-value parameter is owned, the caller having copied or moved it in,
    // unless the caller passes it uncopied.
    for p in collector.params {
        if !type_table.is_spelled_reference(p.type_id) && !shared.contains(&p.local_index) {
            fresh.insert(p.local_index);
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (&local, sources) in &collector.let_sources {
            if fresh.contains(&local)
                && !sources
                    .iter()
                    .all(|s| is_owned_value(s, &fresh, oracle, type_table))
            {
                fresh.swap_remove(&local);
                changed = true;
            }
        }
        for (local, scrut) in &collector.match_sources {
            if fresh.contains(local) && !is_owned_value(scrut, &fresh, oracle, type_table) {
                fresh.swap_remove(local);
                changed = true;
            }
        }
    }
    fresh
}

/// The locals whose every `let` reads through an immutable reference parameter
/// into a binding the body then writes. The translator copies each such `let`:
/// a written binding shares nothing, and nothing moves out of a caller's
/// storage. So the binding owns its value, whatever the value is.
pub fn owned_lets(func: &TirFunction, type_table: &TypeTable) -> IndexSet<u32> {
    let Some(body) = &func.body else {
        return IndexSet::default();
    };
    let mut scan = OwnedLetScan {
        params: &func.params,
        type_table,
        through_ref: IndexSet::default(),
        other: IndexSet::default(),
        written: IndexSet::default(),
    };
    scan.visit_block(body);
    scan.through_ref
        .into_iter()
        .filter(|l| !scan.other.contains(l) && scan.written.contains(l))
        .collect()
}

struct OwnedLetScan<'a> {
    params: &'a [TirParam],
    type_table: &'a TypeTable,
    /// Locals with a `let` reading through a reference parameter.
    through_ref: IndexSet<u32>,
    /// Locals with any other `let`.
    other: IndexSet<u32>,
    /// The locals a write lands in: an assignment into a projection of one, or
    /// a `&mut` of one or of its projection.
    written: IndexSet<u32>,
}

impl OwnedLetScan<'_> {
    /// `*p`, or a field chain over `*p` or `p`, `p` an immutable reference
    /// parameter.
    fn reads_through_reference_param(&self, expr: &TirExpr) -> bool {
        let is_reference_param = |e: &TirExpr| {
            matches!(e.kind, TirExprKind::Local { index, .. }
                if self.params.iter().any(|p| p.local_index == index && !p.is_mut))
                && self.type_table.is_spelled_reference(e.type_id)
        };
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => is_reference_param(inner),
            TirExprKind::FieldAccess { expr: inner, .. } => {
                is_reference_param(inner) || self.reads_through_reference_param(inner)
            }
            _ => false,
        }
    }
}

impl TirRefVisitor for OwnedLetScan<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            storage,
            ..
        } = &stmt.kind
        {
            let through_ref = *storage == LetStorage::Planned
                && needs_value_copy(value.type_id, self.type_table)
                && self.reads_through_reference_param(value);
            if through_ref {
                &mut self.through_ref
            } else {
                &mut self.other
            }
            .insert(*local_index);
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        let written = match &expr.kind {
            TirExprKind::Assign { target, .. }
                if !matches!(target.kind, TirExprKind::Local { .. }) =>
            {
                place_root(target)
            }
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: inner,
            } => place_root(inner),
            _ => None,
        };
        self.written.extend(written);
        self.walk_expr_in_frame(expr);
    }
}

/// Each body function's [`BindingCollector`], by id, for the analyses that
/// read the bodies between two rewrites of them.
pub struct Bindings<'a>(Vec<Option<BindingCollector<'a>>>);

impl<'a> Bindings<'a> {
    pub fn collect(functions: &[&'a TirFunction], type_table: &TypeTable, exec: &Executor) -> Self {
        Self(exec.map(functions, |&func| {
            func.body
                .is_some()
                .then(|| BindingCollector::collect(func, type_table))
        }))
    }

    fn of(&self, id: u32) -> &BindingCollector<'a> {
        self.0[id as usize]
            .as_ref()
            .expect("only a body function is asked of")
    }
}

/// Collects, per non-parameter local, the value expressions it is bound from:
/// `let` initializers and — for a match-arm binding — the scrutinee it
/// destructures (fresh iff the scrutinee is). An [`owned_lets`] binding leaves
/// no source to judge. The `TirRefVisitor` trait borrows nodes for less than
/// the body's lifetime, so the sources are cloned; this is a one-time analysis
/// pass.
struct BindingCollector<'a> {
    params: &'a [TirParam],
    let_sources: IndexMap<u32, Vec<TirExpr>>,
    owned_lets: IndexSet<u32>,
    match_sources: Vec<(u32, TirExpr)>,
}

impl<'a> BindingCollector<'a> {
    fn collect(func: &'a TirFunction, type_table: &TypeTable) -> Self {
        let mut collector = Self {
            params: &func.params,
            let_sources: IndexMap::default(),
            owned_lets: owned_lets(func, type_table),
            match_sources: Vec::new(),
        };
        collector.visit_block(func.body.as_ref().expect("members have bodies"));
        collector
    }

    fn n_params(&self) -> u32 {
        u32::try_from(self.params.len()).expect("a parameter count fits in u32")
    }

    /// Every value `local` is bound from.
    fn sources_of(&self, local: u32) -> Vec<&TirExpr> {
        let lets = self.let_sources.get(&local).into_iter().flatten();
        let scrutinees = self
            .match_sources
            .iter()
            .filter(move |(l, _)| *l == local)
            .map(|(_, scrut)| scrut);
        lets.chain(scrutinees).collect()
    }
}

impl TirRefVisitor for BindingCollector<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &stmt.kind
            && *local_index >= self.n_params()
            && !self.owned_lets.contains(local_index)
        {
            self.let_sources
                .entry(*local_index)
                .or_default()
                .push(value.clone());
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Match { expr: scrut, arms } = &expr.kind {
            for arm in arms {
                let mut binds: IndexSet<u32> = IndexSet::default();
                analyze::collect_pattern_bindings(&arm.pattern, &mut binds);
                for b in binds {
                    if b >= self.n_params() {
                        self.match_sources.push((b, (**scrut).clone()));
                    }
                }
            }
        }
        self.walk_expr_in_frame(expr);
    }
}
