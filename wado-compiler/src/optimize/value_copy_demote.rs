//! Demote a deep `$value_copy$T` of a `List<E>` to a shallow spine copy when the
//! binding's elements are provably never mutated through it. Such a copy is one
//! the lower phase could not drop, its binding not being fully read-only; but a
//! binding only *spine*-mutated (`sort`, `push`) can share the element objects,
//! so the call is rewritten to a sibling helper using `array_clone_shallow`.
//!
//! TODO(optimizer): expose the element-immutability analysis for
//! `container_sroa`'s whitelist and nested-`List<List<T>>` demotion. Its
//! recursion guard reports `false` at any recursive call site.

use crate::compiler_item::SeqField;
use crate::hashmap::{IndexMap, IndexSet};

use crate::nir::{FuncCell, FuncRef, FunctionKind, FunctionRef, NirParam, NirUnaryOp};
use crate::nir_arena::{Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_package::NirPackage;
use crate::nir_visitor::reachable_exprs;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::arena_query::storage_root;
use super::arena_query::{
    MentionIndex, holds_reference, is_local, reachable_blocks, strip_refs,
};
use super::gate::{FunctionGate, GatedPass};
use crate::ast::Visibility;
use crate::compiler_trace;
use crate::module_source::ModuleSource;
use crate::name::shallow_copy_helper_name;
use crate::nir::FuncId;
use crate::optimize::dce::{DescriptorCache, callee_descriptor};
use crate::optimize::heap_effect::{
    HeapEffects, HeapEffectsCache, LazyHeapFrame, for_each_leaf_local,
};
use crate::parallel::lock;
use cranelift_entity::EntityRef;
use std::sync::Mutex;

/// A function's canonical [`FuncId`]: the wrapper / demoted / shallow sets key
/// on it, and a call site is matched by its stamped `func_id`.
type FuncKey = FuncId;

/// Returns whether anything changed (a binding was retargeted or a shallow
/// specialization was added), so the optimizer's dirty-set gate can re-examine
/// the touched functions and accommodate the new ones.
pub fn demote_value_copies(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    descriptor_cache: &mut DescriptorCache,
    heap: &mut HeapEffectsCache,
) -> bool {
    // Intern the `array_clone_shallow` builtin the synthesized twins call, so
    // those calls are born resolved. One id serves all instantiations (the key
    // ignores type args, which ride the node).
    let array_clone_shallow_id = project.intern_extern(&FunctionRef {
        module_source: ModuleSource::builtin(),
        name: "array_clone_shallow".to_string(),
        monomorph_info: None,
        method_info: None,
    });
    // Callee identity by `func_id` (descriptor table built once from the records,
    // borrow-safe, indexed by `func_id.index()` == store position). A call site's
    // identity (builtin name, wrapper membership, callee key) is read through its
    // stamped `func_id`, not the call node's `FunctionRef`. Built after the
    // `array_clone_shallow` intern so it includes that stub; the later synthesis
    // (Phase 2a) appends shallow twins, but no recognizer reads those by id.
    let descriptors = descriptor_cache.descriptors(project);

    // Identify `$value_copy$T` helpers whose body is an `List<E>` wrapper
    // copy: `return StructLiteral { repr: array_clone(v.repr), used: ... }`,
    // excluding helpers that reach a variant deep-copy.
    let mut list_wrapper_copies: IndexSet<FuncKey> = IndexSet::default();
    {
        let type_table = project.type_table.borrow();
        let variant_reaching = helpers_reaching_variant_copies(project, descriptors, &type_table);
        for f in &project.functions {
            let f = f.borrow();
            if f.value_copy_type().is_some()
                && let Some(body) = &f.body
                && body_is_list_wrapper_copy(body, descriptors)
                && let Some(id) = f.id
                && !variant_reaching.contains(&id)
            {
                list_wrapper_copies.insert(id);
            }
        }
    }
    compiler_trace!(
        "demote",
        "array-wrapper value-copy helpers: {}",
        list_wrapper_copies.len()
    );
    if list_wrapper_copies.is_empty() {
        return false;
    }

    let type_table_rc = project.type_table.clone();
    let type_table = type_table_rc.borrow();
    let type_table: &TypeTable = &type_table;
    let effects = heap.effects(project, type_table, gate.exec());
    let element_accessors = element_accessors(project);

    // Phase 1: per `(function, target-local)`, AND-combine the eligibility
    // of every value-copy-wrapper binding to that local. A local bound by
    // several wrapper copies is demoted only when *every* binding is
    // eligible — so the single `(fi, local)` key precisely drives the
    // rewrite, and a binding whose sibling is unsafe stays deep rather than
    // being collaterally demoted.
    let dirty = gate.dirty_funcs(GatedPass::ValueCopyDemote, project.functions.len());
    let functions = &project.functions;
    let exact = Mutex::default();
    let per_function = gate.exec().map(&dirty, |fid| {
        let fi = fid.index();
        let mut site_elig: IndexMap<(usize, u32), bool> = IndexMap::default();
        let mut site_key: IndexMap<(usize, u32), FuncKey> = IndexMap::default();
        let f = functions[fi].borrow();
        if let Some(body) = f.body.as_ref().filter(|_| f.value_copy_type().is_none()) {
            let mut analyzer = Analyzer {
                funcs: functions,
                descriptors,
                element_accessors: &element_accessors,
                type_table,
                exact: &exact,
                provisional: IndexMap::default(),
                guard_answers: 0,
                body_mentions: None,
            };
            collect_sites(
                body,
                &list_wrapper_copies,
                &f.params,
                fi,
                &mut analyzer,
                &effects,
                &mut site_elig,
                &mut site_key,
            );
        }
        (site_elig, site_key)
    });
    let mut site_elig: IndexMap<(usize, u32), bool> = IndexMap::default();
    let mut site_key: IndexMap<(usize, u32), FuncKey> = IndexMap::default();
    for (elig, key) in per_function {
        site_elig.extend(elig);
        site_key.extend(key);
    }

    let mut demoted_keys: IndexSet<FuncKey> = IndexSet::default();
    for (loc, &elig) in &site_elig {
        if elig {
            demoted_keys.insert(site_key[loc]);
        }
    }
    compiler_trace!("demote", "demoted helper keys: {}", demoted_keys.len());
    if demoted_keys.is_empty() {
        return false;
    }

    // Phase 2a: synthesize a shallow sibling helper per demoted deep helper.
    // Each twin is born resolved: minted a `FuncId` at its eventual store
    // position and registered in the reverse index, so its callers stamp the
    // twin's id directly (`shallow_id`).
    let mut shallow_id: IndexMap<FuncKey, FuncId> = IndexMap::default();
    let mut new_funcs: Vec<FuncRef> = Vec::new();
    let mut next = project.next_func_id().index();
    for &deep_key in &demoted_keys {
        // The shallow twin's identity mirrors the deep helper's (a clone with a
        // `$shallow` name), so its `func_index` key reuses the deep helper's
        // `monomorph_info` / `method_info`.
        let (new_name, existing_ref) = {
            let deep = project.functions[deep_key.index()].borrow();
            let new_name = shallow_copy_helper_name(&deep.name);
            let existing_ref = FunctionRef {
                module_source: deep.module_source.clone(),
                name: new_name.clone(),
                monomorph_info: deep.monomorph_info.clone(),
                method_info: deep.method_info.clone(),
            };
            (new_name, existing_ref)
        };
        // A prior fixed-point iteration may already have synthesized this
        // helper; reuse it (and its id) rather than adding a duplicate.
        if let Some(id) = project.func_id_of(&existing_ref) {
            shallow_id.insert(deep_key, id);
            continue;
        }
        let mut shallow = project.functions[deep_key.index()].borrow().clone();
        shallow.name.clone_from(&new_name);
        shallow.kind = FunctionKind::Regular;
        shallow.visibility = Visibility::Private;
        shallow.is_export = false;
        let id = FuncId::new(next);
        next += 1;
        shallow.id = Some(id);
        if let Some(body) = &mut shallow.body {
            rewrite_array_clone_to_shallow(body, array_clone_shallow_id, descriptors);
        }
        let key = FunctionRef::from_resolved(&shallow, shallow.module_source.clone()).function_id();
        project.func_index.insert(key, id);
        shallow_id.insert(deep_key, id);
        new_funcs.push(FuncCell::new(shallow));
    }

    // Phase 2b: a pure mechanical rewrite — retarget exactly the
    // `(fi, local)` bindings marked eligible. No analysis here, so it needs
    // no `&project.functions` borrow and cannot conflict with the mutation.
    let mut touched: IndexSet<usize> = IndexSet::default();
    for ((fi, _), &elig) in &site_elig {
        if elig {
            touched.insert(*fi);
        }
    }
    let changed = !touched.is_empty() || !new_funcs.is_empty();
    for &fi in &touched {
        let mut f = project.functions[fi].borrow_mut();
        if let Some(body) = &mut f.body {
            retarget_block(body, fi, &site_elig, &list_wrapper_copies, &shallow_id);
        }
    }
    project.functions.extend(new_funcs);
    project
        .shallow_copy_clones
        .extend(shallow_id.values().copied());
    // Report the retargeted callers; the appended shallow specializations get a
    // fresh dirty gate slot via the gate's auto-grow on first access. Retarget
    // shifts a caller's call edges (a `$value_copy$` call → its shallow twin),
    // which only costs propagation precision, not correctness.
    for fi in touched {
        gate.mark_changed(FuncId::new(fi));
    }
    changed
}

// ---------------------------------------------------------------------------
// Helper-shape detection / rewrite
// ---------------------------------------------------------------------------

fn body_is_list_wrapper_copy(body: &Body, descriptors: &[FunctionRef]) -> bool {
    // `return StructLiteral { fields: [.., repr: Call(array_clone, ..), ..] }`
    for s in &body.blocks[body.root()].stmts {
        if let StmtKind::Return { value: Some(v) } = &body.stmts[*s].kind
            && let Some(ve) = v.as_expr()
            && let ExprKind::StructLiteral { fields, .. } = &body.exprs[ve].kind
        {
            return fields.iter().any(|fld| {
                fld.name == SeqField::Backing.field_name()
                    && fld.value.as_expr().is_some_and(|fe| {
                        matches!(&body.exprs[fe].kind,
                            ExprKind::Call { func_id, .. }
                                if is_array_clone(*func_id, descriptors))
                    })
            });
        }
    }
    false
}

/// Value-copy helpers whose deep copy transitively runs a variant
/// deep-copy. A `match` payload binding aliases the payload storage in
/// place, a flow the element-cleanliness analysis cannot see, so such
/// wrappers must stay deep. Derived from the helper bodies themselves,
/// so it cannot drift from what the deep copy does.
fn helpers_reaching_variant_copies(
    project: &NirPackage,
    descriptors: &[FunctionRef],
    type_table: &TypeTable,
) -> IndexSet<FuncKey> {
    let value_copy_ids = project.value_copy_func_ids();
    let mut helper_by_type: IndexMap<TypeId, FuncKey> = IndexMap::default();
    let mut seeds: IndexSet<FuncKey> = IndexSet::default();
    for f in &project.functions {
        let f = f.borrow();
        let (Some(copy_type), Some(id)) = (f.value_copy_type(), f.id) else {
            continue;
        };
        helper_by_type.insert(copy_type, id);
        if is_variant_type(copy_type, type_table) {
            seeds.insert(id);
        }
    }
    let mut edges: IndexMap<FuncKey, IndexSet<FuncKey>> = IndexMap::default();
    for f in &project.functions {
        let f = f.borrow();
        let (Some(_), Some(id), Some(body)) = (f.value_copy_type(), f.id, f.body.as_ref()) else {
            continue;
        };
        let callees = edges.entry(id).or_default();
        for e in reachable_exprs(body) {
            if let ExprKind::Call { func_id, .. } = &body.exprs[e].kind {
                if value_copy_ids.contains(func_id) {
                    callees.insert(*func_id);
                } else if is_array_clone(*func_id, descriptors)
                    && let Some(elem) = array_clone_element_type(body, e)
                    && let Some(elem_helper) = helper_by_type.get(&elem)
                {
                    callees.insert(*elem_helper);
                }
            }
        }
    }
    let mut leaky = seeds;
    let mut changed = true;
    while changed {
        changed = false;
        for (caller, callees) in &edges {
            if !leaky.contains(caller) && callees.iter().any(|c| leaky.contains(c)) {
                leaky.insert(*caller);
                changed = true;
            }
        }
    }
    leaky
}

/// Dead helpers can outlive their type's DCE pruning; a pruned id counts
/// as a variant (conservative).
fn is_variant_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    match type_table.get_pruned(type_id) {
        Some(ResolvedType::Variant { .. }) => true,
        Some(_) => false,
        None => true,
    }
}

fn array_clone_element_type(body: &Body, call: ExprId) -> Option<TypeId> {
    if let ExprKind::Call { type_args, .. } = &body.exprs[call].kind {
        type_args.first().copied()
    } else {
        None
    }
}

/// Whether the call's stamped `func_id` resolves to `builtin::array_clone`
/// or its right-sized sibling `builtin::array_clone_prefix` (the `List<T>` /
/// `String` wrapper copies use the latter; both demote the same way).
fn is_array_clone(func_id: FuncId, descriptors: &[FunctionRef]) -> bool {
    matches!(
        callee_descriptor(descriptors, func_id).intrinsic(),
        Some("array_clone" | "array_clone_prefix")
    )
}

/// Rewrite every reachable `builtin::array_clone` call in `body` to its
/// shallow sibling `array_clone_shallow`.
fn rewrite_array_clone_to_shallow(
    body: &mut Body,
    array_clone_shallow_id: FuncId,
    descriptors: &[FunctionRef],
) {
    for id in reachable_exprs(body) {
        if let ExprKind::Call { func_id, .. } = &mut body.exprs[id].kind
            && is_array_clone(*func_id, descriptors)
        {
            // Retarget to the shallow sibling by id; codegen reads the callee
            // descriptor from `func_id` (`store[id]`), so no node `FunctionRef`
            // rewrite is needed. The key ignores type args, so one id serves all.
            *func_id = array_clone_shallow_id;
        }
    }
}

// ---------------------------------------------------------------------------
// Call-site collection / retargeting
// ---------------------------------------------------------------------------

/// If the expression at `value` is a one-argument call to an array-wrapper
/// `$value_copy$T` helper, return that helper's key.
fn wrapper_call_key(body: &Body, value: ExprId, wrappers: &IndexSet<FuncKey>) -> Option<FuncKey> {
    if let ExprKind::Call { func_id, args, .. } = &body.exprs[value].kind
        && args.len() == 1
        && wrappers.contains(func_id)
    {
        return Some(*func_id);
    }
    None
}

/// The `(value, target-local)` binding a statement establishes, when it is a
/// The `(value, target-local)` a `let x = …` establishes.
///
/// Only the `let` form participates: a whole-handle rebind `x = $value_copy$T(…)`
/// is never eligible — `handle_is_element_clean` sees the reassignment of `x` as
/// a mutation, so `demote_candidate` always rejects it — so collecting the
/// `Assign` form would only add a dead, always-false site.
fn stmt_binding(body: &Body, s: StmtId) -> Option<(ExprId, u32)> {
    match &body.stmts[s].kind {
        StmtKind::Let {
            local_index, value, ..
        } => value.and_then(Operand::as_expr).map(|e| (e, *local_index)),
        _ => None,
    }
}

/// For every `let x = $value_copy$T(arg)` binding to a value-copy-wrapper
/// helper, AND-combine its eligibility into `site_elig[(fi, x)]`. The
/// per-`(fi, x)` key and the AND-combine are both order-independent (a local's
/// value-copy wrapper is fixed by its type), so a flat sweep over every
/// reachable statement matches the former depth-first descent exactly.
fn collect_sites(
    body: &Body,
    wrappers: &IndexSet<FuncKey>,
    params: &[NirParam],
    fi: usize,
    an: &mut Analyzer,
    effects: &HeapEffects,
    site_elig: &mut IndexMap<(usize, u32), bool>,
    site_key: &mut IndexMap<(usize, u32), FuncKey>,
) {
    let heap = LazyHeapFrame::new(effects, params.iter().map(|p| p.local_index).collect());
    for block in reachable_blocks(body) {
        let stmts = body.blocks[block].stmts.clone();
        for s in stmts {
            if let Some((value, target)) = stmt_binding(body, s)
                && let Some(key) = wrapper_call_key(body, value, wrappers)
            {
                let elig = demote_candidate(body, value, target, params, an, &heap);
                let loc = (fi, target);
                site_elig
                    .entry(loc)
                    .and_modify(|e| *e &= elig)
                    .or_insert(elig);
                site_key.entry(loc).or_insert(key);
            }
        }
    }
}

/// True when `idx` is a parameter declared as an immutable reference (`&T`):
/// the body cannot mutate `*idx` at all, so its elements are element-clean.
fn is_immutable_ref_param(params: &[NirParam], type_table: &TypeTable, idx: u32) -> bool {
    params
        .iter()
        .any(|p| p.local_index == idx && matches!(type_table.get(p.type_id), ResolvedType::Ref(_)))
}

/// Whether `op` is a provably-fresh rvalue: a value materialized here that
/// aliases no pre-existing storage, so a shallow copy of it shares elements with
/// nothing observable. Conservative: an aggregate literal qualifies only when
/// each part does, since `List { repr: buf, .. }` is new while `buf` is not; a
/// call, index or field read may return an alias and does not.
fn rvalue_is_fresh(body: &Body, type_table: &TypeTable, op: Operand) -> bool {
    if !holds_reference(type_table, body.operand_type(op)) {
        return true;
    }
    let e = match op {
        Operand::Expr(e) => e,
        Operand::Value(v) => {
            let mut reads_local = false;
            for_each_leaf_local(body, v, &mut |_| reads_local = true);
            return !reads_local;
        }
    };
    let literal = matches!(
        &body.exprs[e].kind,
        ExprKind::ArrayLiteral { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::VariantConstruct { .. }
    );
    if !literal {
        return false;
    }
    let mut parts_fresh = true;
    body.for_each_operand(NodeRef::Expr(e), |part| {
        parts_fresh &= rvalue_is_fresh(body, type_table, part);
    });
    parts_fresh
}

/// True when the binding `target_idx` and the source `value` reads from are
/// both element-clean — i.e. demoting `value` (an array-wrapper value copy)
/// to a shallow copy is observably equivalent to the deep copy.
fn demote_candidate(
    body: &Body,
    value: ExprId,
    target_idx: u32,
    params: &[NirParam],
    an: &mut Analyzer,
    heap: &LazyHeapFrame,
) -> bool {
    let arg0 = match &body.exprs[value].kind {
        ExprKind::Call { args, .. } => args[0].expr,
        _ => return false,
    };
    if !an.handle_is_element_clean(body, target_idx) {
        compiler_trace!(
            "demote",
            "target local {} not element-clean — skip",
            target_idx
        );
        return false;
    }
    // The argument side: an immutable-ref parameter cannot be mutated; a rvalue
    // rooted at a local requires every use of that root to be element-clean;
    // and an unrooted rvalue is clean only when it is *provably fresh* — a
    // missing storage root does NOT imply freshness (`container.index_value(i)`
    // returns `None` yet aliases the container, whose elements a later mutation
    // could change under a shared shallow copy).
    let arg_expr = arg0.as_expr();
    match arg_expr.and_then(|e| storage_root(body, e)) {
        None => rvalue_is_fresh(body, an.type_table, arg0),
        Some(root) => {
            let clean = is_immutable_ref_param(params, an.type_table, root)
                || an.arg_local_is_element_clean(body, root);
            if !clean {
                compiler_trace!("demote", "arg root local {} not element-clean — skip", root);
                return false;
            }
            let exposed = elements_exposed(heap, body, value, target_idx, root);
            if exposed {
                compiler_trace!("demote", "elements of local {} exposed — skip", root);
            }
            !exposed
        }
    }
}

/// Whether an element the spine copy `target` shares with `root` may be written
/// through another handle, or by the caller once the copy escapes.
fn elements_exposed(
    heap: &LazyHeapFrame,
    body: &Body,
    value: ExprId,
    target: u32,
    root: u32,
) -> bool {
    let Some(keys) = heap.effects.element_reach(body.exprs[value].type_id) else {
        return true;
    };
    let frame = heap.get(body);
    let own = |op: Operand| {
        op.as_expr()
            .and_then(|e| storage_root(body, e))
            .is_some_and(|l| l == target || l == root)
    };
    frame.written(heap.effects, body, &keys, root, own)
        || frame.written(heap.effects, body, &keys, target, own)
        || frame.outlives_sharing(target, root)
}

/// Phase 2b mechanical rewrite: for each `let x = …` binding whose `(fi, x)` is
/// marked eligible, retarget the value-copy-wrapper call to its shallow sibling.
/// Pure rewrite — no analysis, so it cannot conflict with the `&mut` borrow of
/// the function. Targets are gathered first (an immutable sweep), then
/// rewritten, since each retarget is independent. Only `let` bindings are
/// eligible (see [`stmt_binding`]).
fn retarget_block(
    body: &mut Body,
    fi: usize,
    site_elig: &IndexMap<(usize, u32), bool>,
    wrappers: &IndexSet<FuncKey>,
    shallow_id: &IndexMap<FuncKey, FuncId>,
) {
    let mut targets: Vec<ExprId> = Vec::new();
    for block in reachable_blocks(body) {
        for s in &body.blocks[block].stmts {
            if let StmtKind::Let { local_index, .. } = &body.stmts[*s].kind
                && site_elig.get(&(fi, *local_index)) == Some(&true)
                && let Some(value) = stmt_binding_value(body, *s)
            {
                targets.push(value);
            }
        }
    }
    for id in targets {
        retarget_wrapper_call(body, id, wrappers, shallow_id);
    }
}

/// The binding value of a `let` statement (a promoted-constant binding has no
/// skeleton value to demote). Only `let` bindings are demote sites; see
/// [`stmt_binding`].
fn stmt_binding_value(body: &Body, s: StmtId) -> Option<ExprId> {
    match &body.stmts[s].kind {
        StmtKind::Let { value, .. } => value.and_then(Operand::as_expr),
        _ => None,
    }
}

/// Rewrite a value-copy-wrapper call to its synthesized shallow sibling.
fn retarget_wrapper_call(
    body: &mut Body,
    value: ExprId,
    wrappers: &IndexSet<FuncKey>,
    shallow_id: &IndexMap<FuncKey, FuncId>,
) {
    if let ExprKind::Call { func_id, args, .. } = &mut body.exprs[value].kind
        && args.len() == 1
        && wrappers.contains(func_id)
        && let Some(&shallow) = shallow_id.get(func_id)
    {
        // Retarget to the shallow twin by id; codegen reads the callee descriptor
        // from `func_id` (`store[id]`), so no node `FunctionRef` rewrite is needed
        // (born resolved; the twin was interned in Phase 2a).
        *func_id = shallow;
    }
}

// ---------------------------------------------------------------------------
// Element-immutability analysis
// ---------------------------------------------------------------------------

struct Analyzer<'a> {
    funcs: &'a [FuncRef],
    descriptors: &'a [FunctionRef],
    /// The builtins that hand back a handle into an array argument.
    element_accessors: &'a IndexSet<FuncId>,
    type_table: &'a TypeTable,
    /// Element-immutability verdicts no recursion guard decided. Such a
    /// verdict is the same whichever visit asks first, so every visit shares
    /// them.
    exact: &'a Mutex<IndexMap<FuncKey, bool>>,
    /// This visit's verdicts that rest on the recursion guard's provisional
    /// `false`: another visit, asking in another order, may answer otherwise.
    provisional: IndexMap<FuncKey, bool>,
    /// How many answers so far rested on the recursion guard.
    guard_answers: usize,
    /// The mentions in the one body whose handles are vetted, indexed at the
    /// first handle.
    body_mentions: Option<MentionIndex>,
}

impl Analyzer<'_> {
    /// True when `param0` of the callee (its `self`) is `&mut self`. `key` is the
    /// callee's `FuncId` (== store position).
    fn callee_mutates_self(&self, key: FuncKey) -> Option<bool> {
        let f = self.funcs.get(key.index())?.borrow();
        let p0 = f.params.first()?;
        Some(self.type_table.is_mut_ref(p0.type_id))
    }

    /// True when calling `key` (a `&mut self` method) cannot mutate any
    /// element of `self`. Memoized; recursion is conservatively `false`.
    fn is_method_element_immutable(&mut self, key: FuncKey) -> bool {
        let mut visiting: IndexSet<FuncKey> = IndexSet::default();
        let r = self.verify(key, &mut visiting);
        compiler_trace!("demote", "eimm({}) = {}", key.index(), r);
        r
    }

    fn verify(&mut self, key: FuncKey, visiting: &mut IndexSet<FuncKey>) -> bool {
        if let Some(&v) = lock(self.exact).get(&key) {
            return v;
        }
        if let Some(&v) = self.provisional.get(&key) {
            self.guard_answers += 1;
            return v;
        }
        if visiting.contains(&key) {
            self.guard_answers += 1;
            return false; // recursion guard — conservative
        }
        let guard_answers = self.guard_answers;
        let Some(func_rc) = self.funcs.get(key.index()) else {
            compiler_trace!(
                "demote",
                "verify: callee {} not found in package",
                key.index()
            );
            return false;
        };
        visiting.insert(key);
        let body_opt = func_rc.borrow().body.clone();
        let result = match body_opt {
            Some(body) => {
                let mut tainted: IndexSet<u32> = IndexSet::default();
                tainted.insert(0); // local 0 == self
                let mut v = ElementImmutable {
                    analyzer: self,
                    tainted,
                    visiting,
                    clean: true,
                };
                v.visit_node(&body, NodeRef::Block(body.root()));
                v.clean
            }
            None => false,
        };
        visiting.swap_remove(&key);
        if self.guard_answers == guard_answers {
            lock(self.exact).insert(key, result);
        } else {
            self.provisional.insert(key, result);
        }
        result
    }

    /// True when `callee` is a builtin intrinsic. No builtin mutates an
    /// element's pointee (`array_set` rewrites a spine slot; `array_get_value` /
    /// `select` forward values), so a by-value argument moved into one cannot
    /// reach the demoted spine's shared elements.
    fn callee_is_builtin(&self, callee: FuncKey) -> bool {
        callee_descriptor(self.descriptors, callee)
            .intrinsic()
            .is_some()
    }

    /// True when every use of local `idx` in `body` keeps the array's
    /// elements immutable: spine-only methods, index/field reads, by-value
    /// or `&` argument passing.
    fn handle_is_element_clean(&mut self, body: &Body, idx: u32) -> bool {
        let mentions = self
            .body_mentions
            .take()
            .unwrap_or_else(|| MentionIndex::new(body));
        let mut v = ElementClean {
            analyzer: self,
            mentions: &mentions,
            idx,
            clean: true,
        };
        v.visit_node(body, NodeRef::Block(body.root()));
        let clean = v.clean;
        self.body_mentions = Some(mentions);
        clean
    }

    /// The `arg` of a value-copy: element-clean when it is an immutable-ref
    /// parameter (the body cannot mutate `*arg` at all) or when every use is
    /// element-clean.
    fn arg_local_is_element_clean(&mut self, body: &Body, idx: u32) -> bool {
        self.handle_is_element_clean(body, idx)
    }
}

/// Element-cleanliness check for a single handle local `idx`: every use of it
/// must keep the array's elements immutable (spine-only methods, index/field
/// reads, by-value or `&` argument passing). Recurses through every nested
/// node — including match-arm and destructure patterns — via the arena
/// `for_each_child` walk; only the storage-sharing shapes are special-cased.
/// Every verdict of unclean rests on a mention of the handle, so a subtree
/// mentioning none is skipped.
struct ElementClean<'a, 'b> {
    analyzer: &'b mut Analyzer<'a>,
    mentions: &'b MentionIndex,
    idx: u32,
    clean: bool,
}

impl ElementClean<'_, '_> {
    /// Default walk: descend into every id-bearing child. Statement / block /
    /// pattern nodes have no override, so they fall here; expression nodes
    /// dispatch to the override.
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if !self.clean || !self.mentions.mentions(node, self.idx) {
            return;
        }
        if let NodeRef::Expr(id) = node {
            self.visit_expr(body, id);
            return;
        }
        let mut kids = Vec::new();
        body.for_each_child(node, |c| kids.push(c));
        for c in kids {
            self.visit_node(body, c);
            if !self.clean {
                return;
            }
        }
    }

    fn walk_expr(&mut self, body: &Body, id: ExprId) {
        let mut kids = Vec::new();
        body.for_each_child(NodeRef::Expr(id), |c| kids.push(c));
        for c in kids {
            self.visit_node(body, c);
            if !self.clean {
                return;
            }
        }
    }

    fn visit_expr(&mut self, body: &Body, id: ExprId) {
        if !self.clean || !self.mentions.mentions(NodeRef::Expr(id), self.idx) {
            return;
        }
        let idx = self.idx;
        match &body.exprs[id].kind {
            ExprKind::Local { index, .. } => {
                if *index == idx {
                    self.clean = false;
                }
            }
            ExprKind::Unary {
                op: NirUnaryOp::Ref,
                expr: inner,
            } if inner.as_expr().is_some_and(|ie| is_local(body, ie, idx)) => {
                if !is_read_only_ref(self.analyzer.type_table, body.exprs[id].type_id) {
                    self.clean = false;
                }
            }
            kind if kind.as_method_call().is_some() => {
                let Some((receiver, callee, rest)) = kind.as_method_call() else {
                    return;
                };
                let args: Vec<Operand> = rest.iter().map(|a| a.expr).collect();
                // A promoted constant receiver is never the demote candidate
                // handle and has nothing to vet; only a skeleton receiver does.
                if let Some(recv_e) = receiver.as_expr() {
                    // The receiver auto-refs to `&self` / `&mut self`, so strip
                    // the wrapping reference before matching the handle.
                    let recv = strip_refs(body, recv_e);
                    if is_local(body, recv, idx) {
                        // Receiver is the handle itself: `x.method()`.
                        let safe = match self.analyzer.callee_mutates_self(callee) {
                            Some(false) => true, // &self
                            // A method handing back a `&mut` lets the
                            // caller write an element whatever its own body
                            // writes, so what it returns decides too.
                            Some(true) => {
                                !self.analyzer.type_table.is_mut_ref(body.exprs[id].type_id)
                                    && self.analyzer.is_method_element_immutable(callee)
                            }
                            None => false,
                        };
                        if !safe {
                            self.clean = false;
                            return;
                        }
                    } else if self.mentions.mentions(NodeRef::Expr(recv_e), idx) {
                        // The handle appears inside the receiver — an element
                        // or field of it (`x[i].method()`, `x.get(i).method()`,
                        // `x.field.method()`). A `&mut self` method there may
                        // mutate an element, which a shallow copy would share.
                        // A `&self` method is a read; recurse to vet the
                        // receiver. (`x[i]` lowers to an `List::index` method
                        // call, not a bare `Index`, so a structural root check
                        // is not enough — match on the handle appearing at all.)
                        if self.analyzer.callee_mutates_self(callee) != Some(false) {
                            self.clean = false;
                            return;
                        }
                        self.visit_expr(body, recv_e);
                        if !self.clean {
                            return;
                        }
                    } else {
                        self.visit_expr(body, recv_e);
                        if !self.clean {
                            return;
                        }
                    }
                }
                // A by-value handle argument is a MOVE at last use; only a
                // builtin callee provably cannot mutate its elements.
                let clean = self.analyzer.callee_is_builtin(callee);
                for a in args {
                    if let Some(ae) = a.as_expr() {
                        self.visit_call_arg(body, ae, clean);
                        if !self.clean {
                            return;
                        }
                    }
                }
            }
            ExprKind::Call { func_id, args, .. } => {
                let callee = *func_id;
                let clean = self.analyzer.callee_is_builtin(callee);
                let args: Vec<Operand> = args.iter().map(|a| a.expr).collect();
                for a in args {
                    let Some(a) = a.as_expr() else { continue };
                    self.visit_call_arg(body, a, clean);
                    if !self.clean {
                        return;
                    }
                }
            }
            ExprKind::IndirectCall { callee, args, .. } => {
                let callee = *callee;
                let args = args.clone();
                if let Some(ce) = callee.as_expr() {
                    self.visit_expr(body, ce);
                    if !self.clean {
                        return;
                    }
                }
                // The closure body is unverified, so a by-value move into it may
                // mutate elements: never treat its arguments as element-clean.
                for a in args {
                    let Some(ae) = a.as_expr() else { continue };
                    self.visit_call_arg(body, ae, false);
                    if !self.clean {
                        return;
                    }
                }
            }
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } => {
                // `&mut x`, `&mut x[i]`, `&mut x.field` — a mutable
                // reference into the handle escapes our control.
                let inner = *inner;
                // A promoted `Operand::Value` inner is a constant; it mentions no
                // local, so it cannot escape `idx`.
                if inner
                    .as_expr()
                    .is_some_and(|ie| self.mentions.mentions(NodeRef::Expr(ie), idx))
                {
                    self.clean = false;
                }
            }
            ExprKind::Index { expr: base, index } => {
                // Index read `x[i]` produces an element copy.
                let base = *base;
                let index = *index;
                if let Some(be) = base.as_expr()
                    && !is_local(body, be, idx)
                {
                    self.visit_expr(body, be);
                    if !self.clean {
                        return;
                    }
                }
                if let Some(ie) = index.as_expr() {
                    self.visit_expr(body, ie);
                }
            }
            ExprKind::FieldAccess { expr: base, .. } => {
                let base = *base;
                if let Some(be) = base.as_expr()
                    && !is_local(body, be, idx)
                {
                    self.visit_expr(body, be);
                }
            }
            ExprKind::Assign { target, value } => {
                // A write whose target touches `idx` escapes our control.
                let target = *target;
                let value = *value;
                if self.mentions.mentions(NodeRef::Expr(target), idx) {
                    self.clean = false;
                    return;
                }
                if let Some(ve) = value.as_expr() {
                    self.visit_expr(body, ve);
                }
            }
            // Every other shape — operators, casts, aggregates, control flow,
            // and the patterns reached through it — is a plain read; recurse
            // with the canonical walk.
            _ => self.walk_expr(body, id),
        }
    }

    /// `idx` passed as a call argument: a read-only `&` is element-clean,
    /// `&mut idx` is not, and by-value is clean only when the callee cannot
    /// mutate that parameter's elements (`callee_param_immutable`) — last-use
    /// lowering turns a by-value argument into a MOVE, so a mutating callee
    /// would reach the demoted spine's shared elements rather than an
    /// independent copy.
    fn visit_call_arg(&mut self, body: &Body, arg: ExprId, callee_param_immutable: bool) {
        match &body.exprs[arg].kind {
            ExprKind::Local { index, .. } => {
                if *index == self.idx && !callee_param_immutable {
                    self.clean = false;
                }
            }
            _ => self.visit_expr(body, arg),
        }
    }
}

/// Element-immutability proof for a `&mut self` method: whether calling it can
/// mutate any element of `self`. `tainted` holds the locals aliasing `self`'s
/// storage and grows in statement order, `visiting` is the recursion guard
/// shared with [`Analyzer::verify`], and `clean` is the running verdict. Only
/// the storage-escaping shapes are special-cased; the rest recurses.
struct ElementImmutable<'a, 'b, 'c> {
    analyzer: &'b mut Analyzer<'a>,
    tainted: IndexSet<u32>,
    visiting: &'c mut IndexSet<FuncKey>,
    clean: bool,
}

impl ElementImmutable<'_, '_, '_> {
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if !self.clean {
            return;
        }
        match node {
            NodeRef::Stmt(s) => self.visit_stmt(body, s),
            NodeRef::Expr(e) => self.visit_expr(body, e),
            _ => {
                let mut kids = Vec::new();
                body.for_each_child(node, |c| kids.push(c));
                for c in kids {
                    self.visit_node(body, c);
                    if !self.clean {
                        return;
                    }
                }
            }
        }
    }

    fn walk_stmt(&mut self, body: &Body, s: StmtId) {
        let mut kids = Vec::new();
        body.for_each_child(NodeRef::Stmt(s), |c| kids.push(c));
        for c in kids {
            self.visit_node(body, c);
            if !self.clean {
                return;
            }
        }
    }

    fn walk_expr(&mut self, body: &Body, id: ExprId) {
        let mut kids = Vec::new();
        body.for_each_child(NodeRef::Expr(id), |c| kids.push(c));
        for c in kids {
            self.visit_node(body, c);
            if !self.clean {
                return;
            }
        }
    }

    fn visit_stmt(&mut self, body: &Body, s: StmtId) {
        if !self.clean {
            return;
        }
        match &body.stmts[s].kind {
            // `let x = <self-derived>` makes `x` alias self's storage for
            // every later statement. Verify the value first, then taint —
            // this order-sensitivity is why the statement visit is overridden.
            StmtKind::Let {
                local_index, value, ..
            } => {
                let local_index = *local_index;
                let value = *value;
                if let Some(ve) = value.and_then(Operand::as_expr) {
                    self.visit_expr(body, ve);
                    if self.clean
                        && is_self_derived(
                            body,
                            ve,
                            &self.tainted,
                            self.analyzer.type_table,
                            self.analyzer.element_accessors,
                        )
                    {
                        self.tainted.insert(local_index);
                    }
                }
            }
            StmtKind::Expr(Operand::Expr(e)) => {
                let e = *e;
                self.visit_expr(body, e);
                if !self.clean {
                    return;
                }
                // Assign-form taint: `x = <self-derived>` aliases `x` to
                // self's storage thereafter, just like a `let` binding.
                if let ExprKind::Assign { target, value } = &body.exprs[e].kind {
                    let target = *target;
                    let value = *value;
                    if let ExprKind::Local { index, .. } = &body.exprs[target].kind {
                        let index = *index;
                        if is_self_derived_op(
                            body,
                            value,
                            &self.tainted,
                            self.analyzer.type_table,
                            self.analyzer.element_accessors,
                        ) {
                            self.tainted.insert(index);
                        }
                    }
                }
            }
            // If / Loop / LabeledBlock / Return / Break / LetDestructure /
            // Continue carry no taint update of their own; the canonical walk
            // recurses through the shared `tainted` field.
            _ => self.walk_stmt(body, s),
        }
    }

    fn visit_expr(&mut self, body: &Body, id: ExprId) {
        if !self.clean {
            return;
        }
        let tt = self.analyzer.type_table;
        match &body.exprs[id].kind {
            // `&mut <self-derived>` would expose mutable element access.
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } => {
                let inner = *inner;
                if is_self_derived_op(
                    body,
                    inner,
                    &self.tainted,
                    tt,
                    self.analyzer.element_accessors,
                ) {
                    compiler_trace!("demote", "verify reject: &mut of self-derived");
                    self.clean = false;
                    return;
                }
                self.walk_expr(body, id);
            }
            // Field/index write to a self-derived base other than `self`
            // itself (writing `self.repr`/`self.used` is a spine op; writing
            // `array_get_value(...).field` is an element mutation).
            ExprKind::Assign { target, value } => {
                let target = *target;
                let value = *value;
                let bad = match &body.exprs[target].kind {
                    ExprKind::FieldAccess { expr: base, .. } => {
                        let base = *base;
                        // A promoted base is never self-derived, so the guard
                        // short-circuits before the node lookup.
                        is_self_derived_op(
                            body,
                            base,
                            &self.tainted,
                            tt,
                            self.analyzer.element_accessors,
                        ) && base.as_expr().is_some_and(|be| {
                            !matches!(&body.exprs[be].kind, ExprKind::Local { index: 0, .. })
                        })
                    }
                    ExprKind::Index { expr: base, .. } => is_self_derived_op(
                        body,
                        *base,
                        &self.tainted,
                        tt,
                        self.analyzer.element_accessors,
                    ),
                    _ => false,
                };
                if bad {
                    compiler_trace!("demote", "verify reject: element field/index write");
                    self.clean = false;
                    return;
                }
                self.visit_expr(body, target);
                if !self.clean {
                    return;
                }
                if let Some(ve) = value.as_expr() {
                    self.visit_expr(body, ve);
                }
            }
            kind if kind.as_method_call().is_some() => {
                let Some((receiver, callee, rest)) = kind.as_method_call() else {
                    return;
                };
                let args: Vec<ExprId> = rest.iter().filter_map(|a| a.expr.as_expr()).collect();
                // A call whose receiver is self-derived may mutate an element
                // unless the callee is known `&self` (cannot mutate) or a
                // verified element-immutable `&mut self` method. An
                // unresolvable callee is conservatively unsafe.
                if is_self_derived_op(
                    body,
                    receiver,
                    &self.tainted,
                    tt,
                    self.analyzer.element_accessors,
                ) {
                    let ok = match self.analyzer.callee_mutates_self(callee) {
                        Some(false) => true,
                        Some(true) => self.analyzer.verify(callee, self.visiting),
                        None => false,
                    };
                    if !ok {
                        compiler_trace!(
                            "demote",
                            "verify reject: unsafe call on self-derived recv {}",
                            callee.index()
                        );
                        self.clean = false;
                        return;
                    }
                }
                if let Some(re) = receiver.as_expr() {
                    self.visit_expr(body, re);
                    if !self.clean {
                        return;
                    }
                }
                for a in args {
                    self.visit_call_arg(body, a);
                    if !self.clean {
                        compiler_trace!(
                            "demote",
                            "verify reject: bad arg to method {}",
                            callee.index()
                        );
                        return;
                    }
                }
            }
            ExprKind::Call { func_id, args, .. } => {
                // No builtin intrinsic mutates an element's pointee
                // (`array_set` rewrites a spine slot; `array_get_value` / `select`
                // only forward values), so a self-derived arg to a builtin is
                // harmless. Opaque (non-builtin) calls still gate.
                let callee = callee_descriptor(self.analyzer.descriptors, *func_id);
                let is_builtin = callee.intrinsic().is_some();
                let fname = callee.name.clone();
                let args: Vec<Operand> = args.iter().map(|a| a.expr).collect();
                // A builtin storing an element of `self` into another local's
                // storage (`array_move(&mut buf, k, &self.repr, j, 1)`) makes
                // that local an alias of `self`'s elements.
                if is_builtin
                    && args.iter().any(|&a| {
                        is_self_derived_op(
                            body,
                            a,
                            &self.tainted,
                            tt,
                            self.analyzer.element_accessors,
                        )
                    })
                {
                    for &a in &args {
                        if let Some(ae) = a.as_expr()
                            && let ExprKind::Unary {
                                op: NirUnaryOp::MutRef,
                                expr: inner,
                            } = &body.exprs[ae].kind
                            && let Some(ie) = inner.as_expr()
                            && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
                        {
                            self.tainted.insert(*index);
                        }
                    }
                }
                for a in args {
                    let Some(a) = a.as_expr() else { continue };
                    if is_builtin {
                        // The `array_*` intrinsics take `&` / `&mut` first
                        // parameters (WEP-2026-06-02). A `&mut
                        // self.repr` arg to a spine builtin is a spine
                        // handoff, not an element-mutating escape, so peel the
                        // reference wrapper before recursing.
                        let inner = match &body.exprs[a].kind {
                            ExprKind::Unary {
                                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                                expr,
                            } => *expr,
                            _ => a.into(),
                        };
                        if let Some(ie) = inner.as_expr() {
                            self.visit_expr(body, ie);
                        }
                    } else {
                        self.visit_call_arg(body, a);
                    }
                    if !self.clean {
                        compiler_trace!(
                            "demote",
                            "verify reject: self-derived arg to call {}",
                            fname
                        );
                        return;
                    }
                }
            }
            ExprKind::IndirectCall { callee, args, .. } => {
                // Invoking a closure that captured a self-derived value runs
                // its (unverified) body with access to `self`'s elements.
                let callee = *callee;
                let args = args.clone();
                if is_self_derived_op(
                    body,
                    callee,
                    &self.tainted,
                    tt,
                    self.analyzer.element_accessors,
                ) {
                    compiler_trace!(
                        "demote",
                        "verify reject: indirect call of self-capturing closure"
                    );
                    self.clean = false;
                    return;
                }
                if let Some(ce) = callee.as_expr() {
                    self.visit_expr(body, ce);
                    if !self.clean {
                        return;
                    }
                }
                for a in args {
                    let Some(ae) = a.as_expr() else { continue };
                    self.visit_call_arg(body, ae);
                    if !self.clean {
                        compiler_trace!(
                            "demote",
                            "verify reject: self-derived arg to indirect call"
                        );
                        return;
                    }
                }
            }
            // Every other shape — operators, casts, aggregates, control flow,
            // and the patterns reached through it — recurses via the canonical
            // walk, which descends into match-arm / destructure-pattern
            // `ConstantValue` sub-expressions.
            _ => self.walk_expr(body, id),
        }
    }

    /// A self-derived value handed to an opaque (non-spine-builtin) call may
    /// only flow through a read-only `&`.
    fn visit_call_arg(&mut self, body: &Body, arg: ExprId) {
        if is_read_only_ref(self.analyzer.type_table, body.exprs[arg].type_id) {
            self.visit_expr(body, arg);
            return;
        }
        if is_self_derived(
            body,
            arg,
            &self.tainted,
            self.analyzer.type_table,
            self.analyzer.element_accessors,
        ) {
            self.clean = false;
            return;
        }
        self.visit_expr(body, arg);
    }
}

fn element_accessors(project: &NirPackage) -> IndexSet<FuncId> {
    project
        .functions
        .iter()
        .filter_map(|f| {
            let f = f.borrow();
            let accessor = project.builtin_declarations.element_access(&*f).is_some();
            accessor.then(|| f.id.expect("func_id assigned at lower"))
        })
        .collect()
}

/// Whether a value of `ty` is a `&` nothing can write through: its referent
/// reaches no `&mut`, whether the argument spells the `&` or a local holds it.
fn is_read_only_ref(tt: &TypeTable, ty: TypeId) -> bool {
    matches!(tt.get(ty), ResolvedType::Ref(inner) if !tt.reaches_mut_ref(*inner))
}

/// [`is_self_derived`] for an operand: a promoted constant is never self-derived.
fn is_self_derived_op(
    body: &Body,
    op: Operand,
    tainted: &IndexSet<u32>,
    tt: &TypeTable,
    element_accessors: &IndexSet<FuncId>,
) -> bool {
    op.as_expr()
        .is_some_and(|e| is_self_derived(body, e, tainted, tt, element_accessors))
}

/// True when the expression at `id` produces a value that may alias `self`'s
/// storage — the tracked local itself, a projection of it, an `array_get_value`
/// element read of a tracked spine, or an aggregate / closure that captures
/// any such value.
///
/// A primitive-typed value is excluded: reading `self.used` (an `i32`)
/// produces an independent copy, so passing it around cannot reach `self`.
fn is_self_derived(
    body: &Body,
    id: ExprId,
    tainted: &IndexSet<u32>,
    tt: &TypeTable,
    element_accessors: &IndexSet<FuncId>,
) -> bool {
    if matches!(tt.get(body.exprs[id].type_id), ResolvedType::Primitive(_)) {
        return false;
    }
    match &body.exprs[id].kind {
        ExprKind::Local { index, .. } => tainted.contains(index),
        ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::Index { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary { expr: inner, .. } => {
            is_self_derived_op(body, *inner, tainted, tt, element_accessors)
        }
        ExprKind::Call { func_id, args, .. } => {
            // An element accessor yields an element of the spine, and any
            // callee returning a reference hands back one into what it was given
            // — how a container's `index_ref_mut` reaches an element before
            // `container_sroa` rewrites it to the builtin. Other array
            // builtins (`array_clone`, `array_new`) and every by-value return
            // (`$value_copy$T`) produce fresh storage.
            let hands_back_ref =
                element_accessors.contains(func_id) || tt.is_reference(body.exprs[id].type_id);
            hands_back_ref
                && args
                    .iter()
                    .any(|a| is_self_derived_op(body, a.expr, tainted, tt, element_accessors))
        }
        // An aggregate / closure that embeds a self-derived value carries
        // that aliasing storage. Tainting it lets the mutation checks below
        // (field write, `&mut`, `&mut self` call, indirect call) fire on the
        // aggregate / closure too.
        ExprKind::StructLiteral { fields, .. } => fields
            .iter()
            .any(|f| is_self_derived_op(body, f.value, tainted, tt, element_accessors)),
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => elements
            .iter()
            .any(|e| is_self_derived_op(body, *e, tainted, tt, element_accessors)),
        ExprKind::VariantConstruct { payload, .. } => {
            is_self_derived_op(body, *payload, tainted, tt, element_accessors)
        }
        ExprKind::ClosureToCanonical { functor, .. } => {
            is_self_derived_op(body, *functor, tainted, tt, element_accessors)
        }
        _ => false,
    }
}
