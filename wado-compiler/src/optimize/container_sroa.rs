//! Container SROA — `AoS` → `SoA` for `List<Tuple<…>>` / `List<UserStruct>`
//! locals: one `List<T_k>` per field, so the per-element `struct.new` goes away.
//! Uses are recognized by signature shape ([`ListMethodKind`]), never by method
//! name, and an unclassified method makes the candidate escape. Runs before
//! `inline`, which would expand those calls.
//!
//! TODO(optimizer): nested-container decomposition (`List<List<T>>`), and
//! replacing the shape whitelist with `value_copy_demote`'s element-immutability
//! query so any element-immutable method counts as a SROA-safe use.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

use crate::call_args::CallArgs;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, FuncParts, FuncRef, FunctionRef, NirFunction, NirUnaryOp, StructDecls};
use crate::nir_arena::{
    ArenaCallArg, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;
use crate::pgo::Heat;
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use cranelift_entity::EntityRef;

use super::arena_query::{
    is_pure_operand, operand_read_locals, reachable_blocks, rebound_locals, strip_one_value_copy,
};
use super::gate::{FunctionGate, GatedPass};
use crate::compiler_item::{CompilerItem, SeqField};
use crate::lower::plan::value_copy;
use crate::name::{FqTraitName, LocalMethodName, minted_what};
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::niri::{CtfeBuiltin, build_ctfe_builtin_map};

/// The family of a monomorphized `List<T>` method, `(trait_name, method_name)`,
/// the same for every `T`; `(TypeId, SigKey)` names one instance.
type SigKey = (Option<FqTraitName>, String);

/// A `List<T>` method's signature shape, whatever its name: it decides whether
/// and how a call on a decomposed candidate is rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ListMethodKind {
    /// `fn(&mut List<T>, T)` storing one element (`push`), rewritten to one call
    /// per field on that field of the element.
    ElementWriter,
    /// `fn(&List<T>, i32) -> T` (`index_value`), rewritten to one field's read
    /// under a constant-index `FieldAccess`; a whole-value read escapes.
    IndexReader,
    /// `fn(&mut List<T>, i32, T)` (`index_assign`), rewritten to one call per
    /// field on the shared index.
    IndexWriter,
    /// `fn(i32) -> List<T>` that only builds an empty list ([`builds_empty`]),
    /// rewritten to one call per field on the same capacity.
    Constructor,
    /// `fn(Array<T>) -> List<T>` from a `[e0, …]` literal; only the empty one is
    /// rewritten, to one `with_capacity(0)` per field.
    FromArray,
    /// `fn(&List<T>) -> i32 | bool` reading only the length ([`reads_length_only`]),
    /// rewritten to field 0's: the per-field arrays move in lockstep.
    Query,
}

/// Whether `info` is a method on the compiler's `List`.
fn is_list_method(info: &LocalMethodName, type_table: &TypeTable) -> bool {
    info.receiver()
        .def()
        .is_some_and(|def| type_table.is_compiler_item(def, CompilerItem::List))
}

/// Classify a `List` method into a [`ListMethodKind`] by signature shape, read
/// against the element type its `monomorph_info` names.
fn classify_array_method_sig(func: &NirFunction, type_table: &TypeTable) -> Option<ListMethodKind> {
    // Must be a method (instance or static) on `List`.
    let info = func.method_info.as_ref()?;
    if !is_list_method(info, type_table) {
        return None;
    }
    // Must be a monomorphized instance so we know the concrete element type.
    let mono = func.monomorph_info.as_ref()?;
    if mono.impl_type_args.len() != 1 {
        return None;
    }
    let elem = mono.impl_type_args[0];

    let params: Vec<TypeId> = func.params.iter().map(|p| p.type_id).collect();
    let ret = func.return_type;

    let is_t = |ty: TypeId| ty == elem;
    let is_list_of_t = |ty: TypeId| type_table.as_list(ty).is_some_and(is_t);
    let is_ref_list_of_t =
        |ty: TypeId| matches!(type_table.get(ty), ResolvedType::Ref(inner) if is_list_of_t(*inner));
    let is_mut_ref_list_of_t = |ty: TypeId| matches!(type_table.get(ty), ResolvedType::MutRef(inner) if is_list_of_t(*inner));
    let is_array_of_t = |ty: TypeId| matches!(type_table.get(ty), ResolvedType::BuiltinArray(inner) if is_t(*inner));
    let is_i32 = |ty: TypeId| ty == TypeTable::I32;
    let is_unit = |ty: TypeId| ty == TypeTable::UNIT;
    // Names the impl exactly, the receiver being `List<T>` already: a second
    // `From<Array<T>>` for it would overlap.
    let from = type_table.compiler_items().trait_def(CompilerItem::From);
    let is_from_impl = from.is_some() && info.trait_decl() == from;
    // Length-invariant query return types: i32 (len, capacity) or bool (is_empty).
    let is_query_return = |ty: TypeId| is_i32(ty) || ty == TypeTable::BOOL;

    match params.as_slice() {
        // fn(&List<T>) -> i32 | bool — Query
        [p0] if is_ref_list_of_t(*p0) && is_query_return(ret) => Some(ListMethodKind::Query),
        // fn(i32) -> List<T> — Constructor (static)
        [p0] if is_i32(*p0) && is_list_of_t(ret) => Some(ListMethodKind::Constructor),
        // fn(Array<T>) -> List<T> on `impl From<…> for List<T>` — FromArray
        // (static). The trait is matched, not just the shape: this rewrite
        // drops the call rather than mirroring it per field, so a same-shaped
        // method of another trait would lose whatever it did.
        [p0] if is_array_of_t(*p0) && is_list_of_t(ret) && is_from_impl => {
            Some(ListMethodKind::FromArray)
        }
        // fn(&mut List<T>, T) -> () — ElementWriter
        [p0, p1] if is_mut_ref_list_of_t(*p0) && is_t(*p1) && is_unit(ret) => {
            Some(ListMethodKind::ElementWriter)
        }
        // fn(&List<T>, i32) -> T — IndexReader
        [p0, p1] if is_ref_list_of_t(*p0) && is_i32(*p1) && is_t(ret) => {
            Some(ListMethodKind::IndexReader)
        }
        // fn(&mut List<T>, i32, T) -> () — IndexWriter
        [p0, p1, p2] if is_mut_ref_list_of_t(*p0) && is_i32(*p1) && is_t(*p2) && is_unit(ret) => {
            Some(ListMethodKind::IndexWriter)
        }
        _ => None,
    }
}

/// Lookup: method family `SigKey` → `ListMethodKind`. Built once from the
/// function table and used at every call site to classify the operation.
/// Since classification depends only on signature *shape* (not element type),
/// one entry per family suffices — `List<i32>::push` and `List<i64>::push`
/// share `((None, "push"), ElementWriter)`.
type SigKindIndex = IndexMap<SigKey, ListMethodKind>;

/// Per-callee classification: a `List` method's [`FuncId`](crate::nir::FuncId) →
/// its [`ListMethodKind`]. Lets a call site be classified by its stamped
/// `func_id` instead of reading the call node's `FunctionRef`. Built alongside
/// [`SigKindIndex`]; an entry exists for exactly the functions whose `SigKey`
/// classifies, so `id_kinds.get(call.func_id) == sig_kinds.get(sig_key_of(call))`.
type IdKindIndex = IndexMap<FuncId, ListMethodKind>;

/// The method-signature classification, bundled so it threads as one borrow.
struct MethodSig {
    id_kinds: IdKindIndex,
    /// A `List` method's [`FuncId`](crate::nir::FuncId) → its `SigKey`, so the
    /// rewriter recovers the callee's `(trait, method)` by id (for catalog
    /// retargeting) instead of reading the call node's `FunctionRef`.
    id_sigkeys: IndexMap<FuncId, SigKey>,
    /// Element type `T` and [`ListMethodKind`] → the [`SigKey`] of a
    /// monomorphized `List<T>` method of that kind, for [`field_constructor`].
    kind_index: IndexMap<(TypeId, ListMethodKind), SigKey>,
}

/// Lookup table: (element type `T_k`, (trait, method)) → `FunctionRef` for
/// `List<T_k>::method`. Built once per pass.
type MethodCatalog = IndexMap<(TypeId, SigKey), (FunctionRef, FuncId)>;

/// A local that is a candidate for container SROA.
struct Candidate {
    /// Original local index
    local_index: u32,
    /// Original local name (for generating new local names)
    local_name: String,
    /// Element types of the container (for tuples: the tuple element types;
    /// for structs: the struct field types in declaration order).
    element_types: Vec<TypeId>,
    /// `List<T_k>` for each of `element_types`, interned once the plans are
    /// made; empty before.
    list_types: Vec<TypeId>,
    /// Whether every field is a scalar (carries no identity, needs no value
    /// copy). Only then may a slot copy `v[i] = $value_copy$T(v[j])` be seen
    /// through: the decomposition becomes per-field scalar copies. With an
    /// identity-carrying field the wrapper is load-bearing and must block SROA.
    all_scalar: bool,
    /// How the element is laid out: tuple or user struct. Determines which
    /// literal shape (`TupleLiteral` vs `StructLiteral`) is accepted as a
    /// decomposable source, and is carried into the rewrite for consistent
    /// treatment.
    layout: ElementLayout,
    /// Span of the original let statement
    span: Span,
    init: CandidateInit,
    /// The initializer call's ceiling, which each field's constructor takes.
    init_ceiling: Heat,
}

/// Layout of the per-element container value.
#[derive(Debug, Clone)]
enum ElementLayout {
    /// `List<Tuple<T_0, T_1, ..., T_n>>` — decomposable sources are
    /// `TupleLiteral` (or another decomposable container's `index_value`).
    Tuple,
    /// `List<UserStruct>` — decomposable sources are `StructLiteral` of that
    /// specific struct (or another decomposable container's `index_value`).
    /// The `key` identifies the exact struct type so we reject literals
    /// of a different (even structurally-compatible) struct.
    Struct { key: TypeId },
}

impl ElementLayout {
    /// Whether a struct literal of `ty` builds this layout's element.
    fn is_struct(&self, ty: TypeId) -> bool {
        matches!(self, Self::Struct { key } if ty == *key)
    }
}

/// How the candidate was initialized, and so how each field's list is built.
#[derive(Clone)]
enum CandidateInit {
    /// A `Constructor` call, repeated per field. Its capacity operand is cloned
    /// per field, so it must be side-effect-free.
    Constructor { method: SigKey, capacity: Operand },
    /// The `[]` literal: each field's list is built by a `Constructor` of its
    /// own element type, handed a capacity of zero.
    EmptyLiteral,
}

/// Apply container SROA to all functions in the project.
pub fn scalarize_containers(project: &mut NirPackage, gate: &mut FunctionGate) -> bool {
    // Build the method catalog + signature-kind index once, using an immutable
    // borrow on functions. Both indexes are derived from the same scan.
    let (catalog, mut method_sig) = {
        let type_table = project.type_table.borrow();
        build_method_catalog(project, &type_table)
    };
    if catalog.is_empty() {
        return false;
    }

    let struct_index = StructDecls::new(&project.structs);
    let value_copy_ids = project.value_copy_func_ids();
    let len = project.functions.len();
    let exec = Arc::clone(gate.exec());
    let pending = gate.pending(GatedPass::ContainerSroa, len);
    let functions = &project.functions;
    let holding = {
        // The demotions only unclassify, so a body holding no candidate before
        // them holds none after, and a round whose pending bodies hold none
        // rewrites nothing. They walk the whole program, so only a round that
        // can use them pays for them.
        let type_table = project.type_table.borrow();
        let type_table: &TypeTable = &type_table;
        let holding = exec.filter_map(&pending, |&fid| {
            holds_candidate(
                &functions[fid.index()].borrow(),
                type_table,
                &struct_index,
                &method_sig,
                &value_copy_ids,
            )
            .then_some(fid)
        });
        if holding.is_empty() {
            gate.catch_up(GatedPass::ContainerSroa, len);
            return false;
        }
        let called = called_families(project, &holding, &method_sig);
        demote_unsplittable_families(project, type_table, &mut method_sig, &called, &exec);
        holding
    };

    // What each body holding a candidate decomposes, read off the body. The
    // rewrite mints a `List<T_k>` per field, so those are interned between the
    // two, in store order, leaving the visits nothing to intern.
    let mut plans: IndexMap<FuncId, Vec<Candidate>> = {
        let type_table = project.type_table.borrow();
        let type_table: &TypeTable = &type_table;
        exec.filter_map(&holding, |&fid| {
            let func = functions[fid.index()].borrow();
            let body = func
                .body
                .as_ref()
                .expect("a function holding a candidate has a body");
            let plan = plan_body(
                body,
                type_table,
                &struct_index,
                &method_sig,
                &catalog,
                &value_copy_ids,
            )?;
            Some((fid, plan))
        })
        .into_iter()
        .collect()
    };
    {
        let mut type_table = project.type_table.borrow_mut();
        for c in plans.values_mut().flatten() {
            c.list_types = c
                .element_types
                .iter()
                .map(|&elem_ty| type_table.make_list(elem_ty))
                .collect();
        }
    }

    // Per-function engine session. Mutations route through the engine API; the
    // rule fires once at the body root (whole-function shape). Retargeting some
    // `List<Tuple>::m` calls to per-field `List<F>::m` callees shifts the
    // function's call edges, which only costs propagation precision, not
    // correctness.
    let type_table = project.type_table.borrow();
    let type_table: &TypeTable = &type_table;
    gate.sweep_pending_par(GatedPass::ContainerSroa, &pending, |buffers, fid| {
        let Some(plan) = plans.get(&fid) else {
            return false;
        };
        let mut func = functions[fid.index()].borrow_mut();
        let rule = ContainerSroaRule {
            catalog: &catalog,
            sig: &method_sig,
            plan,
            value_copy_ids: &value_copy_ids,
            applied: Cell::new(false),
        };
        let FuncParts {
            body,
            locals,
            params,
            ..
        } = func.parts();
        let body = body.expect("a planned function has a body");
        let mut engine = Engine::new(body, buffers, locals, params, type_table);
        engine.run(&[&rule])
    })
}

/// Whether `func` has a body holding a candidate. A CM binding (an ABI bridge)
/// never does.
fn holds_candidate(
    func: &NirFunction,
    type_table: &TypeTable,
    struct_index: &StructDecls<'_>,
    sig: &MethodSig,
    value_copy_ids: &IndexSet<FuncId>,
) -> bool {
    func.body
        .as_ref()
        .filter(|_| !func.is_cm_binding)
        .is_some_and(|body| {
            !collect_candidates(body, type_table, struct_index, sig, value_copy_ids).is_empty()
        })
}

/// Standalone-session rule whose single `apply_block` performs the whole-
/// function container SROA at the body root.
pub(super) struct ContainerSroaRule<'a> {
    catalog: &'a MethodCatalog,
    sig: &'a MethodSig,
    /// What this body decomposes: [`plan_body`]'s answer.
    plan: &'a [Candidate],
    /// The `$value_copy$T` helper ids. A slot copy `v[i] = $value_copy$T(v[j])`
    /// of an all-scalar element decomposes to per-field scalar copies, so the
    /// wrapper is seen through during decomposition.
    value_copy_ids: &'a IndexSet<FuncId>,
    /// Whole-function rewrite: only run once per session.
    applied: Cell<bool>,
}

impl Rule for ContainerSroaRule<'_> {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        if engine.parent_of(NodeRef::Block(block)).is_some() {
            return false;
        }
        if self.applied.replace(true) {
            return false;
        }
        scalarize_at_root(engine, self)
    }
}

/// Build a catalog of monomorphized `List<T>::{method}` function references in
/// this project, plus a parallel `SigKindIndex` that classifies each method
/// family into an `ListMethodKind` based on its signature shape.
fn build_method_catalog(
    project: &NirPackage,
    type_table: &TypeTable,
) -> (MethodCatalog, MethodSig) {
    let mut catalog = MethodCatalog::default();
    let mut sig_kinds = SigKindIndex::default();
    let mut id_kinds = IdKindIndex::default();
    let mut id_sigkeys: IndexMap<FuncId, SigKey> = IndexMap::default();
    let mut kind_index: IndexMap<(TypeId, ListMethodKind), SigKey> = IndexMap::default();
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        // Skip dead/extern declarations: a bodyless function's signature types
        // may already be DCE'd, so reading them (element type, sig classify)
        // would dangle. `dce` clears dead bodies in place (Phase 4).
        if func.body.is_none() {
            continue;
        }
        // The rewrite adds calls, so only to a method that declares it may gain
        // them.
        if func.optimizer_callee.is_none() {
            continue;
        }
        // Must be an instance/static method with `method_info`.
        let Some(method_info) = &func.method_info else {
            continue;
        };
        if !is_list_method(method_info, type_table) {
            continue;
        }
        // Must be a monomorphized method (we need the concrete impl type arg).
        let Some(mono) = &func.monomorph_info else {
            continue;
        };
        // Expect exactly one impl type arg (the element type T).
        if mono.impl_type_args.len() != 1 {
            continue;
        }
        let element = mono.impl_type_args[0];
        let sig_key: SigKey = (
            method_info.trait_name.clone(),
            method_info.method_name.clone(),
        );
        let func_ref = FunctionRef::from_resolved(&func, func.module_source.clone());
        let func_id = func.id.expect("func_id assigned at lower");
        id_sigkeys.insert(func_id, sig_key.clone());
        // First-writer wins (there should only be one per (T, sig)).
        catalog
            .entry((element, sig_key.clone()))
            .or_insert((func_ref, func_id));

        // Classify this method by signature shape. A method family (same
        // `SigKey`) has the same shape across all element types, so first-
        // writer-wins is fine here too. The family's kind, once known, is also
        // recorded per `func_id` so call sites classify by id.
        let kind = sig_kinds
            .get(&sig_key)
            .copied()
            .or_else(|| classify_array_method_sig(&func, type_table));
        if let Some(kind) = kind {
            kind_index
                .entry((element, kind))
                .or_insert_with(|| sig_key.clone());
            sig_kinds.entry(sig_key).or_insert(kind);
            id_kinds.insert(func_id, kind);
        }
    }
    let sig = MethodSig {
        id_kinds,
        id_sigkeys,
        kind_index,
    };
    (catalog, sig)
}

/// The families a call in one of `holding`'s bodies reaches: the only ones the
/// plans and the rewrite look up by callee.
fn called_families(project: &NirPackage, holding: &[FuncId], sig: &MethodSig) -> IndexSet<SigKey> {
    let mut called = IndexSet::default();
    for fid in holding {
        let func = project.functions[fid.index()].borrow();
        let body = func
            .body
            .as_ref()
            .expect("a function holding a candidate has a body");
        body.for_each_node_under(NodeRef::Block(body.root()), |n| {
            if let NodeRef::Expr(e) = n
                && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
                && let Some(key) = sig.id_sigkeys.get(func_id)
            {
                called.insert(key.clone());
            }
        });
    }
    called
}

/// Unclassify the method families whose members do more than the per-field
/// rewrite reproduces. The element handlers are judged only among `called`,
/// since judging one walks every body that meets its element type.
fn demote_unsplittable_families(
    project: &NirPackage,
    type_table: &TypeTable,
    sig: &mut MethodSig,
    called: &IndexSet<SigKey>,
    exec: &Executor,
) {
    let ctfe_builtins = build_ctfe_builtin_map(project);
    let builtin_ids = |wanted: CtfeBuiltin| -> IndexSet<FuncId> {
        ctfe_builtins
            .iter()
            .filter_map(|(&id, &b)| (b == wanted).then_some(id))
            .collect()
    };
    let array_len = builtin_ids(CtfeBuiltin::ArrayLen);
    let array_new = builtin_ids(CtfeBuiltin::ArrayNew);
    demote_element_reading_queries(project, type_table, &array_len, sig, exec);
    demote_filling_constructors(project, &array_new, sig, exec);
    let storage_builtins: IndexSet<FuncId> = ctfe_builtins
        .iter()
        .filter_map(|(&id, &b)| is_storage_builtin(b).then_some(id))
        .collect();
    demote_element_inspecting_handlers(project, type_table, &storage_builtins, sig, called, exec);
}

/// The members of `kind` in `sig`, by id.
fn members_of(sig: &MethodSig, kind: ListMethodKind) -> IndexSet<FuncId> {
    sig.id_kinds
        .iter()
        .filter_map(|(&id, &k)| (k == kind).then_some(id))
        .collect()
}

/// Shrink `holding` to the members whose `holds` stays true against what is
/// left of it. `holds` sees `holding` only through the membership query it is
/// handed. A round's checks run on `exec`'s threads: none removes a member
/// before all of them have answered. Each thread hands `holds` one scratch
/// state made by `init`, as [`Executor::map_init`] does.
fn greatest_fixpoint<S>(
    functions: &[FuncRef],
    exec: &Executor,
    holding: &mut IndexSet<FuncId>,
    init: impl Fn() -> S + Sync + Send,
    holds: impl Fn(&mut S, &NirFunction, &dyn Fn(&FuncId) -> bool) -> bool + Sync + Send,
) {
    // A verdict changes only once a member it was answered `true` about
    // leaves, so each round rechecks just the dependents of the last removals.
    let mut dependents: IndexMap<FuncId, Vec<FuncId>> = IndexMap::default();
    let mut pending: Vec<FuncId> = holding.iter().copied().collect();
    while !pending.is_empty() {
        let members: &IndexSet<FuncId> = holding;
        let verdicts = exec.map_init(&pending, &init, |state, id| {
            let relied_on = RefCell::new(Vec::new());
            let is_member = |callee: &FuncId| {
                let member = members.contains(callee);
                if member {
                    relied_on.borrow_mut().push(*callee);
                }
                member
            };
            let holds = holds(state, &functions[id.index()].borrow(), &is_member);
            (holds, relied_on.into_inner())
        });
        let mut failing = Vec::new();
        for (id, (holds, relied_on)) in pending.into_iter().zip(verdicts) {
            if holds {
                for callee in relied_on {
                    dependents.entry(callee).or_default().push(id);
                }
            } else {
                failing.push(id);
            }
        }
        for id in &failing {
            holding.shift_remove(id);
        }
        let next: IndexSet<FuncId> = failing
            .iter()
            .filter_map(|id| dependents.swap_remove(id))
            .flatten()
            .filter(|id| holding.contains(id))
            .collect();
        pending = next.into_iter().collect();
    }
}

/// Unclassify each family of `candidates` with a member outside `holding`: a
/// rewrite retargets a member to its sibling, so the whole family must qualify.
fn demote_families(sig: &mut MethodSig, candidates: &IndexSet<FuncId>, holding: &IndexSet<FuncId>) {
    let demoted: IndexSet<SigKey> = candidates
        .iter()
        .filter(|id| !holding.contains(*id))
        .filter_map(|id| sig.id_sigkeys.get(id).cloned())
        .collect();
    let MethodSig {
        id_kinds,
        id_sigkeys,
        kind_index,
    } = sig;
    id_kinds.retain(|id, _| id_sigkeys.get(id).is_none_or(|s| !demoted.contains(s)));
    kind_index.retain(|_, s| !demoted.contains(s));
}

/// Unclassify every `Constructor`-shaped family one member of which does more
/// than build an empty list: each field's list is built by its own call.
fn demote_filling_constructors(
    project: &NirPackage,
    array_new: &IndexSet<FuncId>,
    sig: &mut MethodSig,
    exec: &Executor,
) {
    let constructors = members_of(sig, ListMethodKind::Constructor);
    let mut empty = constructors.clone();
    greatest_fixpoint(
        &project.functions,
        exec,
        &mut empty,
        || (),
        |(), func, is_empty| builds_empty(func, array_new, is_empty),
    );
    demote_families(sig, &constructors, &empty);
}

/// Whether `func` only returns a fresh empty `List`: a literal whose length is
/// `0` and whose backing array is new, or a call to another such function.
fn builds_empty(
    func: &NirFunction,
    array_new: &IndexSet<FuncId>,
    is_empty: &dyn Fn(&FuncId) -> bool,
) -> bool {
    let Some(body) = func.body.as_ref() else {
        return false;
    };
    let [stmt] = body.blocks[body.root()].stmts.as_slice() else {
        return false;
    };
    let value = match &body.stmts[*stmt].kind {
        StmtKind::Return { value: Some(value) } | StmtKind::Expr(value) => *value,
        _ => return false,
    };
    let Some(e) = value.as_expr() else {
        return false;
    };
    let pure_call = |func_id: &FuncId, args: &[ArenaCallArg], admits: &dyn Fn(&FuncId) -> bool| {
        admits(func_id) && args.iter().all(|a| is_pure_operand(body, a.expr))
    };
    match &body.exprs[e].kind {
        ExprKind::StructLiteral { fields, .. } => fields.iter().all(|f| {
            if f.field_index == SeqField::Len.index() {
                return body.operand_const_int(f.value) == Some(0);
            }
            match f.value.as_expr().map(|v| &body.exprs[v].kind) {
                Some(ExprKind::Call { func_id, args, .. }) => {
                    pure_call(func_id, args, &|id| array_new.contains(id))
                }
                _ => is_pure_operand(body, f.value),
            }
        }),
        ExprKind::Call { func_id, args, .. } => pure_call(func_id, args, is_empty),
        _ => false,
    }
}

/// Whether `builtin` touches an array's elements only by moving them.
fn is_storage_builtin(builtin: CtfeBuiltin) -> bool {
    match builtin {
        CtfeBuiltin::ArrayGet
        | CtfeBuiltin::ArrayLen
        | CtfeBuiltin::ArrayNew
        | CtfeBuiltin::ArraySet
        | CtfeBuiltin::ArrayCopy
        | CtfeBuiltin::ArrayClonePrefix
        | CtfeBuiltin::ArrayRelease
        | CtfeBuiltin::RarityMarker
        | CtfeBuiltin::Select => true,
        CtfeBuiltin::I32AsChar
        | CtfeBuiltin::FloatIsNan
        | CtfeBuiltin::Ieee754Comparison(_)
        | CtfeBuiltin::HeapBase(_)
        | CtfeBuiltin::IsMoved
        | CtfeBuiltin::BitCount(_)
        | CtfeBuiltin::SizeOf(_) => false,
    }
}

/// Unclassify every element-handling family (`ElementWriter`, `IndexReader`,
/// `IndexWriter`) one member of which does more with an element than move it.
// Types single out only an aggregate element (a scalar one is also an index),
// so a scalar member is vouched for by siblings sharing its generic body.
fn demote_element_inspecting_handlers(
    project: &NirPackage,
    type_table: &TypeTable,
    storage_builtins: &IndexSet<FuncId>,
    sig: &mut MethodSig,
    called: &IndexSet<SigKey>,
    exec: &Executor,
) {
    let value_copy_ids = project.value_copy_func_ids();
    let handlers: IndexSet<FuncId> = [
        ListMethodKind::ElementWriter,
        ListMethodKind::IndexReader,
        ListMethodKind::IndexWriter,
    ]
    .into_iter()
    .flat_map(|kind| members_of(sig, kind))
    .filter(|id| called.contains(&sig.id_sigkeys[id]))
    .collect();
    let mut families: IndexMap<SigKey, Vec<FuncId>> = IndexMap::default();
    for id in &handlers {
        families
            .entry(sig.id_sigkeys[id].clone())
            .or_default()
            .push(*id);
    }
    let generic_origin = |id: FuncId| {
        project.functions[id.index()]
            .borrow()
            .monomorph_info
            .as_ref()
            .map(|m| m.generic_name.clone())
    };
    let one_body: Vec<&Vec<FuncId>> = families
        .values()
        .filter(|members| {
            let origin = generic_origin(members[0]);
            members.iter().all(|&id| generic_origin(id) == origin)
        })
        .collect();
    let elements: IndexSet<TypeId> = one_body
        .iter()
        .flat_map(|members| members.iter())
        .map(|&id| element_type_of(project, id))
        .filter(|&element| value_copy::needs_value_copy(element, type_table))
        .collect();
    let seeds = signature_holders(project, type_table, &elements, &value_copy_ids, exec);
    let seeded: Vec<(TypeId, IndexSet<FuncId>)> = elements.iter().copied().zip(seeds).collect();
    let functions = &project.functions;
    let movers = exec.map(&seeded, |(element, seed)| {
        movers_of(
            functions,
            type_table,
            *element,
            seed.clone(),
            storage_builtins,
            &value_copy_ids,
            exec,
        )
    });
    let mut holding: IndexSet<FuncId> = IndexSet::default();
    for members in one_body {
        let moves_only = members.iter().all(|&id| {
            elements
                .get_index_of(&element_type_of(project, id))
                .is_none_or(|k| movers[k].contains(&id))
        });
        if moves_only {
            holding.extend(members.iter().copied());
        }
    }
    demote_families(sig, &handlers, &holding);
}

/// The element type `T` of a catalogued `List<T>` method.
fn element_type_of(project: &NirPackage, id: FuncId) -> TypeId {
    project.functions[id.index()]
        .borrow()
        .monomorph_info
        .as_ref()
        .expect("a catalogued method is monomorphized")
        .impl_type_args[0]
}

/// For each of `elements`, the bodied functions, the `$value_copy$T` helpers
/// aside, whose parameters or return type are, or hold, a value of it.
fn signature_holders(
    project: &NirPackage,
    type_table: &TypeTable,
    elements: &IndexSet<TypeId>,
    value_copy_ids: &IndexSet<FuncId>,
    exec: &Executor,
) -> Vec<IndexSet<FuncId>> {
    if elements.is_empty() {
        return Vec::new();
    }
    let held = || HeldElements {
        type_table,
        elements,
        memo: IndexMap::default(),
    };
    let met = exec.map_init(&project.functions, held, |held, f| {
        let f = f.borrow();
        // A bodyless function's signature types may already be gone.
        f.body.as_ref()?;
        let id = f.id.filter(|id| !value_copy_ids.contains(id))?;
        let met: BTreeSet<usize> = f
            .params
            .iter()
            .map(|p| p.type_id)
            .chain(std::iter::once(f.return_type))
            .flat_map(|t| held.of(t).to_vec())
            .collect();
        Some((id, met))
    });
    let mut holders = vec![IndexSet::default(); elements.len()];
    for (id, met) in met.into_iter().flatten() {
        for k in met {
            holders[k].insert(id);
        }
    }
    holders
}

/// Which of `elements` a type is or holds, by index, memoized: the same few
/// types recur across signatures.
struct HeldElements<'a> {
    type_table: &'a TypeTable,
    elements: &'a IndexSet<TypeId>,
    memo: IndexMap<TypeId, Rc<[usize]>>,
}

impl HeldElements<'_> {
    fn of(&mut self, ty: TypeId) -> Rc<[usize]> {
        if let Some(held) = self.memo.get(&ty) {
            return Rc::clone(held);
        }
        let mut held: BTreeSet<usize> = self.elements.get_index_of(&ty).into_iter().collect();
        for component in type_components(self.type_table, ty) {
            held.extend(self.of(component).iter().copied());
        }
        let held: Rc<[usize]> = held.into_iter().collect();
        self.memo.insert(ty, Rc::clone(&held));
        held
    }
}

/// The bodied functions among `seed`, the functions whose signature meets
/// `element`, that touch its values only by moving them, handing one, or
/// anything holding one, to no function but another such.
fn movers_of(
    functions: &[FuncRef],
    type_table: &TypeTable,
    element: TypeId,
    seed: IndexSet<FuncId>,
    storage_builtins: &IndexSet<FuncId>,
    value_copy_ids: &IndexSet<FuncId>,
    exec: &Executor,
) -> IndexSet<FuncId> {
    // A memo per thread: a role is a pure function of the type.
    let roles = || ElementRoles {
        type_table,
        element,
        memo: RefCell::default(),
    };
    let mut movers = seed;
    greatest_fixpoint(
        functions,
        exec,
        &mut movers,
        roles,
        |roles, func, is_mover| {
            let passes = |callee: &FuncId| {
                is_mover(callee)
                    || storage_builtins.contains(callee)
                    || value_copy_ids.contains(callee)
            };
            moves_elements_only(func, roles, &passes)
        },
    );
    movers
}

/// What a type is to the element type [`movers_of`] asks about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ElementRole {
    Element,
    Holder,
    Unrelated,
}

/// [`ElementRole`] by type, memoized: every operand of every body is asked,
/// and the same few types recur.
struct ElementRoles<'a> {
    type_table: &'a TypeTable,
    element: TypeId,
    memo: RefCell<IndexMap<TypeId, ElementRole>>,
}

impl ElementRoles<'_> {
    fn of(&self, ty: TypeId) -> ElementRole {
        if let Some(&role) = self.memo.borrow().get(&ty) {
            return role;
        }
        let role = if ty == self.element {
            ElementRole::Element
        } else if holds_element(self.type_table, ty, self.element) {
            ElementRole::Holder
        } else {
            ElementRole::Unrelated
        };
        self.memo.borrow_mut().insert(ty, role);
        role
    }
}

/// Whether a value of type `ty` is, or holds, a value of the type `element`.
fn holds_element(type_table: &TypeTable, ty: TypeId, element: TypeId) -> bool {
    ty == element
        || type_components(type_table, ty)
            .into_iter()
            .any(|t| holds_element(type_table, t, element))
}

/// The types a value of `ty` directly holds values of.
fn type_components(type_table: &TypeTable, ty: TypeId) -> Vec<TypeId> {
    match type_table.get(ty) {
        ResolvedType::Ref(inner)
        | ResolvedType::MutRef(inner)
        | ResolvedType::Shared(inner)
        | ResolvedType::BuiltinArray(inner) => vec![*inner],
        ResolvedType::Struct { type_args, .. }
        | ResolvedType::Tuple(type_args)
        | ResolvedType::Variant { type_args, .. }
        | ResolvedType::Resource { type_args, .. } => type_args.clone(),
        ResolvedType::Newtype {
            type_args,
            base_type,
            ..
        } => std::iter::once(*base_type)
            .chain(type_args.iter().copied())
            .collect(),
        ResolvedType::Function {
            params,
            return_type,
            ..
        } => std::iter::once(*return_type)
            .chain(params.iter().copied())
            .collect(),
        ResolvedType::Primitive(_)
        | ResolvedType::Unit
        | ResolvedType::Never
        | ResolvedType::Enum { .. }
        | ResolvedType::TypeParam { .. }
        | ResolvedType::AssocParam { .. }
        | ResolvedType::InferVar(_)
        | ResolvedType::PackVar { .. }
        | ResolvedType::TypePack { .. }
        | ResolvedType::PackElement { .. }
        | ResolvedType::AssocTypeProjection { .. }
        | ResolvedType::Flags { .. }
        | ResolvedType::Unknown
        | ResolvedType::Error => Vec::new(),
    }
}

/// Whether `func` only moves the values of `element` it meets, and hands what
/// holds one to no callee but those `passes` admits.
fn moves_elements_only(
    func: &NirFunction,
    roles: &ElementRoles,
    passes: &dyn Fn(&FuncId) -> bool,
) -> bool {
    let Some(body) = func.body.as_ref() else {
        return false;
    };
    let mut ok = true;
    body.for_each_reachable_node(|node| {
        if !ok {
            return;
        }
        body.for_each_operand(node, |op| {
            let role = roles.of(body.operand_type(op));
            if ok && role != ElementRole::Unrelated {
                ok = accepts_element_operand(body, node, op, role == ElementRole::Element, passes);
            }
        });
    });
    ok
}

/// Whether `node` may be handed `op`, which is an element (`is_element`) or
/// holds one. An element may only be moved; a holder may also be taken apart.
fn accepts_element_operand(
    body: &Body,
    node: NodeRef,
    op: Operand,
    is_element: bool,
    passes: &dyn Fn(&FuncId) -> bool,
) -> bool {
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::Let { .. }
            | StmtKind::Expr(_)
            | StmtKind::Return { .. }
            | StmtKind::Break { .. } => true,
            StmtKind::If { .. }
            | StmtKind::Loop { .. }
            | StmtKind::Continue
            | StmtKind::LabeledBlock { .. }
            | StmtKind::LetDestructure { .. } => false,
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Call { func_id, .. } => passes(func_id),
            ExprKind::Assign { target, .. } => {
                !is_element || matches!(body.exprs[*target].kind, ExprKind::Local { .. })
            }
            ExprKind::Match { expr, .. } => op != *expr,
            ExprKind::FieldAccess { .. } | ExprKind::Index { .. } | ExprKind::Unary { .. } => {
                !is_element
            }
            ExprKind::Dead
            | ExprKind::PackedArray(_)
            | ExprKind::Local { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Cast { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::If { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::VariantConstruct { .. }
            | ExprKind::EnumConstruct { .. }
            | ExprKind::LabeledBlock { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::VariantPayload { .. }
            | ExprKind::Switch { .. } => false,
        },
        NodeRef::Pat(_) | NodeRef::Block(_) => false,
    }
}

/// Unclassify every `Query`-shaped family one member of which reads more than
/// the length: field 0's list answers a query only when the length decides it.
fn demote_element_reading_queries(
    project: &NirPackage,
    type_table: &TypeTable,
    array_len: &IndexSet<FuncId>,
    sig: &mut MethodSig,
    exec: &Executor,
) {
    let queries = members_of(sig, ListMethodKind::Query);
    let array_subjects = project.functions.iter().filter_map(|f| {
        let f = f.borrow();
        // A bodyless function's signature types may already be gone.
        f.body.as_ref()?;
        let first = f.params.first()?;
        let ty = type_table.peel_refs(first.type_id);
        f.id.filter(|_| matches!(type_table.get(ty), ResolvedType::BuiltinArray(_)))
    });
    let mut length_only: IndexSet<FuncId> = queries.iter().copied().chain(array_subjects).collect();
    greatest_fixpoint(
        &project.functions,
        exec,
        &mut length_only,
        || (),
        |(), func, is_length_only| reads_length_only(func, array_len, is_length_only),
    );
    demote_families(sig, &queries, &length_only);
}

/// Whether `func` reads its first parameter only for a length: a `used` field,
/// the length of an array, or through a call to another such function.
fn reads_length_only(
    func: &NirFunction,
    array_len: &IndexSet<FuncId>,
    is_length_only: &dyn Fn(&FuncId) -> bool,
) -> bool {
    let (Some(body), Some(subject)) = (func.body.as_ref(), func.params.first()) else {
        return false;
    };
    LengthOnly {
        body,
        subject: subject.local_index,
        array_len,
        is_length_only,
    }
    .node(NodeRef::Block(body.root()))
}

/// The walk behind [`reads_length_only`].
struct LengthOnly<'a> {
    body: &'a Body,
    subject: u32,
    array_len: &'a IndexSet<FuncId>,
    is_length_only: &'a dyn Fn(&FuncId) -> bool,
}

impl LengthOnly<'_> {
    fn node(&self, n: NodeRef) -> bool {
        if let NodeRef::Expr(e) = n {
            match &self.body.exprs[e].kind {
                ExprKind::Local { index, .. } if *index == self.subject => return false,
                ExprKind::FieldAccess {
                    expr, field_index, ..
                } if self.is_subject(*expr) => return *field_index == SeqField::Len.index(),
                ExprKind::Call { func_id, args, .. }
                    if (self.array_len.contains(func_id) || (self.is_length_only)(func_id))
                        && args
                            .first()
                            .is_some_and(|a| self.is_subject_or_backing(a.expr)) =>
                {
                    return args[1..].iter().all(|a| self.operand(a.expr));
                }
                _ => {}
            }
        }
        let mut ok = true;
        self.body.for_each_operand(n, |op| {
            if let Operand::Value(v) = op {
                ok &= self.value(v);
            }
        });
        self.body.for_each_child(n, |c| {
            if ok {
                ok = self.node(c);
            }
        });
        ok
    }

    fn operand(&self, op: Operand) -> bool {
        match op {
            Operand::Expr(e) => self.node(NodeRef::Expr(e)),
            Operand::Value(v) => self.value(v),
        }
    }

    fn value(&self, v: ValueId) -> bool {
        let values = &self.body.values;
        if !values.value_reads_local(v, self.subject) {
            return true;
        }
        match values.kind(v) {
            ValueKind::FieldAccess {
                receiver,
                field_index,
                ..
            } => {
                *field_index == SeqField::Len.index()
                    && matches!(values.kind(*receiver), ValueKind::Opaque(_))
            }
            ValueKind::Binary { lhs, rhs, .. } => self.value(*lhs) && self.value(*rhs),
            ValueKind::Unary { operand, .. } | ValueKind::Cast { operand, .. } => {
                self.value(*operand)
            }
            ValueKind::Select { cond, then, else_ } => {
                self.value(*cond) && self.value(*then) && self.value(*else_)
            }
            ValueKind::Opaque(_)
            | ValueKind::LoopPhi { .. }
            | ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Const(..) => false,
        }
    }

    fn is_subject(&self, op: Operand) -> bool {
        let Some(e) = op.as_expr() else {
            return false;
        };
        match &self.body.exprs[e].kind {
            ExprKind::Local { index, .. } => *index == self.subject,
            ExprKind::Unary { expr, .. } => self.is_subject(*expr),
            _ => false,
        }
    }

    /// The subject, or a `List`'s backing array reached through it.
    fn is_subject_or_backing(&self, op: Operand) -> bool {
        let Some(e) = op.as_expr() else {
            return false;
        };
        match &self.body.exprs[e].kind {
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => *field_index == SeqField::Backing.index() && self.is_subject(*expr),
            ExprKind::Unary { expr, .. } => self.is_subject_or_backing(*expr),
            _ => self.is_subject(op),
        }
    }
}

/// The candidates container SROA decomposes in `body`, or `None` for none.
fn plan_body(
    body: &Body,
    type_table: &TypeTable,
    struct_index: &StructDecls<'_>,
    sig: &MethodSig,
    catalog: &MethodCatalog,
    value_copy_ids: &IndexSet<FuncId>,
) -> Option<Vec<Candidate>> {
    let candidates = collect_candidates(body, type_table, struct_index, sig, value_copy_ids);
    if candidates.is_empty() {
        return None;
    }

    let safe = compute_safe_set(body, &candidates, sig, catalog, value_copy_ids);
    let safe_candidates: Vec<Candidate> = candidates
        .into_iter()
        .filter(|c| safe.contains(&c.local_index))
        .collect();
    (!safe_candidates.is_empty()).then_some(safe_candidates)
}

/// Whole-function container SROA driven from the engine session root, over
/// the candidates [`plan_body`] found.
fn scalarize_at_root(engine: &mut Engine, rule: &ContainerSroaRule) -> bool {
    let safe_candidates = rule.plan;

    // Allocate parallel `List<T_k>` locals through the engine.
    let mut field_map: IndexMap<(u32, u32), FieldList> = IndexMap::default();
    let mut decomposed: IndexSet<u32> = IndexSet::default();
    for c in safe_candidates {
        assert_eq!(
            c.list_types.len(),
            c.element_types.len(),
            "a planned candidate's list types are interned before the sweep"
        );
        for (k, (&elem_ty, &list_type)) in c.element_types.iter().zip(&c.list_types).enumerate() {
            let what = minted_what("csroa", &c.local_name);
            let local_index = engine.alloc_minted_local(&what, list_type, /* is_mut */ false);
            let name = engine.local_name(local_index);
            field_map.insert(
                (c.local_index, k as u32),
                FieldList {
                    local_index,
                    name,
                    list_type,
                    elem_type: elem_ty,
                },
            );
        }
        decomposed.insert(c.local_index);
    }

    // Build a lookup from local_index → candidate data needed during rewrite.
    let candidate_data: IndexMap<u32, CandidateRewriteInfo> = safe_candidates
        .iter()
        .map(|c| {
            (
                c.local_index,
                CandidateRewriteInfo {
                    element_types: c.element_types.clone(),
                    all_scalar: c.all_scalar,
                    layout: c.layout.clone(),
                    span: c.span,
                    init: c.init.clone(),
                    init_ceiling: c.init_ceiling,
                },
            )
        })
        .collect();

    // Rewrite the body via the engine edit API.
    let ctx = RewriteCtx {
        decomposed: &decomposed,
        field_map: &field_map,
        candidate_data: &candidate_data,
        catalog: rule.catalog,
        sig: rule.sig,
        value_copy_ids: rule.value_copy_ids,
    };
    let root = engine.body.root();
    Rewriter { ctx: &ctx }.rewrite_block(engine, root);

    true
}

/// Data carried from analysis into rewrite for each decomposed candidate.
struct CandidateRewriteInfo {
    element_types: Vec<TypeId>,
    all_scalar: bool,
    layout: ElementLayout,
    span: Span,
    init: CandidateInit,
    init_ceiling: Heat,
}

/// The parallel `List<T_k>` local one decomposed field became.
#[derive(Clone)]
struct FieldList {
    local_index: u32,
    name: String,
    /// `List<T_k>` — the new local's own type.
    list_type: TypeId,
    /// `T_k` — the per-field element type, the catalog's lookup key.
    elem_type: TypeId,
}

struct RewriteCtx<'a> {
    decomposed: &'a IndexSet<u32>,
    field_map: &'a IndexMap<(u32, u32), FieldList>,
    candidate_data: &'a IndexMap<u32, CandidateRewriteInfo>,
    catalog: &'a MethodCatalog,
    sig: &'a MethodSig,
    value_copy_ids: &'a IndexSet<FuncId>,
}

/// Whether the catalog holds, for every per-field element type, the method each
/// observed use and the initializer retarget to; a `Query` needs field 0's only.
fn required_methods_available(
    c: &Candidate,
    used: &IndexSet<(ListMethodKind, FuncId)>,
    sig: &MethodSig,
    catalog: &MethodCatalog,
) -> bool {
    for (fi, &elem_ty) in c.element_types.iter().enumerate() {
        if field_constructor(&c.init, elem_ty, sig)
            .is_none_or(|key| !catalog.contains_key(&(elem_ty, key)))
        {
            return false;
        }
        for &(kind, callee) in used {
            if kind == ListMethodKind::Query && fi != 0 {
                continue;
            }
            let Some(key) = sig_key_of_id(sig, callee) else {
                return false;
            };
            if !catalog.contains_key(&(elem_ty, key)) {
                return false;
            }
        }
    }
    true
}

/// The `Constructor` family that builds the `List<elem_ty>` of one field.
fn field_constructor(init: &CandidateInit, elem: TypeId, sig: &MethodSig) -> Option<SigKey> {
    match init {
        CandidateInit::Constructor { method, .. } => Some(method.clone()),
        CandidateInit::EmptyLiteral => sig
            .kind_index
            .get(&(elem, ListMethodKind::Constructor))
            .cloned(),
    }
}

/// Collect candidate `let` bindings across the whole function body. The escape
/// analysis and rewriter both walk every reachable block, so a `List<Tuple>` /
/// `List<Struct>` local bound inside a nested block (an `if` arm, loop body, or
/// labeled block) is a valid candidate too — locals are function-scoped. The
/// rewrite replaces every `Let` of a candidate with its initializer, so a local
/// another `Let` binds is none.
fn collect_candidates(
    body: &Body,
    type_table: &TypeTable,
    struct_index: &StructDecls<'_>,
    sig: &MethodSig,
    value_copy_ids: &IndexSet<FuncId>,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    let rebound = rebound_locals(body);
    for block in reachable_blocks(body) {
        for s in &body.blocks[block].stmts {
            let StmtKind::Let {
                name,
                local_index,
                type_id,
                value: Some(value),
                ..
            } = &body.stmts[*s].kind
            else {
                continue;
            };
            if rebound.contains(local_index) {
                continue;
            }
            // Type must be List<Tuple<...>> or List<UserStruct>.
            let Some(elem_ty) = type_table.as_list(*type_id) else {
                continue;
            };
            let Some((layout, element_types)) =
                element_layout_of(elem_ty, type_table, struct_index)
            else {
                continue;
            };
            if element_types.is_empty() {
                continue;
            }
            // Initializer must be one of the recognized forms.
            let Some((init, init_ceiling)) =
                recognize_init_operand(body, *value, sig, value_copy_ids)
            else {
                continue;
            };
            let all_scalar = element_types
                .iter()
                .all(|t| !value_copy::needs_value_copy(*t, type_table));
            out.push(Candidate {
                local_index: *local_index,
                local_name: name.clone(),
                element_types,
                list_types: Vec::new(),
                all_scalar,
                layout,
                span: body.stmts[*s].span,
                init,
                init_ceiling,
            });
        }
    }
    out
}

/// Determine the decomposable layout and per-field types for a container element
/// type. Returns `Some((layout, types))` if the element is a tuple or a
/// user-defined struct whose fields are indexed 0..N; `None` otherwise.
fn element_layout_of(
    elem_ty: TypeId,
    type_table: &TypeTable,
    struct_index: &StructDecls<'_>,
) -> Option<(ElementLayout, Vec<TypeId>)> {
    // Tuple element (e.g., `List<[i32, i32]>`).
    if let Some(tuple_elems) = type_table.as_tuple(elem_ty) {
        return Some((ElementLayout::Tuple, tuple_elems));
    }
    // User struct element (e.g., `List<Point>`).
    if let Some(fields) = struct_index.object_fields(elem_ty, type_table) {
        if fields.is_empty() {
            return None;
        }
        let field_types: Vec<TypeId> = fields.into_iter().map(|(_, ty)| ty).collect();
        let layout = ElementLayout::Struct {
            key: type_table
                .heap_object_key(elem_ty)
                .expect("a struct or cell is a heap object"),
        };
        return Some((layout, field_types));
    }
    None
}

fn recognize_init_operand(
    body: &Body,
    op: Operand,
    sig: &MethodSig,
    value_copy_ids: &IndexSet<FuncId>,
) -> Option<(CandidateInit, Heat)> {
    op.as_expr()
        .and_then(|e| recognize_init(body, e, sig, value_copy_ids))
}

/// Peel `$value_copy$T(inner)` wrappers, returning the innermost expression. A
/// value copy of a fresh value (a constructor result) is a no-op.
fn peel_value_copy(body: &Body, e: ExprId, value_copy_ids: &IndexSet<FuncId>) -> ExprId {
    let mut cur = e;
    while let Some(inner) = strip_one_value_copy(body, cur, value_copy_ids) {
        cur = inner;
    }
    cur
}

/// A slot copy's source as the analysis and the rewrite both read it: under
/// its `$value_copy$T` wrappers where the element is all-scalar, since each
/// field is then copied by value and the struct-level clone is redundant. For
/// an identity-carrying field the copy is load-bearing, so it stays, and SROA
/// bails on the candidate.
fn peel_source(
    body: &Body,
    e: ExprId,
    all_scalar: bool,
    value_copy_ids: &IndexSet<FuncId>,
) -> ExprId {
    if all_scalar {
        peel_value_copy(body, e, value_copy_ids)
    } else {
        e
    }
}

/// Recognize the supported initializer form, matched structurally: a
/// `Constructor` call whose capacity argument is side-effect-free (so it can be
/// cloned per field), or a `FromArray` call handed the empty `[]` literal
/// (WEP 2026-08-24). Both are classified by signature; no method name is
/// inspected.
fn recognize_init(
    body: &Body,
    value: ExprId,
    sig: &MethodSig,
    value_copy_ids: &IndexSet<FuncId>,
) -> Option<(CandidateInit, Heat)> {
    // The constructor result is fresh, so a `$value_copy$T` wrapping the whole
    // initializer (inserted for the by-value binding) is a no-op — see through
    // it to reach the call.
    let inner = peel_value_copy(body, value, value_copy_ids);
    let ExprKind::Call {
        func_id,
        args,
        ceiling,
        ..
    } = &body.exprs[inner].kind
    else {
        return None;
    };
    if args.len() != 1 {
        return None;
    }
    let cap = args[0].expr;
    let kind = list_method_kind(*func_id, sig)?;
    if kind == ListMethodKind::FromArray {
        // Only the empty literal qualifies: a non-empty one carries elements
        // this pass would have to decompose per field.
        let empty_literal = matches!(
            cap.as_expr().map(|e| &body.exprs[e].kind),
            Some(ExprKind::ArrayLiteral { elements }) if elements.is_empty()
        );
        return empty_literal.then_some((CandidateInit::EmptyLiteral, *ceiling));
    }
    if kind != ListMethodKind::Constructor {
        return None;
    }
    // A promoted constant is trivially duplicable.
    if !cap.as_expr().is_none_or(|e| is_duplicable_expr(body, e)) {
        return None;
    }
    Some((
        CandidateInit::Constructor {
            method: sig_key_of_id(sig, *func_id)?,
            capacity: cap,
        },
        *ceiling,
    ))
}

/// Look up the `ListMethodKind` of a call target by signature, via the
/// pre-built `SigKindIndex`. Returns `None` for non-method functions, non-List
/// methods, or List methods whose signature didn't match any kind.
fn list_method_kind(func_id: FuncId, sig: &MethodSig) -> Option<ListMethodKind> {
    sig.id_kinds.get(&func_id).copied()
}

/// The callee's `SigKey` by its stamped `func_id` (the rewriter's catalog
/// retarget key), or `None` for a non-`List`-method callee.
fn sig_key_of_id(sig: &MethodSig, func_id: FuncId) -> Option<SigKey> {
    sig.id_sigkeys.get(&func_id).cloned()
}

/// The candidate locals that can be decomposed: whitelist escape analysis, and
/// a catalog entry for every per-field method a candidate's uses need, to a
/// fixpoint, since a candidate that falls out takes out the ones fed from it.
fn compute_safe_set(
    body: &Body,
    candidates: &[Candidate],
    sig: &MethodSig,
    catalog: &MethodCatalog,
    value_copy_ids: &IndexSet<FuncId>,
) -> IndexSet<u32> {
    let shape_of: IndexMap<u32, CandidateShape> = candidates
        .iter()
        .map(|c| {
            (
                c.local_index,
                CandidateShape {
                    arity: c.element_types.len(),
                    layout: c.layout.clone(),
                    all_scalar: c.all_scalar,
                },
            )
        })
        .collect();

    let empty_used: IndexSet<(ListMethodKind, FuncId)> = IndexSet::default();
    let mut safe: IndexSet<u32> = candidates.iter().map(|c| c.local_index).collect();
    loop {
        let mut checker = WhitelistChecker {
            safe: &safe,
            shape_of: &shape_of,
            value_copy_ids,
            sig,
            escaped: IndexSet::default(),
            used_kinds: IndexMap::default(),
        };
        checker.visit(body, NodeRef::Block(body.root()));
        let mut dropped = checker.escaped;
        dropped.extend(
            candidates
                .iter()
                .filter(|c| safe.contains(&c.local_index))
                .filter(|c| {
                    let used = checker.used_kinds.get(&c.local_index);
                    let used = used.unwrap_or(&empty_used);
                    !required_methods_available(c, used, sig, catalog)
                })
                .map(|c| c.local_index),
        );
        if dropped.is_empty() {
            return safe;
        }
        for idx in dropped {
            safe.shift_remove(&idx);
        }
    }
}

/// The per-candidate facts the whitelist walk keys on.
struct CandidateShape {
    /// Number of parallel lists the candidate decomposes to.
    arity: usize,
    layout: ElementLayout,
    /// Whether every field is a scalar; gates the `$value_copy$T` see-through
    /// in [`WhitelistChecker::check_source`].
    all_scalar: bool,
}

struct WhitelistChecker<'a> {
    safe: &'a IndexSet<u32>,
    shape_of: &'a IndexMap<u32, CandidateShape>,
    value_copy_ids: &'a IndexSet<FuncId>,
    sig: &'a MethodSig,
    escaped: IndexSet<u32>,
    /// Per-candidate `(kind, callee)` of every whitelisted use.
    used_kinds: IndexMap<u32, IndexSet<(ListMethodKind, FuncId)>>,
}

impl WhitelistChecker<'_> {
    /// The shape of a `safe` local. Every safe local was collected as a
    /// candidate, so a miss is a bug rather than a case to default through.
    fn shape(&self, idx: u32) -> &CandidateShape {
        self.shape_of
            .get(&idx)
            .unwrap_or_else(|| panic!("safe local {idx} has no candidate shape"))
    }

    fn mark(&mut self, idx: u32) {
        if self.safe.contains(&idx) {
            self.escaped.insert(idx);
        }
    }

    /// Record that a whitelisted call of `kind` to `callee` was observed on
    /// candidate `idx`.
    fn record_use(&mut self, idx: u32, kind: ListMethodKind, callee: FuncId) {
        self.used_kinds
            .entry(idx)
            .or_default()
            .insert((kind, callee));
    }

    /// Default walk: recurse into every id-bearing child. The checker only
    /// overrides expression handling (`visit_expr`); statements, blocks, and
    /// patterns fall to this walk.
    fn visit(&mut self, body: &Body, node: NodeRef) {
        if let NodeRef::Expr(e) = node {
            self.visit_expr(body, e);
            return;
        }
        self.walk(body, node);
    }

    fn walk(&mut self, body: &Body, node: NodeRef) {
        body.for_each_child(node, |c| self.visit(body, c));
    }

    /// Visit an operand for escape analysis. A promoted constant
    /// (`Operand::Value`) references no local, so there is nothing to visit.
    fn visit_operand(&mut self, body: &Body, op: Operand) {
        if let Some(e) = op.as_expr() {
            self.visit_expr(body, e);
        }
    }

    /// Operand form of [`Self::check_source`]: a promoted constant is a scalar,
    /// never a decomposable tuple/struct source, so it is not a valid element
    /// source for a candidate.
    fn check_source_operand(
        &mut self,
        body: &Body,
        op: Operand,
        expected_arity: usize,
        expected_layout: &ElementLayout,
        src_all_scalar: bool,
    ) -> bool {
        match op.as_expr() {
            Some(e) => self.check_source(body, e, expected_arity, expected_layout, src_all_scalar),
            None => false,
        }
    }

    /// Check an expression used as a value-source for `push`/`index_assign`.
    /// `src_all_scalar` says the destination element is all-scalar, which is the
    /// precondition for seeing through a `$value_copy$T` wrapper.
    fn check_source(
        &mut self,
        body: &Body,
        e: ExprId,
        expected_arity: usize,
        expected_layout: &ElementLayout,
        src_all_scalar: bool,
    ) -> bool {
        let e = peel_source(body, e, src_all_scalar, self.value_copy_ids);
        match &body.exprs[e].kind {
            // Direct tuple literal `[e0, e1, ...]` (heap or multi-value form).
            ExprKind::TupleLiteral { elements } => {
                if !matches!(expected_layout, ElementLayout::Tuple) {
                    return false;
                }
                if elements.len() != expected_arity {
                    return false;
                }
                let elements = elements.clone();
                for el in elements {
                    if let Some(e) = el.as_expr() {
                        self.visit_expr(body, e);
                    }
                }
                true
            }
            // Direct struct literal: StructName { field_0: v0, field_1: v1, ... }
            ExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                if !expected_layout.is_struct(*struct_type) {
                    return false;
                }
                if fields.len() != expected_arity {
                    return false;
                }
                // Field indices must cover 0..N exactly once so the rewrite can
                // pull per-field values unambiguously.
                let mut seen = vec![false; expected_arity];
                for f in fields {
                    let k = f.field_index as usize;
                    if k >= expected_arity || seen[k] {
                        return false;
                    }
                    seen[k] = true;
                }
                let field_vals: Vec<Operand> = fields.iter().map(|f| f.value).collect();
                for v in field_vals {
                    if let Some(e) = v.as_expr() {
                        self.visit_expr(body, e);
                    }
                }
                true
            }
            // Element from another candidate: other.IndexReader(j)
            kind if kind.as_method_call().is_some_and(|(_, f, _)| {
                list_method_kind(f, self.sig) == Some(ListMethodKind::IndexReader)
            }) =>
            {
                let Some((receiver, reader, args)) = kind.as_method_call() else {
                    return false;
                };
                if args.len() != 1 {
                    return false;
                }
                let arg0 = args[0].expr;
                let Some(other) = receiver_local(body, receiver) else {
                    // Receiver isn't a bare local — recurse normally.
                    self.visit_expr(body, e);
                    return false;
                };
                // The receiver must be one of our candidates with matching arity.
                if !self.safe.contains(&other) {
                    return false;
                }
                let other_shape = self.shape(other);
                if other_shape.arity != expected_arity {
                    return false;
                }
                // Layouts must match: tuple ↔ tuple, and struct ↔ same struct.
                if !layouts_compatible(expected_layout, &other_shape.layout) {
                    return false;
                }
                // Index expression must be visited as a normal expression.
                if let Some(e) = arg0.as_expr() {
                    self.visit_expr(body, e);
                }
                // Record that `other` is being read via IndexReader so it
                // needs that method monomorphization during rewrite.
                self.record_use(other, ListMethodKind::IndexReader, reader);
                true
            }
            _ => false,
        }
    }

    /// Classify a whitelisted `recv.m(args)` shape on a decomposition candidate.
    fn visit_method_call(
        &mut self,
        body: &Body,
        receiver: Operand,
        func_id: FuncId,
        args: &[ArenaCallArg],
    ) {
        let Some(recv_e) = receiver.as_expr() else {
            return;
        };
        // Args are operands: a promoted constant (`Operand::Value`) is a valid
        // index/source — duplicability and decomposability are judged per arg
        // below, not by requiring every arg be a skeleton expression.
        let arg_ops: Vec<Operand> = args.iter().map(|a| a.expr).collect();
        let kind = list_method_kind(func_id, self.sig);
        if let Some(rec_local) = receiver_local(body, receiver)
            && self.safe.contains(&rec_local)
        {
            match (kind, arg_ops.len()) {
                // v.push-shaped(source)
                (Some(ListMethodKind::ElementWriter), 1) => {
                    let shape = self.shape(rec_local);
                    let (arity, layout, all_scalar) =
                        (shape.arity, shape.layout.clone(), shape.all_scalar);
                    if self.check_source_operand(body, arg_ops[0], arity, &layout, all_scalar) {
                        self.record_use(rec_local, ListMethodKind::ElementWriter, func_id);
                    } else {
                        self.mark(rec_local);
                    }
                    return;
                }
                // v.len() / v.is_empty() / v.capacity() — Query, no arg
                (Some(ListMethodKind::Query), 0) => {
                    self.record_use(rec_local, ListMethodKind::Query, func_id);
                    return;
                }
                // v.index_assign-shaped(i, source)
                (Some(ListMethodKind::IndexWriter), 2) => {
                    let shape = self.shape(rec_local);
                    let (arity, layout, all_scalar) =
                        (shape.arity, shape.layout.clone(), shape.all_scalar);
                    // index argument visited normally
                    self.visit_operand(body, arg_ops[0]);
                    if self.check_source_operand(body, arg_ops[1], arity, &layout, all_scalar) {
                        self.record_use(rec_local, ListMethodKind::IndexWriter, func_id);
                    } else {
                        self.mark(rec_local);
                    }
                    return;
                }
                // Bare v.index_value(i) — safe only when the *enclosing*
                // expression is a `FieldAccess` (handled below). Reaching
                // here directly means the whole struct value escapes.
                (Some(ListMethodKind::IndexReader), 1) => {
                    self.mark(rec_local);
                    self.visit_operand(body, arg_ops[0]);
                    return;
                }
                // Any other method call on a candidate → escape.
                _ => {
                    self.mark(rec_local);
                }
            }
        }
        // Fall through: recurse into receiver and args normally.
        self.visit_expr(body, recv_e);
        for a in arg_ops {
            self.visit_operand(body, a);
        }
    }

    fn visit_expr(&mut self, body: &Body, e: ExprId) {
        // v.method(...) — inspect receiver for whitelisted patterns.
        if let Some((receiver, func_id, args)) = body.exprs[e].kind.as_method_call() {
            self.visit_method_call(body, receiver, func_id, args);
            return;
        }
        match &body.exprs[e].kind {
            // v.IndexReader(i).K — safe read pattern
            ExprKind::FieldAccess { expr: inner, .. } => {
                let inner = *inner;
                let safe_read = if let Some(inner_e) = inner.as_expr()
                    && let Some((receiver, func_id, args)) =
                        body.exprs[inner_e].kind.as_method_call()
                    && list_method_kind(func_id, self.sig) == Some(ListMethodKind::IndexReader)
                    && args.len() == 1
                    && let Some(rec_local) = receiver_local(body, receiver)
                    && self.safe.contains(&rec_local)
                {
                    Some((rec_local, args[0].expr, func_id))
                } else {
                    None
                };
                if let Some((rec_local, idx_arg, reader)) = safe_read {
                    // Safe — just visit the index expression.
                    self.record_use(rec_local, ListMethodKind::IndexReader, reader);
                    if let Some(e) = idx_arg.as_expr() {
                        self.visit_expr(body, e);
                    }
                    return;
                }
                if let Some(inner_e) = inner.as_expr() {
                    self.visit_expr(body, inner_e);
                }
            }
            // Bare Local reference to a candidate → escape.
            ExprKind::Local { index, .. } => {
                self.mark(*index);
            }
            // Address taken on a candidate → escape.
            ExprKind::Unary { op, expr: inner } => {
                let inner = *inner;
                if matches!(op, NirUnaryOp::Ref | NirUnaryOp::MutRef)
                    && let Some(ie) = inner.as_expr()
                    && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
                {
                    self.mark(*index);
                    return;
                }
                if let Some(ie) = inner.as_expr() {
                    self.visit_expr(body, ie);
                }
            }
            _ => self.walk(body, NodeRef::Expr(e)),
        }
    }
}

/// Both layouts must agree: either both tuple of the same arity, or both the
/// same struct type. Arity is enforced separately by the caller.
fn layouts_compatible(a: &ElementLayout, b: &ElementLayout) -> bool {
    match (a, b) {
        (ElementLayout::Tuple, ElementLayout::Tuple) => true,
        (ElementLayout::Struct { key: ka }, ElementLayout::Struct { key: kb }) => ka == kb,
        _ => false,
    }
}

/// If the operand is `Local { index }` — or `Unary::{Ref,MutRef}` wrapping a
/// Local — return the index. A promoted-value operand has no place, so `None`.
fn receiver_local(body: &Body, op: Operand) -> Option<u32> {
    let e = op.as_expr()?;
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } => match inner.as_expr().map(|ie| &body.exprs[ie].kind) {
            Some(ExprKind::Local { index, .. }) => Some(*index),
            _ => None,
        },
        _ => None,
    }
}

/// Drives the in-place rewrite of decomposed container candidates over a
/// function body. `rewrite_block` performs the statement-level expansion
/// (candidate `Let` → N per-field `Let`s, and `push` / `index_assign`
/// expression-statements → N per-field statements); `rewrite_expr` rewrites the
/// remaining whitelisted reads (`len` / `is_empty`, `index_value(i).K`).
struct Rewriter<'a, 'c> {
    ctx: &'c RewriteCtx<'a>,
}

impl Rewriter<'_, '_> {
    /// Replace candidate let-bindings and expression-statement-level
    /// `push` / `index_assign` calls with their per-field versions; recurse
    /// into everything else.
    fn rewrite_block(&self, engine: &mut Engine, block: BlockId) {
        let old_stmts = engine.body.blocks[block].stmts.clone();
        let mut out: Vec<StmtId> = Vec::with_capacity(old_stmts.len());
        for s in old_stmts {
            self.process_stmt(engine, s, &mut out);
        }
        engine.set_block_stmts(block, out);
    }

    /// Route a statement: either emit its per-field expansion or recurse + push as-is.
    fn process_stmt(&self, engine: &mut Engine, s: StmtId, out: &mut Vec<StmtId>) {
        let ctx = self.ctx;
        // Candidate Let: expand in place.
        if let StmtKind::Let { local_index, .. } = &engine.body.stmts[s].kind
            && ctx.decomposed.contains(local_index)
        {
            let local_index = *local_index;
            self.expand_candidate_let(engine, local_index, out);
            return;
        }

        // Candidate push/index_assign as an ExprStmt at the statement level:
        // expand flat (no wrapping block). A whitelisted writer that fails to
        // expand is analysis/rewrite drift — panic rather than leave the removed
        // candidate binding dangling.
        if let StmtKind::Expr(Operand::Expr(expr)) = &engine.body.stmts[s].kind {
            let expr = *expr;
            if self.is_decomposed_writer_call(engine, expr) {
                let span = engine.body.stmts[s].span;
                let expanded = self
                    .try_expand_call_stmt(engine, expr, span)
                    .expect("decomposed-candidate writer call must expand");
                out.extend(expanded);
                return;
            }
        }

        // Otherwise, recurse into the statement (rewriting any nested
        // expressions/blocks) and push it unchanged.
        self.walk_children(engine, NodeRef::Stmt(s));
        out.push(s);
    }

    /// Emit N per-field Let statements for a decomposed candidate.
    fn expand_candidate_let(&self, engine: &mut Engine, local_index: u32, out: &mut Vec<StmtId>) {
        let ctx = self.ctx;
        let info = ctx
            .candidate_data
            .get(&local_index)
            .expect("candidate data must exist for decomposed local");
        let arity = info.element_types.len();
        let span = info.span;
        for k in 0..arity {
            let field = ctx.field_map[&(local_index, k as u32)].clone();
            let cap = match &info.init {
                CandidateInit::Constructor { capacity, .. } => clone_or_dup(engine, *capacity),
                CandidateInit::EmptyLiteral => {
                    engine.const_operand(ValueKind::Int(0, TypeTable::I32), TypeTable::I32)
                }
            };
            let init = build_constructor_call(engine, &field, info, cap, ctx);
            let let_stmt = engine.alloc_stmt(
                StmtKind::Let {
                    name: field.name,
                    local_index: field.local_index,
                    // The per-field list local is allocated `is_mut: false` — the
                    // slots are single-assignment (reassignment goes through
                    // `push` / `index_assign` on the same binding), so the `Let`
                    // must agree.
                    is_mut: false,
                    type_id: field.list_type,
                    value: Some(init.into()),
                    skip_value_copy: false,
                },
                span,
            );
            out.push(let_stmt);
        }
    }

    /// True when `e` is a method call on a decomposed candidate classified as a
    /// writer (`ElementWriter` / `IndexWriter`) — a call the rewrite must expand
    /// (flat at statement level, or into a `Block` at an expression position).
    fn is_decomposed_writer_call(&self, engine: &Engine, e: ExprId) -> bool {
        let Some((receiver, func_id, _)) = engine.body.exprs[e].kind.as_method_call() else {
            return false;
        };
        let Some(rec_local) = receiver_local(engine.body, receiver) else {
            return false;
        };
        self.ctx.decomposed.contains(&rec_local)
            && matches!(
                list_method_kind(func_id, self.ctx.sig),
                Some(ListMethodKind::ElementWriter | ListMethodKind::IndexWriter)
            )
    }

    /// Try to expand an expression-statement into multiple per-field statements.
    /// Returns `Some(stmts)` if the expression was a `push`/`index_assign` call on a
    /// decomposed candidate; `None` otherwise.
    fn try_expand_call_stmt(
        &self,
        engine: &mut Engine,
        expr: ExprId,
        span: Span,
    ) -> Option<Vec<StmtId>> {
        let ctx = self.ctx;
        let ceiling = engine.body.exprs[expr].kind.ceiling();
        let (receiver, func_id, args) = engine.body.exprs[expr].kind.as_method_call()?;
        let arg_ids = args.iter().map(|a| a.expr).collect::<Vec<_>>();
        let rec_local = receiver_local(engine.body, receiver)?;
        if !ctx.decomposed.contains(&rec_local) {
            return None;
        }
        let info = ctx.candidate_data.get(&rec_local)?;
        let arity = info.element_types.len();
        let layout = info.layout.clone();
        let all_scalar = info.all_scalar;

        let kind = list_method_kind(func_id, ctx.sig);
        match (kind, arg_ids.len()) {
            // Case 1: v.ElementWriter(source) — e.g. push
            (Some(ListMethodKind::ElementWriter), 1) => {
                let mut out = Vec::with_capacity(arity);
                let per_field = self.decompose_source(
                    engine,
                    arg_ids[0].as_expr()?,
                    arity,
                    &layout,
                    all_scalar,
                    &mut out,
                )?;
                let sig = sig_key_of_id(ctx.sig, func_id)?;
                let per_field = if self.elements_observe_writes(engine, rec_local, &per_field) {
                    self.spill_elements(engine, rec_local, per_field, span, &mut out)
                } else {
                    per_field
                };
                for (k, elem_expr) in per_field.into_iter().enumerate() {
                    let field = ctx.field_map[&(rec_local, k as u32)].clone();
                    let call = build_element_writer_call(
                        engine, &field, elem_expr, &sig, span, ceiling, ctx,
                    );
                    let st = engine.alloc_stmt(StmtKind::Expr(call.into()), span);
                    out.push(st);
                }
                Some(out)
            }
            // Case 2: v.IndexWriter(i, source) — e.g. index_assign
            (Some(ListMethodKind::IndexWriter), 2) => {
                let idx = arg_ids[0];
                let src = arg_ids[1].as_expr()?;
                let mut out = Vec::with_capacity(arity);
                // Each field's write reads the index again, so one that is not a
                // pure leaf is evaluated once, ahead of the source, as it was.
                let spilled = !is_duplicable_operand(engine.body, idx)
                    || self.source_spills_index(engine.body, src, all_scalar);
                let idx = if spilled {
                    self.spill_index(engine, idx, span, &mut out)
                } else {
                    idx
                };
                let per_field =
                    self.decompose_source(engine, src, arity, &layout, all_scalar, &mut out)?;
                let sig = sig_key_of_id(ctx.sig, func_id)?;
                let (idx, per_field) =
                    if self.elements_observe_writes(engine, rec_local, &per_field) {
                        let idx = if spilled {
                            idx
                        } else {
                            self.spill_index(engine, idx, span, &mut out)
                        };
                        let per_field =
                            self.spill_elements(engine, rec_local, per_field, span, &mut out);
                        (idx, per_field)
                    } else {
                        (idx, per_field)
                    };
                for (k, elem_expr) in per_field.into_iter().enumerate() {
                    let field = ctx.field_map[&(rec_local, k as u32)].clone();
                    let idx_clone = clone_or_dup(engine, idx);
                    let call = build_index_writer_call(
                        engine, &field, idx_clone, elem_expr, &sig, span, ceiling, ctx,
                    );
                    let st = engine.alloc_stmt(StmtKind::Expr(call.into()), span);
                    out.push(st);
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// Whether a per-field write could land before an element that sees it, by
    /// reading the container or by an effect the split reorders past the write.
    fn elements_observe_writes(&self, engine: &Engine, rec_local: u32, elems: &[Operand]) -> bool {
        let fields: IndexSet<u32> = (0..elems.len())
            .map(|k| self.ctx.field_map[&(rec_local, k as u32)].local_index)
            .collect();
        elems.iter().any(|&op| {
            !is_pure_operand(engine.body, op)
                || operand_read_locals(engine.body, op)
                    .iter()
                    .any(|l| fields.contains(l))
        })
    }

    /// Evaluate every element into a temporary, in order, ahead of the writes.
    fn spill_elements(
        &self,
        engine: &mut Engine,
        rec_local: u32,
        elems: Vec<Operand>,
        span: Span,
        out: &mut Vec<StmtId>,
    ) -> Vec<Operand> {
        elems
            .into_iter()
            .enumerate()
            .map(|(k, op)| {
                let ty = self.ctx.field_map[&(rec_local, k as u32)].elem_type;
                spill(engine, op, ty, span, out)
            })
            .collect()
    }

    /// Evaluate an index once into a temporary, rewritten as any expression is,
    /// leaving the original in the call this expansion replaces.
    fn spill_index(
        &self,
        engine: &mut Engine,
        idx: Operand,
        span: Span,
        out: &mut Vec<StmtId>,
    ) -> Operand {
        let idx_type = engine.body.operand_type(idx);
        let idx = clone_or_dup(engine, idx);
        if let Some(e) = idx.as_expr() {
            self.rewrite_expr(engine, e);
        }
        spill(engine, idx, idx_type, span, out)
    }

    /// Whether [`Self::decompose_source`] evaluates `src`'s index into a
    /// temporary, ahead of any index read again per field.
    fn source_spills_index(&self, body: &Body, src: ExprId, src_all_scalar: bool) -> bool {
        let src = peel_source(body, src, src_all_scalar, self.ctx.value_copy_ids);
        body.exprs[src]
            .kind
            .as_method_call()
            .is_some_and(|(_, f, args)| {
                list_method_kind(f, self.ctx.sig) == Some(ListMethodKind::IndexReader)
                    && args.len() == 1
                    && !is_duplicable_operand(body, args[0].expr)
            })
    }

    /// Decompose a source expression into N per-field value operands.
    /// `src_all_scalar` mirrors the analysis-side gate: only then is a
    /// `$value_copy$T` wrapper seen through (the per-field scalar assignments
    /// realize the value copy).
    fn decompose_source(
        &self,
        engine: &mut Engine,
        expr: ExprId,
        expected_arity: usize,
        expected_layout: &ElementLayout,
        src_all_scalar: bool,
        out: &mut Vec<StmtId>,
    ) -> Option<Vec<Operand>> {
        let ctx = self.ctx;
        let expr = peel_source(engine.body, expr, src_all_scalar, ctx.value_copy_ids);
        // Classify the source shape from a read-only inspection first.
        enum Source {
            Tuple(Vec<Operand>),
            Struct(Vec<(u32, Operand)>),
            IndexRead {
                other: u32,
                idx: Operand,
                sig: Box<SigKey>,
                span: Span,
                ceiling: Heat,
            },
        }
        let source = match &engine.body.exprs[expr].kind {
            ExprKind::TupleLiteral { elements } => {
                if !matches!(expected_layout, ElementLayout::Tuple) {
                    return None;
                }
                if elements.len() != expected_arity {
                    return None;
                }
                Source::Tuple(elements.clone())
            }
            ExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                if !expected_layout.is_struct(*struct_type) {
                    return None;
                }
                if fields.len() != expected_arity {
                    return None;
                }
                Source::Struct(fields.iter().map(|f| (f.field_index, f.value)).collect())
            }
            kind if kind.as_method_call().is_some_and(|(_, f, a)| {
                list_method_kind(f, ctx.sig) == Some(ListMethodKind::IndexReader) && a.len() == 1
            }) =>
            {
                let (receiver, func_id, args) = kind.as_method_call()?;
                let other = receiver_local(engine.body, receiver)?;
                if !ctx.decomposed.contains(&other) {
                    return None;
                }
                let other_info = ctx.candidate_data.get(&other)?;
                if other_info.element_types.len() != expected_arity {
                    return None;
                }
                if !layouts_compatible(expected_layout, &other_info.layout) {
                    return None;
                }
                let idx_expr = args[0].expr;
                let sig = sig_key_of_id(ctx.sig, func_id)?;
                Source::IndexRead {
                    other,
                    idx: idx_expr,
                    sig: Box::new(sig),
                    span: engine.body.exprs[expr].span,
                    ceiling: kind.ceiling(),
                }
            }
            _ => return None,
        };

        match source {
            Source::Tuple(elements) => {
                // Each element becomes one per-field value, deep-cloned then
                // rewritten to propagate nested decomposed reads.
                let mut out = Vec::with_capacity(expected_arity);
                for el in elements {
                    let c = clone_or_dup(engine, el);
                    if let Some(e) = c.as_expr() {
                        self.rewrite_expr(engine, e);
                    }
                    out.push(c);
                }
                Some(out)
            }
            Source::Struct(fields) => {
                // Reorder by `field_index` so output position k corresponds to
                // field k. `check_source` verified indices cover 0..N exactly once.
                let mut out: Vec<Option<Operand>> = (0..expected_arity).map(|_| None).collect();
                for (field_index, value) in fields {
                    let k = field_index as usize;
                    if k >= expected_arity {
                        return None;
                    }
                    if out[k].is_some() {
                        return None;
                    }
                    let c = clone_or_dup(engine, value);
                    if let Some(e) = c.as_expr() {
                        self.rewrite_expr(engine, e);
                    }
                    out[k] = Some(c);
                }
                out.into_iter().collect::<Option<Vec<_>>>()
            }
            Source::IndexRead {
                other,
                idx,
                sig,
                span,
                ceiling,
            } => {
                let idx = if is_duplicable_operand(engine.body, idx) {
                    idx
                } else {
                    self.spill_index(engine, idx, span, out)
                };
                let mut fields = Vec::with_capacity(expected_arity);
                for k in 0..expected_arity {
                    let field = ctx.field_map[&(other, k as u32)].clone();
                    let idx_clone = clone_or_dup(engine, idx);
                    let call = build_index_reader_call(
                        engine, &field, idx_clone, &sig, span, ceiling, ctx,
                    );
                    fields.push(Operand::Expr(call));
                }
                Some(fields)
            }
        }
    }

    /// Rewrite an expression in place: `v.len()`/`v.is_empty()` → field-0 call;
    /// `v.index_value(i).K` → `v_K.index_value(i)`; a writer call (`push` /
    /// `index_assign`) at an expression position → a unit-valued `Block` of the
    /// per-field statements. All other expressions recurse.
    fn rewrite_expr(&self, engine: &mut Engine, e: ExprId) {
        let ctx = self.ctx;

        // Writer call (`push` / `index_assign`) reaching an expression position —
        // e.g. a bare `v.push(x)` match-arm / if-branch body (`Operand::Expr`).
        // The whitelist accepts writers at any position; statement-level writers
        // are expanded flat by `process_stmt`, but a nested one must expand here
        // into a unit-valued `Block` of the per-field statements, or the removed
        // candidate binding is left dangling. A whitelisted writer that fails to
        // expand is analysis/rewrite drift — panic rather than miscompile.
        if self.is_decomposed_writer_call(engine, e) {
            let span = engine.body.exprs[e].span;
            let stmts = self
                .try_expand_call_stmt(engine, e, span)
                .expect("decomposed-candidate writer call must expand");
            let block = engine.alloc_block(stmts, span);
            let ty = engine.body.exprs[e].type_id;
            engine.replace_expr_kind(e, ExprKind::plain_block(block, ty, "writer"));
            return;
        }

        // Handle FieldAccess on IndexValue first (read pattern).
        let field_read = if let ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } = &engine.body.exprs[e].kind
        {
            let inner = *inner;
            let field_index = *field_index;
            if let Some(inner_e) = inner.as_expr()
                && let Some((receiver, func_id, args)) =
                    engine.body.exprs[inner_e].kind.as_method_call()
                && list_method_kind(func_id, ctx.sig) == Some(ListMethodKind::IndexReader)
                && args.len() == 1
                && let Some(rec_local) = receiver_local(engine.body, receiver)
                && ctx.decomposed.contains(&rec_local)
            {
                sig_key_of_id(ctx.sig, func_id).map(|sig| {
                    let ceiling = engine.body.exprs[inner_e].kind.ceiling();
                    (rec_local, field_index, args[0].expr, sig, ceiling)
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some((rec_local, field_index, idx_arg, sig, ceiling)) = field_read {
            let info = ctx
                .candidate_data
                .get(&rec_local)
                .expect("decomposed must have candidate data");
            let k = field_index as usize;
            if k < info.element_types.len() {
                let field = ctx.field_map[&(rec_local, k as u32)].clone();
                let idx_clone = clone_or_dup(engine, idx_arg);
                if let Some(ie) = idx_clone.as_expr() {
                    self.rewrite_expr(engine, ie);
                }
                let span = engine.body.exprs[e].span;
                let new_call =
                    build_index_reader_call(engine, &field, idx_clone, &sig, span, ceiling, ctx);
                // Promote `new_call`'s content into `e`, leaving `new_call`
                // a dead `Unit`. Equivalent to the old `body.exprs[e] = node;`
                // but registers the move in the engine's parent map and use
                // index.
                engine.become_expr(e, new_call);
                return;
            }
        }

        // Handle Query calls on decomposed candidates (len/is_empty/capacity).
        let query = if let Some((receiver, func_id, args)) =
            engine.body.exprs[e].kind.as_method_call()
            && let Some(rec_local) = receiver_local(engine.body, receiver)
            && ctx.decomposed.contains(&rec_local)
            && args.is_empty()
            && list_method_kind(func_id, ctx.sig) == Some(ListMethodKind::Query)
        {
            sig_key_of_id(ctx.sig, func_id).map(|sig| (rec_local, sig))
        } else {
            None
        };
        if let Some((rec_local, sig)) = query {
            // Field 0 is representative: every writer keeps the lists in lockstep.
            let field = ctx.field_map[&(rec_local, 0)].clone();
            let (_, new_func_id) = ctx
                .catalog
                .get(&(field.elem_type, sig))
                .cloned()
                .expect("Query monomorphization must exist for decomposed element type");
            let span = engine.body.exprs[e].span;
            let ceiling = engine.body.exprs[e].kind.ceiling();
            let new_receiver = build_receiver(engine, &field, false, span);
            engine.replace_expr_kind(
                e,
                ExprKind::method_call(new_func_id, new_receiver.into(), false, Vec::new())
                    .under(ceiling),
            );
            return;
        }

        // Default: recurse into children.
        self.walk_children(engine, NodeRef::Expr(e));
    }

    /// Default mutating walk: recurse into every id-bearing child, dispatching
    /// blocks back through the statement-restructuring `rewrite_block`.
    fn walk_children(&self, engine: &mut Engine, node: NodeRef) {
        let mut kids = Vec::new();
        engine.body.for_each_child(node, |c| kids.push(c));
        for c in kids {
            match c {
                NodeRef::Block(b) => self.rewrite_block(engine, b),
                NodeRef::Expr(ex) => self.rewrite_expr(engine, ex),
                NodeRef::Stmt(_) | NodeRef::Pat(_) => self.walk_children(engine, c),
            }
        }
    }
}

/// Duplicate an operand for one more per-field use: a skeleton is deep-cloned,
/// a promoted constant is immutable and reused as is.
fn clone_or_dup(engine: &mut Engine, op: Operand) -> Operand {
    match op {
        Operand::Expr(e) => Operand::Expr(engine.clone_expr(e)),
        Operand::Value(_) => op,
    }
}

/// Bind `op` to a fresh temporary in `out` and read it back, unless it is a
/// constant, which reads the same wherever it lands.
fn spill(
    engine: &mut Engine,
    op: Operand,
    type_id: TypeId,
    span: Span,
    out: &mut Vec<StmtId>,
) -> Operand {
    if let Operand::Value(v) = op
        && engine.body.values.kind(v).is_constant()
    {
        return op;
    }
    let (bound, read) = engine.bind_minted("csroa_elem", op, type_id, span);
    out.push(bound);
    Operand::Expr(read)
}

/// The `&v_field` / `&mut v_field` receiver of a per-field call.
fn build_receiver(engine: &mut Engine, field: &FieldList, mut_ref: bool, span: Span) -> ExprId {
    let local = engine.alloc_expr(
        ExprKind::Local {
            index: field.local_index,
            name: field.name.clone(),
        },
        field.list_type,
        span,
    );
    let op = if mut_ref {
        NirUnaryOp::MutRef
    } else {
        NirUnaryOp::Ref
    };
    engine.alloc_expr(
        ExprKind::Unary {
            op,
            expr: local.into(),
        },
        field.list_type,
        span,
    )
}

/// The `func_id` of `List<field.elem_type>`'s method with signature `sig`.
fn field_method(field: &FieldList, sig: &SigKey, ctx: &RewriteCtx) -> FuncId {
    ctx.catalog
        .get(&(field.elem_type, sig.clone()))
        .expect("method entry checked by required_methods_available")
        .1
}

/// Build a `List<T_k>::Constructor(cap)` NIR call — e.g. `with_capacity(cap)`.
fn build_constructor_call(
    engine: &mut Engine,
    field: &FieldList,
    info: &CandidateRewriteInfo,
    cap: Operand,
    ctx: &RewriteCtx,
) -> ExprId {
    let sig = field_constructor(&info.init, field.elem_type, ctx.sig)
        .expect("Constructor checked by required_methods_available");
    let func_id = field_method(field, &sig, ctx);
    engine.alloc_expr(
        ExprKind::call(
            func_id,
            Vec::new(),
            CallArgs::free(vec![ArenaCallArg {
                expr: cap,
                is_mut: false,
            }]),
        )
        .under(info.init_ceiling),
        field.list_type,
        info.span,
    )
}

/// Build `v_field.ElementWriter(value)` — e.g. `v_field.push(value)`.
fn build_element_writer_call(
    engine: &mut Engine,
    field: &FieldList,
    value: Operand,
    sig: &SigKey,
    span: Span,
    ceiling: Heat,
    ctx: &RewriteCtx,
) -> ExprId {
    let func_id = field_method(field, sig, ctx);
    let receiver = build_receiver(engine, field, true, span);
    engine.alloc_expr(
        ExprKind::method_call(
            func_id,
            receiver.into(),
            true,
            vec![ArenaCallArg {
                expr: value,
                is_mut: false,
            }],
        )
        .under(ceiling),
        TypeTable::UNIT,
        span,
    )
}

/// Build `v_field.IndexWriter(index, value)` — e.g. `index_assign(index, value)`.
fn build_index_writer_call(
    engine: &mut Engine,
    field: &FieldList,
    index: Operand,
    value: Operand,
    sig: &SigKey,
    span: Span,
    ceiling: Heat,
    ctx: &RewriteCtx,
) -> ExprId {
    let func_id = field_method(field, sig, ctx);
    let receiver = build_receiver(engine, field, true, span);
    engine.alloc_expr(
        ExprKind::method_call(
            func_id,
            receiver.into(),
            true,
            vec![
                ArenaCallArg {
                    expr: index,
                    is_mut: false,
                },
                ArenaCallArg {
                    expr: value,
                    is_mut: false,
                },
            ],
        )
        .under(ceiling),
        TypeTable::UNIT,
        span,
    )
}

/// Build `v_field.IndexReader(index)` — e.g. `index_value(index)`.
fn build_index_reader_call(
    engine: &mut Engine,
    field: &FieldList,
    index: Operand,
    sig: &SigKey,
    span: Span,
    ceiling: Heat,
    ctx: &RewriteCtx,
) -> ExprId {
    let func_id = field_method(field, sig, ctx);
    let receiver = build_receiver(engine, field, false, span);
    engine.alloc_expr(
        ExprKind::method_call(
            func_id,
            receiver.into(),
            false,
            vec![ArenaCallArg {
                expr: index,
                is_mut: false,
            }],
        )
        .under(ceiling),
        field.elem_type,
        span,
    )
}

/// Returns true if the expression can be safely duplicated (cloned and
/// re-evaluated N times with no observable side effects).
fn is_duplicable_expr(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e].kind {
        ExprKind::Local { .. } | ExprKind::GlobalVarGet { .. } => true,
        ExprKind::Binary { left, right, .. } => {
            is_duplicable_operand(body, *left) && is_duplicable_operand(body, *right)
        }
        ExprKind::Unary { op, expr: inner } => {
            !matches!(op, NirUnaryOp::Ref | NirUnaryOp::MutRef)
                && is_duplicable_operand(body, *inner)
        }
        ExprKind::Cast { expr: inner, .. } => is_duplicable_operand(body, *inner),
        // FieldAccess is only duplicable if its inner is too (most commonly a Local).
        // We deliberately exclude Call / Index / etc. because they
        // may allocate, trap, or have side effects.
        ExprKind::FieldAccess { expr: inner, .. } => is_duplicable_operand(body, *inner),
        _ => false,
    }
}

/// Operand form of [`is_duplicable_expr`]: a promoted constant (`Operand::Value`)
/// is always duplicable.
fn is_duplicable_operand(body: &Body, op: Operand) -> bool {
    op.as_expr().is_none_or(|e| is_duplicable_expr(body, e))
}
