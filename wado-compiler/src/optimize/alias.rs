//! Per-function alias analysis feeding the engine [`ValueGraph`] builder.
//! [`build_alias_info`] shares one body walk across the alias analysis and the
//! mutable-escape scan; [`builder_alias_sets`] finishes its `syntactic_mut` into
//! `mut_escaped`, giving each pass the view it needs to bound heap-write
//! invalidation. TODO(optimizer): plumb the callee's retention in, so a
//! reference flowing into a callee that keeps nothing stops marking its local
//! aliased — today's unconditional mark over-approximates `(&self).field`.
//!
//! [`ValueGraph`]: crate::nir_value_graph

use std::sync::Mutex;

use cranelift_entity::SecondaryMap;

use crate::compiler_item::CompilerItem;
use crate::graph::DisjointSets;
use crate::lower::plan::value_copy::needs_value_copy;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirLocal, NirUnaryOp, StructFieldTypes};
use crate::nir_arena::{
    ArenaCallArg, Body, ExprId, ExprKind, LocalSet, NodeRef, Operand, PatId, PatKind, StmtKind,
};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::builder::AliasSets;
use crate::niri::AliasClasses;
use crate::parallel::{Executor, lock};
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

/// Per-function alias annotations, computed once by [`build_alias_info`]:
/// `aliased` are locals reachable through another handle, and `alias_groups`
/// the union-find over reference-typed `let dst = src` copies. Bounds
/// heap-write invalidation in the [`ValueGraph`].
///
/// [`ValueGraph`]: crate::nir_value_graph
#[derive(Default, Clone, Debug)]
pub struct AliasInfo {
    pub aliased: LocalSet,
    pub alias_groups: AliasGroups,
}

/// The alias equivalence classes, held once per class and indexed by member, so
/// a class of `m` locals costs `O(m)`, not the `O(m^2)` a copy per member costs.
#[derive(Default, Clone, Debug)]
pub struct AliasGroups {
    root_of: IndexMap<u32, u32>,
    members_of: IndexMap<u32, Vec<u32>>,
}

impl AliasGroups {
    pub fn is_empty(&self) -> bool {
        self.root_of.is_empty()
    }

    pub fn to_classes(&self) -> AliasClasses {
        AliasClasses::new(self.root_of.clone(), self.members_of.clone())
    }

    /// The alias class containing `local`, itself included, with the canonical
    /// root a caller sweeping many locals dedupes on.
    pub fn class_of(&self, local: u32) -> Option<(u32, &[u32])> {
        let &root = self.root_of.get(&local)?;
        let members = self.members_of.get(&root)?;
        Some((root, members.as_slice()))
    }
}

/// Apply `f` to every node reachable from the body root, parents before
/// children. Visiting every node and matching on `Stmt` / `Expr` gives the
/// alias collectors the coverage they need.
fn walk_all(body: &Body, node: NodeRef, f: &mut impl FnMut(&Body, NodeRef)) {
    f(body, node);
    body.for_each_child(node, |c| walk_all(body, c, f));
}

/// [`build_alias_info`]'s result: the finished per-function [`AliasInfo`] plus
/// the mutable-escape walk's raw `syntactic_mut` set — [`build_mut_escaped`]'s
/// input, unfinished (no immutable-type filter / alias-group closure applied
/// yet). Two related-but-distinct analyses share one struct because they also
/// share the one body walk that produces them (see [`build_alias_info`]).
pub(super) struct AliasWalkResult {
    pub(super) info: AliasInfo,
    pub(super) syntactic_mut: IndexSet<u32>,
}

/// Compute a body's alias annotations plus the mutable-escape walk's raw
/// `syntactic_mut` set, sharing one traversal across three per-node collectors.
/// `aliased` seeds from the function's stable annotations, which persist across
/// iterations so a pass erasing the syntactic markers cannot make the analysis
/// forget an alias.
pub(super) fn build_alias_info(
    body: &Body,
    locals: &[NirLocal],
    address_taken_locals: &IndexSet<u32>,
    type_table: &TypeTable,
    first_param_types: &FirstParamTypes,
    call_immutability: &CallImmutability,
    // Per-node hook fused into the walk; its returned local is marked aliased.
    mut extra_aliased: impl FnMut(&Body, NodeRef) -> Option<u32>,
) -> AliasWalkResult {
    // Seed dense bitsets sized to the function's local count; local indices
    // are dense (`0..locals.len()`), so membership stays hash-free.
    let mut aliased = LocalSet::with_capacity(locals.len());
    for &idx in address_taken_locals {
        aliased.insert(idx);
    }
    // Reference parameters/locals pointing at the same struct may alias the
    // same heap object (Wado references alias, no borrow checker), so a write
    // through one must invalidate field knowledge of the others. Treat them as
    // a mutual alias group, and mark them `aliased` so a call boundary (opaque
    // mutation through any handle) drops their fields too. Computed from
    // `locals` directly (no body walk needed), so it seeds `edges` before the
    // walk starts.
    let same_pointee_edges = same_pointee_reference_edges(locals, type_table);
    for &(a, b) in &same_pointee_edges {
        aliased.insert(a);
        aliased.insert(b);
    }
    let mut edges = same_pointee_edges;
    let mut syntactic_mut: IndexSet<u32> = IndexSet::default();
    walk_all(body, NodeRef::Block(body.root()), &mut |body, node| {
        collect_aliased_node(body, node, type_table, &mut aliased);
        if let Some(r) = extra_aliased(body, node) {
            aliased.insert(r);
        }
        collect_ref_arg_escapes(
            body,
            node,
            call_immutability,
            &mut aliased,
            &mut syntactic_mut,
        );
        collect_alias_edges_node(body, node, type_table, &mut edges);
        collect_mut_escaped_node(
            body,
            node,
            type_table,
            first_param_types,
            call_immutability,
            &mut syntactic_mut,
        );
    });
    let alias_groups = alias_groups_from_edges(edges);
    AliasWalkResult {
        info: AliasInfo {
            aliased,
            alias_groups,
        },
        syntactic_mut,
    }
}

/// Which locals name one another's storage, for [`crate::niri`]'s frame. Only
/// the copies a body writes: a frame value is an object that body built, and an
/// aggregate storing it or a call taking it disqualifies the local outright.
pub(super) fn alias_classes(body: &Body, type_table: &TypeTable) -> AliasGroups {
    let mut edges = Vec::new();
    walk_all(body, NodeRef::Block(body.root()), &mut |body, node| {
        collect_alias_edges_node(body, node, type_table, &mut edges);
    });
    alias_groups_from_edges(edges)
}

/// The local `node` binds and the value it binds to it: `let dst = value` or
/// `dst = value`. The one reader of the copy shape every alias collector asks
/// about, so they cannot drift apart over which statements count.
pub(super) fn copy_edge(body: &Body, node: NodeRef) -> Option<(u32, Operand)> {
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::Let {
                local_index, value, ..
            } => Some((*local_index, (*value)?)),
            _ => None,
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Assign { target, value } => match &body.exprs[*target].kind {
                ExprKind::Local { index, .. } => Some((*index, *value)),
                _ => None,
            },
            _ => None,
        },
        NodeRef::Block(_) | NodeRef::Pat(_) => None,
    }
}

/// The value a binding stores, and the local it binds when the shape names one.
/// Widens [`copy_edge`] to the shapes that name none: a destructure, and a store
/// into `x.f`.
pub(super) fn bound_value(body: &Body, node: NodeRef) -> Option<(Option<u32>, Operand)> {
    if let Some((dst, value)) = copy_edge(body, node) {
        return Some((Some(dst), value));
    }
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::LetDestructure { value, .. } => Some((None, *value)),
            _ => None,
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Assign { value, .. } => Some((None, *value)),
            _ => None,
        },
        NodeRef::Block(_) | NodeRef::Pat(_) => None,
    }
}

/// A copy of a name that *is* the storage, by the same [`type_creates_alias`]
/// the value graph seeds its own edges from.
fn collect_alias_edges_node(
    body: &Body,
    node: NodeRef,
    type_table: &TypeTable,
    edges: &mut Vec<(u32, u32)>,
) {
    let Some((dst, value)) = copy_edge(body, node) else {
        return;
    };
    let Some(ve) = value.as_expr() else { return };
    let ExprKind::Local { index: src, .. } = &body.exprs[ve].kind else {
        return;
    };
    if type_creates_alias(body.exprs[ve].type_id, type_table) {
        edges.push((dst, *src));
    }
}

/// Per-[`FuncId`] first-parameter type. Lets the mutable-escape scan decide
/// whether a method call takes `&self` (immutable, cannot mutate the receiver)
/// or `&mut self` from the callee's declared signature, without a whole-program
/// mod-ref analysis. Keyed by the callee's id (read off the call node), so no
/// `full_name` is resolved per lookup. Build once per pass over all functions.
pub(super) type FirstParamTypes = SecondaryMap<FuncId, Option<TypeId>>;

pub(super) fn first_param_types(project: &NirPackage) -> FirstParamTypes {
    let mut map = FirstParamTypes::new();
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        if let (Some(id), Some(first_param)) = (func.id, func.params.first()) {
            map[id] = Some(first_param.type_id);
        }
    }
    map
}

/// The [`AliasSets`] the `ValueGraph` builder needs: [`build_alias_info`]'s
/// `aliased`, and the mutable-escape analysis's `mut_escaped`.
///
/// `mut_escaped` ⊆ `aliased` is the subset a call can actually mutate, derived
/// subtractively: a local is dropped only when its type is transitively free of
/// shared mutable state ([`CallImmutability::is_call_immutable`]) *and* it has
/// no syntactic mutable escape ([`collect_mut_escaped_node`]). Field-*write*
/// granularity uses the full `aliased`; only call effects consult `mut_escaped`.
pub(super) fn builder_alias_sets(
    body: &Body,
    locals: &[NirLocal],
    address_taken_locals: &IndexSet<u32>,
    type_table: &TypeTable,
    first_param_types: &FirstParamTypes,
    call_immutability: &CallImmutability,
) -> AliasSets {
    // A mutating method call `recv.m(…)` (`&mut self`) aliases `recv` implicitly:
    // the NIR receiver is a bare `Local` with no `&mut recv` node, so
    // `collect_aliased_node` misses it and the value graph would forward `recv`'s
    // pre-call fields across the call (`x.bump(); x.value` — a miscompile). Mark
    // the receiver root via the `build_alias_info` hook, sharing its walk.
    let mut interior_referenced = IndexSet::default();
    let AliasWalkResult {
        info,
        syntactic_mut,
    } = build_alias_info(
        body,
        locals,
        address_taken_locals,
        type_table,
        first_param_types,
        call_immutability,
        |body, node| {
            if let Some(root) = interior_reference_root(body, node) {
                interior_referenced.insert(root);
            }
            if let NodeRef::Expr(e) = node
                && let ExprKind::Call { args, func_id, .. } = &body.exprs[e].kind
                && let Some(re) = args.receiver().and_then(|a| a.expr.as_expr())
                && method_mutates_receiver(
                    body,
                    re,
                    *func_id,
                    first_param_types,
                    type_table,
                    true,
                    Some(call_immutability),
                )
            {
                storage_root(body, re)
            } else {
                None
            }
        },
    );
    let aliased: IndexSet<u32> = info.aliased.iter().collect();
    let mut_escaped = build_mut_escaped(
        locals,
        &aliased,
        syntactic_mut,
        call_immutability,
        &info.alias_groups,
    );
    AliasSets {
        aliased,
        mut_escaped,
        interior_referenced,
    }
}

/// The local a reference to a projection roots at: `b` for `&mut b.slot`, and
/// none for `&b`, which an alias group pairs with its holder by type.
fn interior_reference_root(body: &Body, node: NodeRef) -> Option<u32> {
    let NodeRef::Expr(e) = node else {
        return None;
    };
    let ExprKind::Unary {
        op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
        expr: inner,
    } = &body.exprs[e].kind
    else {
        return None;
    };
    let inner = inner.as_expr()?;
    if matches!(body.exprs[inner].kind, ExprKind::Local { .. }) {
        return None;
    }
    storage_root(body, inner)
}

/// Compute `mut_escaped` subtractively from `aliased`: keep every local that is
/// not provably call-immutable or that has a syntactic mutable escape, then
/// close over `alias_groups` so mutating one member of a group clobbers the
/// whole group's fields. `syntactic_mut` is [`build_alias_info`]'s walk output.
fn build_mut_escaped(
    locals: &[NirLocal],
    aliased: &IndexSet<u32>,
    syntactic_mut: IndexSet<u32>,
    call_immutability: &CallImmutability,
    alias_groups: &AliasGroups,
) -> IndexSet<u32> {
    let local_type = |idx: u32| locals.get(idx as usize).map(|l| l.type_id);
    // Keep a local in `mut_escaped` unless it is provably immutable across
    // calls — no syntactic mutable escape AND a transitively-immutable type.
    let mut esc: IndexSet<u32> = aliased
        .iter()
        .copied()
        .filter(|&v| {
            syntactic_mut.contains(&v)
                || local_type(v).is_none_or(|t| !call_immutability.is_call_immutable(t))
        })
        .collect();
    // Close over the reference alias groups: if any group member is mutably
    // escaped, every member's pointee may be mutated through it. Nearly every
    // member seeds its own class, so closing per seed would be `O(m^2)`.
    if !alias_groups.is_empty() {
        let seed: Vec<u32> = esc.iter().copied().collect();
        let mut closed: IndexSet<u32> = IndexSet::default();
        for v in seed {
            let Some((root, members)) = alias_groups.class_of(v) else {
                continue;
            };
            if !closed.insert(root) {
                continue;
            }
            for &member in members {
                esc.insert(member);
            }
        }
    }
    esc
}

/// Memoised "a callee receiving this by value or immutable reference cannot
/// mutate it" predicate. A value is mutable through a call only if it carries
/// shared mutable state — a `&mut T`, a `List`, a raw array, a
/// resource handle, or an opaque shape. Anything else is deep-copied on
/// pass-by-value, so no callee reaches the fields the `ValueGraph` forwards.
pub(super) struct CallImmutability<'a> {
    type_table: &'a TypeTable,
    struct_fields: StructFieldTypes,
    /// Filled by whichever visit asks first; a verdict depends only on the
    /// type, so the order changes nothing.
    memo: Mutex<IndexMap<TypeId, bool>>,
    /// [`Self::reaches_writable`]'s answers, kept as [`Self::memo`] is.
    writable_memo: Mutex<IndexMap<TypeId, bool>>,
    /// Per-[`FuncId`]: the function's body provably writes through its receiver
    /// (param 0). Sharper than the receiver's type: a `&mut self` method whose
    /// body writes nothing through it leaves the receiver alone. Computed by
    /// fixpoint.
    receiver_mutating: SecondaryMap<FuncId, bool>,
    /// Per-[`FuncId`]: the function has a body (so a not-mutating verdict is
    /// *proven*, not unknown). A callee that does not resolve here (extern /
    /// builtin / unstamped) stays conservatively mutating.
    has_body: SecondaryMap<FuncId, bool>,
    /// Callees that write no tracked slot whatever their arguments; the set
    /// [`NirPackage::pure_builtin_callee_ids`] defines.
    effect_free: IndexSet<FuncId>,
}

impl<'a> CallImmutability<'a> {
    pub(super) fn new(
        project: &NirPackage,
        type_table: &'a TypeTable,
        first_param_types: &FirstParamTypes,
        exec: &Executor,
    ) -> Self {
        let struct_fields = StructFieldTypes::new(&project.structs);
        let (receiver_mutating, has_body) =
            compute_receiver_mutating(project, type_table, first_param_types, exec);
        Self {
            type_table,
            struct_fields,
            memo: Mutex::default(),
            writable_memo: Mutex::default(),
            receiver_mutating,
            has_body,
            effect_free: project.pure_builtin_callee_ids(),
        }
    }

    /// Whether the callee `func_id` writes through its receiver. `None` for a
    /// callee with no body (extern / builtin) — the caller falls back to its
    /// conservative default.
    pub(super) fn method_writes_receiver(&self, func_id: FuncId) -> Option<bool> {
        self.has_body[func_id].then(|| self.receiver_mutating[func_id])
    }

    pub(super) fn effect_free(&self) -> &IndexSet<FuncId> {
        &self.effect_free
    }

    pub(super) fn is_call_immutable(&self, type_id: TypeId) -> bool {
        self.walk(type_id, &mut TypeWalk::new())
    }

    fn walk(&self, type_id: TypeId, w: &mut TypeWalk) -> bool {
        // A struct can only reach itself through a `List` or reference field
        // (value types cannot be infinite-sized), all of which return
        // `false` before recursing, so a cycle implies an immutable shape.
        w.visit(&self.memo, type_id, true, |w| {
            match self.type_table.get(type_id) {
                ResolvedType::Primitive(_)
                | ResolvedType::Unit
                | ResolvedType::Never
                | ResolvedType::Enum { .. }
                | ResolvedType::Flags { .. } => true,
                // A callee writes nothing through `&T` itself, but may through a
                // `&mut` it reaches. The pointee being mutated through a
                // *different* handle is the alias-group closure's concern, not
                // this type-shape check.
                ResolvedType::Ref(_) => !self.reaches_writable(type_id),
                ResolvedType::Newtype { base_type, .. } => self.walk(*base_type, w),
                _ if self.type_table.struct_parts(type_id).is_some() => {
                    !is_list(type_id, self.type_table)
                        && self
                            .struct_fields
                            .of_type(type_id, self.type_table)
                            // Unknown layout (not in the registry) — conservative.
                            .is_some_and(|fields| fields.iter().all(|&f| self.walk(f, w)))
                }
                // `&mut T`, raw arrays, resources, variants, generics, type params,
                // and unknowns may all carry shared mutable state — conservative.
                _ => false,
            }
        })
    }

    /// Whether a holder of a `type_id` can write through it to storage the
    /// caller shares: it is or holds a `&mut`, which a closure's `fn mut` call
    /// writes its captures through. A `&` grants no write of its own, but a
    /// `&mut` copied out from behind one still writes. Nor does a `List` it can
    /// only read grant a write. Read off the fields the package's structs
    /// register, which a closure's do and the type table's do not.
    ///
    /// A reachability question, so one query visits each type once. A `false`
    /// covers every type the query reached, all of whose types it reached too.
    pub(super) fn reaches_writable(&self, type_id: TypeId) -> bool {
        let mut reached = IndexSet::default();
        let writable = self.reaches_writable_in(type_id, &mut reached);
        let mut memo = lock(&self.writable_memo);
        if writable {
            memo.insert(type_id, true);
        } else {
            memo.extend(reached.into_iter().map(|t| (t, false)));
        }
        writable
    }

    fn reaches_writable_in(&self, type_id: TypeId, reached: &mut IndexSet<TypeId>) -> bool {
        if let Some(&cached) = lock(&self.writable_memo).get(&type_id) {
            return cached;
        }
        // A type reached before answers where it was first reached.
        if !reached.insert(type_id) {
            return false;
        }
        let tt = self.type_table;
        match tt.get(type_id) {
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. } => false,
            ResolvedType::MutRef(_) => true,
            ResolvedType::Ref(inner) => self.reaches_writable_in(*inner, reached),
            ResolvedType::Newtype { base_type, .. } => {
                self.reaches_writable_in(*base_type, reached)
            }
            _ if let Some(elem) = tt.list_element(type_id) => {
                self.reaches_writable_in(elem, reached)
            }
            _ if tt.struct_parts(type_id).is_some() => self
                .struct_fields
                .of_type(type_id, tt)
                // Unknown layout (not in the registry) — conservative.
                .is_none_or(|fields| fields.iter().any(|&f| self.reaches_writable_in(f, reached))),
            // Raw arrays, resources, functions, variants, generics, type
            // params and unknowns may all carry shared mutable state.
            _ => true,
        }
    }
}

/// The stack of a memoized walk over the type graph, which assumes an answer
/// for a type it reaches again while still walking it.
struct TypeWalk {
    stack: Vec<TypeId>,
    /// The shallowest stack slot an assumption was made for, `usize::MAX` for
    /// none: an answer that leaned on it is provisional until that slot pops.
    leaned_on: usize,
}

impl TypeWalk {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            leaned_on: usize::MAX,
        }
    }

    /// `step`'s answer for `type_id`, memoized wherever it is final: a type
    /// graph is a DAG wherever it is not a cycle, so an unmemoized walk is
    /// exponential in its depth. Each step is monotone in the answers it
    /// reads, so one that differs from `assumed` holds whatever the
    /// assumptions it read.
    fn visit(
        &mut self,
        memo: &Mutex<IndexMap<TypeId, bool>>,
        type_id: TypeId,
        assumed: bool,
        step: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        if let Some(&cached) = lock(memo).get(&type_id) {
            return cached;
        }
        if let Some(depth) = self.stack.iter().position(|&t| t == type_id) {
            self.leaned_on = self.leaned_on.min(depth);
            return assumed;
        }
        let depth = self.stack.len();
        self.stack.push(type_id);
        let result = step(self);
        self.stack.pop();
        if self.leaned_on == depth {
            self.leaned_on = usize::MAX;
        }
        if result != assumed || self.leaned_on == usize::MAX {
            lock(memo).insert(type_id, result);
        }
        result
    }
}

use super::arena_query::{holds_reference, storage_root};

/// The per-call verdicts the value-graph builder reads, from one walk. `pure`
/// implies `receiver_immutable`.
pub(super) struct CallVerdicts {
    /// Calls that mutate no caller local: no `mut` argument, every by-value
    /// argument call-immutable. An unknown callee stays impure for a receiver.
    pub pure: IndexSet<ExprId>,
    /// Calls whose callee cannot write through the receiver, whatever the other
    /// arguments do.
    pub receiver_immutable: IndexSet<ExprId>,
}

/// Classify every call in `body`. See [`CallVerdicts`].
pub(super) fn call_verdicts(
    body: &Body,
    type_table: &TypeTable,
    first_param_types: &FirstParamTypes,
    call_immutability: &CallImmutability,
) -> CallVerdicts {
    let arg_safe = |arg: &ArenaCallArg| -> bool {
        if arg.is_mut {
            return false;
        }
        let handed_mut = arg.expr.as_expr().is_some_and(|ae| {
            matches!(
                &body.exprs[ae].kind,
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef | NirUnaryOp::Deref,
                    ..
                }
            )
        });
        !handed_mut && call_immutability.is_call_immutable(body.operand_type(arg.expr))
    };
    // Walk reachable nodes only: `body.exprs` also holds orphaned nodes left by
    // earlier promotion, whose stale `type_id`s are no longer in the table.
    let mut out = CallVerdicts {
        pure: IndexSet::default(),
        receiver_immutable: IndexSet::default(),
    };
    walk_all(body, NodeRef::Block(body.root()), &mut |body, node| {
        let NodeRef::Expr(e) = node else {
            return;
        };
        let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
            return;
        };
        // An effect-free callee is pure whatever it is handed: it writes no slot
        // the caller can read afterwards, by construction or by never returning.
        if call_immutability.effect_free.contains(func_id) {
            out.receiver_immutable.insert(e);
            out.pure.insert(e);
            return;
        }
        // A receiver is judged by the callee's declared `self` mode, which
        // stays conservative for a callee absent from `first_param_types`;
        // `arg_safe` alone would clear an unknown one. The receiver-write
        // summary counts writes to the receiver's own storage, not through a
        // `&mut` it holds, as a closure's call writes its captures: a
        // receiver whose value reaches one is never cleared. A by-value `self`
        // is an argument like any other, a `List` it holds shared with the
        // caller.
        let (receiver, rest) = args.split();
        let by_value_self =
            first_param_types[*func_id].is_some_and(|tp| !type_table.is_reference(tp));
        let receiver_safe = receiver.is_none_or(|r| {
            r.expr.as_expr().is_some_and(|re| {
                let receiver_type = body.exprs[re].type_id;
                !call_immutability.reaches_writable(type_table.peel_refs(receiver_type))
                    && (!by_value_self || arg_safe(r))
                    && !method_mutates_receiver(
                        body,
                        re,
                        *func_id,
                        first_param_types,
                        type_table,
                        true,
                        Some(call_immutability),
                    )
            })
        });
        if receiver_safe {
            out.receiver_immutable.insert(e);
            if rest.iter().all(&arg_safe) {
                out.pure.insert(e);
            }
        }
    });
    out
}

/// Whether a `recv.m(...)` call may mutate its receiver's pointee: the receiver
/// expression is itself a `&mut`, or the callee's declared first param is
/// `&mut self`. `conservative_on_unknown` decides a callee absent from
/// `first_param_types` — `alias`'s mutable-escape scan passes `true` (assume it
/// mutates), while `copy_prop`'s copy-propagation guard passes `false` (it has
/// its own receiver-type guards). Shared so the two analyses agree on the
/// known-callee verdict.
pub(super) fn method_mutates_receiver(
    body: &Body,
    receiver: ExprId,
    func_id: FuncId,
    first_param_types: &FirstParamTypes,
    type_table: &TypeTable,
    conservative_on_unknown: bool,
    call_immutability: Option<&CallImmutability>,
) -> bool {
    let receiver_is_mut_ref = type_table.is_mut_ref(body.exprs[receiver].type_id);
    // The body-derived verdict is sharper than the receiver type: a method that
    // writes through its receiver mutates it, one that does not is proven safe.
    // A bodyless callee (`None` verdict) falls back to its `&mut` parameter or
    // the conservative default. `call_immutability` is `None` for the
    // copy-propagation caller, which keeps its own type-based receiver guard.
    let callee_mutates = match call_immutability.and_then(|ci| ci.method_writes_receiver(func_id)) {
        Some(writes) => writes,
        None => match first_param_types[func_id] {
            Some(tp) => type_table.is_mut_ref(tp),
            None => conservative_on_unknown,
        },
    };
    receiver_is_mut_ref || callee_mutates
}

/// Fixpoint over the call graph: the set of methods whose body provably writes
/// through their receiver (param 0), plus the set of methods that have a body
/// at all. A method writes through its receiver when the body assigns into a
/// projection of param 0 (`self.f = …`, `*self = …`, `self[i] = …`), takes a
/// `&mut` of such a place, passes one as a `mut` call argument, or calls a
/// receiver-mutating method on such a place. The last clause is the fixpoint:
/// `outer(&self) { self.inner() }` mutates its receiver iff `inner` does, so we
/// iterate until the set stops growing. Conservative on every bodyless callee.
fn compute_receiver_mutating(
    project: &NirPackage,
    type_table: &TypeTable,
    first_param_types: &FirstParamTypes,
    exec: &Executor,
) -> (SecondaryMap<FuncId, bool>, SecondaryMap<FuncId, bool>) {
    let mut has_body: SecondaryMap<FuncId, bool> = SecondaryMap::new();
    let mut p0_of: SecondaryMap<FuncId, Option<u32>> = SecondaryMap::new();
    for func_rc in &project.functions {
        let f = func_rc.borrow();
        let Some(id) = f.id else { continue };
        if f.body.is_some()
            && let Some(p0) = f.params.first()
        {
            has_body[id] = true;
            // A caller-visible receiver write needs a writable declaration:
            // a by-value `self` writes the callee's own copy, so it neither
            // counts as mutating nor propagates through the fixpoint
            // (`outer(&mut self) { self.helper() }` with a by-value helper
            // leaves outer's receiver untouched).
            p0_of[id] = p0.writes_caller(type_table).then_some(p0.local_index);
        }
    }
    // Walk each body once to extract a fixpoint-invariant summary: whether it
    // writes through its receiver directly, and the bodied callees it invokes on
    // a self projection (the only verdicts that vary as `mutating` grows). The
    // fixpoint then iterates these summaries with cheap integer lookups instead
    // of re-walking every body each round.
    struct Summary {
        id: FuncId,
        direct: bool,
        pending: Vec<FuncId>,
    }
    let summaries: Vec<Summary> = exec.filter_map(&project.functions, |func_rc| {
        let f = func_rc.borrow();
        let id = f.id?;
        let (Some(body), Some(p0)) = (f.body.as_ref(), p0_of[id]) else {
            return None;
        };
        let (direct, pending) =
            summarize_receiver_writes(body, p0, &has_body, first_param_types, type_table);
        Some(Summary {
            id,
            direct,
            pending,
        })
    });
    let mut mutating: SecondaryMap<FuncId, bool> = SecondaryMap::new();
    for s in &summaries {
        if s.direct {
            mutating[s.id] = true;
        }
    }
    loop {
        let mut changed = false;
        for s in &summaries {
            if mutating[s.id] {
                continue;
            }
            if s.pending.iter().any(|&c| mutating[c]) {
                mutating[s.id] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (mutating, has_body)
}

/// Whether `e`'s storage roots at self (`p0`) or an already-known
/// self-derived local. `storage_root` sees through field, index,
/// variant-payload, reference, deref, and cast projections.
fn roots_self(body: &Body, self_derived: &IndexSet<u32>, e: ExprId, p0: u32) -> bool {
    storage_root(body, e).is_some_and(|r| r == p0 || self_derived.contains(&r))
}

/// Collect the locals a pattern binds into `set`, flagging `changed` when the
/// set grows. Used to fixpoint self-derived locals through match arms.
fn collect_pattern_locals(body: &Body, pat: PatId, set: &mut IndexSet<u32>, changed: &mut bool) {
    match &body.pats[pat].kind {
        PatKind::Binding { local_index, .. } => {
            if set.insert(*local_index) {
                *changed = true;
            }
        }
        PatKind::Tuple(subs, _) | PatKind::Or(subs) => {
            for &s in subs {
                collect_pattern_locals(body, s, set, changed);
            }
        }
        PatKind::Variant { bindings, .. } => {
            for &s in bindings {
                collect_pattern_locals(body, s, set, changed);
            }
        }
        PatKind::Struct { fields, .. } => {
            for f in fields {
                collect_pattern_locals(body, f.pattern, set, changed);
            }
        }
        PatKind::Wildcard
        | PatKind::Literal(_)
        | PatKind::Enum { .. }
        | PatKind::ConstantValue { .. }
        | PatKind::Range { .. } => {}
    }
}

/// Locals whose storage aliases a projection of self (`p0`) through a cell the
/// syntactic self-write scan misses: lowering turns `&`/`&mut self.<proj>` of a
/// cell target into a cell holding `self.<proj>`, which is then bound and
/// matched. A least fixpoint over the bindings that hand out such an alias
/// (a projection of a known self alias, a cell literal wrapping one, or a
/// match binding of a self-alias scrutinee). Only a later *mutation* of these
/// counts as a write, so an immutable `&self.field` boxed and read is not
/// flagged.
fn self_derived_locals(body: &Body, p0: u32, type_table: &TypeTable) -> IndexSet<u32> {
    /// A binding value that hands out an alias of self's storage.
    fn value_aliases_self(
        body: &Body,
        set: &IndexSet<u32>,
        value: ExprId,
        p0: u32,
        type_table: &TypeTable,
    ) -> bool {
        if roots_self(body, set, value, p0) {
            return true;
        }
        if let ExprKind::StructLiteral {
            struct_type,
            fields,
            ..
        } = &body.exprs[value].kind
        {
            return type_table.cell_payload(*struct_type).is_some()
                && fields.iter().any(|f| {
                    f.value
                        .as_expr()
                        .is_some_and(|fe| roots_self(body, set, fe, p0))
                });
        }
        false
    }
    let mut set: IndexSet<u32> = IndexSet::default();
    loop {
        let mut changed = false;
        walk_all(
            body,
            NodeRef::Block(body.root()),
            &mut |body, node| match node {
                NodeRef::Stmt(s) => {
                    if let StmtKind::Let {
                        local_index,
                        value: Some(value),
                        ..
                    } = &body.stmts[s].kind
                        && !set.contains(local_index)
                        && let Some(ve) = value.as_expr()
                        && value_aliases_self(body, &set, ve, p0, type_table)
                    {
                        set.insert(*local_index);
                        changed = true;
                    }
                }
                NodeRef::Expr(e) => match &body.exprs[e].kind {
                    ExprKind::Assign { target, value } => {
                        if let ExprKind::Local { index, .. } = &body.exprs[*target].kind
                            && !set.contains(index)
                            && let Some(ve) = value.as_expr()
                            && value_aliases_self(body, &set, ve, p0, type_table)
                        {
                            set.insert(*index);
                            changed = true;
                        }
                    }
                    ExprKind::Match { expr: scrut, arms } => {
                        if scrut
                            .as_expr()
                            .is_some_and(|se| roots_self(body, &set, se, p0))
                        {
                            for arm in arms {
                                collect_pattern_locals(body, arm.pattern, &mut set, &mut changed);
                            }
                        }
                    }
                    _ => {}
                },
                NodeRef::Block(_) | NodeRef::Pat(_) => {}
            },
        );
        if !changed {
            break;
        }
    }
    set
}

/// One walk of `body` summarising param-0's receiver writes. `direct` is a
/// fixpoint-invariant write through its projection root — an assignment, a
/// `&mut`, a `mut` argument, or a bodyless callee mutating its receiver — and
/// short-circuits the walk. `pending` collects the bodied callees invoked on a
/// self projection, whose verdicts the fixpoint resolves.
fn summarize_receiver_writes(
    body: &Body,
    p0: u32,
    has_body: &SecondaryMap<FuncId, bool>,
    first_param_types: &FirstParamTypes,
    type_table: &TypeTable,
) -> (bool, Vec<FuncId>) {
    let self_derived = self_derived_locals(body, p0, type_table);
    let projects_p0 = |e: ExprId| -> bool { roots_self(body, &self_derived, e, p0) };
    let mut direct = false;
    let mut pending: Vec<FuncId> = Vec::new();
    walk_all(body, NodeRef::Block(body.root()), &mut |body, node| {
        if direct {
            return;
        }
        let NodeRef::Expr(e) = node else { return };
        match &body.exprs[e].kind {
            // A write to a projection of self: `self.f = …`, `*self = …`.
            ExprKind::Assign { target, .. } if projects_p0(*target) => direct = true,
            // `&mut <self projection>` hands a mutable place out.
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } if inner.as_expr().is_some_and(projects_p0) => direct = true,
            ExprKind::Call { func_id, args, .. } => {
                if let Some(receiver) = args.receiver()
                    && receiver.expr.as_expr().is_some_and(projects_p0)
                {
                    // self-rooted receiver: mutated iff the callee mutates its
                    // own receiver. A bodied callee (stamped id with a body) →
                    // defer to the fixpoint; an unstamped / bodyless callee →
                    // conservative via its declared first-param type.
                    if has_body[*func_id] {
                        pending.push(*func_id);
                    } else {
                        let inner_mut = match first_param_types[*func_id] {
                            Some(tp) => type_table.is_mut_ref(tp),
                            None => true,
                        };
                        if inner_mut {
                            direct = true;
                        }
                    }
                }
                if args
                    .iter()
                    .any(|a| a.is_mut && a.expr.as_expr().is_some_and(projects_p0))
                {
                    direct = true;
                }
            }
            _ => {}
        }
    });
    (direct, pending)
}

/// Flag the root of a call argument that hands the callee shared mutable state
/// by value — a cell, `List`, `&mut T` or resource handle — which it can mutate
/// exactly like a `&mut` place. Keyed on the type, which survives
/// `field_scalarize`.
fn collect_ref_arg_escapes(
    body: &Body,
    node: NodeRef,
    call_immutability: &CallImmutability,
    aliased: &mut LocalSet,
    syntactic_mut: &mut IndexSet<u32>,
) {
    let NodeRef::Expr(e) = node else {
        return;
    };
    match &body.exprs[e].kind {
        ExprKind::Call { args, .. } => {
            // `is_mut` args are already aliased/escaped by the collectors above,
            // and so is a receiver — `collect_mut_escaped_node` judges it by the
            // callee's declared `self` mode instead of by argument type.
            for arg in args.split().1 {
                if arg.is_mut {
                    continue;
                }
                escape_ref_arg(body, arg.expr, call_immutability, aliased, syntactic_mut);
            }
        }
        // Indirect (closure) and CM raw calls carry `Operand` args with no
        // parameter-mutability flag. A `&mut` operand is picked up as its own
        // `MutRef` node by `collect_mut_escaped_node`, but a by-value or `&T`
        // argument of a mutable type still shares heap state with the callee, so
        // it escapes exactly as for a direct call.
        ExprKind::IndirectCall { args, .. } | ExprKind::CmRawCall { args, .. } => {
            for arg in args {
                escape_ref_arg(body, *arg, call_immutability, aliased, syntactic_mut);
            }
        }
        _ => {}
    }
}

/// Mark an argument that carries shared mutable state into a callee: a value or
/// `&T` argument whose type is not call-immutable aliases and syntactically
/// escapes its root local.
fn escape_ref_arg(
    body: &Body,
    arg: Operand,
    call_immutability: &CallImmutability,
    aliased: &mut LocalSet,
    syntactic_mut: &mut IndexSet<u32>,
) {
    let Some(ae) = arg.as_expr() else {
        return;
    };
    // A value / immutable-`&T` argument cannot carry a write back.
    if call_immutability.is_call_immutable(body.exprs[ae].type_id) {
        return;
    }
    if let Some(r) = storage_root(body, ae) {
        aliased.insert(r);
        syntactic_mut.insert(r);
    }
}

fn collect_mut_escaped_node(
    body: &Body,
    node: NodeRef,
    type_table: &TypeTable,
    first_param_types: &FirstParamTypes,
    call_immutability: &CallImmutability,
    out: &mut IndexSet<u32>,
) {
    let NodeRef::Expr(e) = node else {
        return;
    };
    match &body.exprs[e].kind {
        ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr: inner,
        } => {
            // A promoted `Operand::Value` inner has no projection root local.
            if let Some(ie) = inner.as_expr()
                && let Some(r) = storage_root(body, ie)
            {
                out.insert(r);
            }
        }
        ExprKind::Call { func_id, args, .. } => {
            // Unknown callee (builtin / extern not in the project) → assume it
            // may mutate the receiver (`conservative_on_unknown = true`). A
            // promoted-value receiver carries no local root, so it aliases
            // nothing.
            if let Some(receiver) = args.receiver()
                && let Some(re) = receiver.expr.as_expr()
                && method_mutates_receiver(
                    body,
                    re,
                    *func_id,
                    first_param_types,
                    type_table,
                    true,
                    Some(call_immutability),
                )
                && let Some(r) = storage_root(body, re)
            {
                out.insert(r);
            }
            // A `mut` arg is a place; a promoted constant references no local.
            for arg in args {
                if arg.is_mut
                    && let Some(r) = arg.expr.as_expr().and_then(|e| storage_root(body, e))
                {
                    out.insert(r);
                }
            }
        }
        // `IndirectCall` / `CmRawCall` carry no `mut` parameter flag: a `&mut x`
        // operand reaches `out` through the `MutRef` arm above, and a by-value
        // mutable-typed argument through `collect_ref_arg_escapes`, so no
        // call-node arm is needed here.
        _ => {}
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Alias group analysis (union-find over reference-typed copies)
// ──────────────────────────────────────────────────────────────────────────────

/// The key of the heap object a local's value may share: a struct handle, a
/// cell, or an aggregate behind a reference. `None` for scalars.
fn shared_object_key(type_id: TypeId, type_table: &TypeTable) -> Option<TypeId> {
    fn key(type_id: TypeId, under_ref: bool, type_table: &TypeTable) -> Option<TypeId> {
        match type_table.get(type_id) {
            ResolvedType::Ref(_) | ResolvedType::MutRef(_)
                if type_table.cell_payload(type_id).is_some() =>
            {
                Some(type_table.cell_key(type_id))
            }
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => key(*inner, true, type_table),
            ResolvedType::Shared(_) => unreachable!("erasure makes every cell a `MutRef`"),
            ResolvedType::Newtype { .. } => key(
                type_table.representation_head(type_id),
                under_ref,
                type_table,
            ),
            // A value tuple, and a `List`, is copied on assignment, so only a
            // handle to one shares it.
            ResolvedType::Struct { .. } if type_table.is_list(type_id) => {
                under_ref.then_some(type_id)
            }
            ResolvedType::Struct { .. } => Some(type_id),
            ResolvedType::Variant { type_args, .. } if !type_args.is_empty() => {
                under_ref.then_some(type_id)
            }
            ResolvedType::Tuple(_) | ResolvedType::BuiltinArray(_) => under_ref.then_some(type_id),
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Function { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => None,
            ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
                panic!("{var} reached alias analysis")
            }
        }
    }
    key(type_id, false, type_table)
}

/// Edges between locals that may share one heap object by
/// [`shared_object_key`], a star around each key's first-seen local.
fn same_pointee_reference_edges(locals: &[NirLocal], type_table: &TypeTable) -> Vec<(u32, u32)> {
    let mut rep: IndexMap<TypeId, u32> = IndexMap::default();
    let mut edges = Vec::new();
    for (i, l) in locals.iter().enumerate() {
        let Some(key) = shared_object_key(l.type_id, type_table) else {
            continue;
        };
        match rep.get(&key) {
            Some(&r) => edges.push((r, i as u32)),
            None => {
                rep.insert(key, i as u32);
            }
        }
    }
    edges
}

/// Union-find `edges` (reference-typed Local→Local aliasing pairs) into alias
/// groups. Pure post-processing over an edge list assembled by the caller:
/// [`build_alias_info`] seeds it from [`same_pointee_reference_edges`] (no
/// body walk — read off `locals` alone) before its shared walk extends it via
/// [`collect_alias_edges_node`] for every `let dst = src` / `dst = src` copy
/// found in the body.
fn alias_groups_from_edges(edges: Vec<(u32, u32)>) -> AliasGroups {
    if edges.is_empty() {
        return AliasGroups::default();
    }
    // Locals are sparse, so each takes the next node as it is first seen.
    let mut node_of: IndexMap<u32, u32> = IndexMap::default();
    let mut sets = DisjointSets::default();
    let mut node =
        |local: u32, sets: &mut DisjointSets| *node_of.entry(local).or_insert_with(|| sets.push());
    for (a, b) in edges {
        let (a, b) = (node(a, &mut sets), node(b, &mut sets));
        sets.union(a, b);
    }
    let locals: Vec<u32> = node_of.keys().copied().collect();
    let mut root_of: IndexMap<u32, u32> = IndexMap::default();
    let mut members_of: IndexMap<u32, Vec<u32>> = IndexMap::default();
    for (n, &local) in locals.iter().enumerate() {
        let root = locals[sets.find(n as u32) as usize];
        root_of.insert(local, root);
        members_of.entry(root).or_default().push(local);
    }
    AliasGroups {
        root_of,
        members_of,
    }
}

/// The compiler struct whose value is a shared handle rather than a copy.
fn is_list(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.is_compiler_struct_instance(type_id, CompilerItem::List)
}

/// True when copying a `type_id` value between locals aliases them onto one heap
/// object. A value-semantic type gets a `$value_copy$T` wrapper post-loop, so
/// treating its `let dst = src` as an edge during the loop would over-merge
/// groups.
fn type_creates_alias(type_id: TypeId, type_table: &TypeTable) -> bool {
    match type_table.get(type_id) {
        ResolvedType::Ref(_) => true,
        ResolvedType::MutRef(_) => type_table.cell_payload(type_id).is_some(),
        ResolvedType::Shared(_) => unreachable!("erasure makes every cell a `MutRef`"),
        ResolvedType::Struct { .. } => is_list(type_id, type_table),
        ResolvedType::Primitive(_)
        | ResolvedType::Unit
        | ResolvedType::Never
        | ResolvedType::Enum { .. }
        | ResolvedType::Resource { .. }
        | ResolvedType::Variant { .. }
        | ResolvedType::Function { .. }
        | ResolvedType::Tuple(_)
        | ResolvedType::TypeParam { .. }
        | ResolvedType::AssocParam { .. }
        | ResolvedType::TypePack { .. }
        | ResolvedType::PackElement { .. }
        | ResolvedType::AssocTypeProjection { .. }
        | ResolvedType::BuiltinArray(_)
        | ResolvedType::Newtype { .. }
        | ResolvedType::Flags { .. }
        | ResolvedType::Unknown
        | ResolvedType::Error => false,
        ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
            panic!("{var} reached alias analysis")
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Body-visible aliasing (transient inlined-in copies, captures, struct stores)
// ──────────────────────────────────────────────────────────────────────────────

/// Augments the seeded `aliased` set with body-visible aliasing markers for a
/// single arena node. Conservative — false positives only cost missed
/// optimizations.
fn collect_aliased_node(body: &Body, node: NodeRef, type_table: &TypeTable, out: &mut LocalSet) {
    let local = |id: ExprId| -> Option<u32> {
        match &body.exprs[id].kind {
            ExprKind::Local { index, .. } => Some(*index),
            _ => None,
        }
    };
    // A copy of a value with no reference in it shares nothing with its source.
    let shared_local = |id: ExprId| -> Option<u32> {
        local(id).filter(|_| holds_reference(type_table, body.exprs[id].type_id))
    };
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            // `let dst = src` (Local→Local copy) → both share storage.
            StmtKind::Let {
                local_index,
                value,
                skip_value_copy,
                type_id,
                ..
            } => {
                let value = value.and_then(Operand::as_expr);
                if let Some(src) = value.and_then(shared_local) {
                    out.insert(*local_index);
                    out.insert(src);
                }
                // A binding that skips the copy names the object its place
                // holds, so a write through it is a write to that place.
                if *skip_value_copy
                    && needs_value_copy(*type_id, type_table)
                    && let Some(place) = value
                    && let Some(root) = body.field_chain_root(place)
                {
                    out.insert(*local_index);
                    out.insert(root);
                }
            }
            // `dst = src` (Assign Local→Local) — same aliasing.
            StmtKind::Expr(Operand::Expr(expr)) => {
                if let ExprKind::Assign { target, value } = &body.exprs[*expr].kind
                    && let Some(dst) = local(*target)
                    && let Some(src) = value.as_expr().and_then(shared_local)
                {
                    out.insert(dst);
                    out.insert(src);
                }
            }
            StmtKind::Expr(Operand::Value(_)) => {}
            StmtKind::LetDestructure { .. }
            | StmtKind::Return { .. }
            | StmtKind::Break { .. }
            | StmtKind::If { .. }
            | StmtKind::Loop { .. }
            | StmtKind::LabeledBlock { .. }
            | StmtKind::Continue => {}
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            // `&local` or `&mut local` escapes a reference. The OLD
            // WIR-level pass distinguished by `stores` annotation, but
            // at NIR we don't have a callee-level view here — be
            // conservative and treat any Ref/MutRef on a Local as
            // alias-creating.
            ExprKind::Unary {
                op: NirUnaryOp::MutRef | NirUnaryOp::Ref,
                expr: inner,
            } => {
                if let Some(index) = inner.as_expr().and_then(local) {
                    out.insert(index);
                }
            }
            // Calls with mut args may stash the reference — alias.
            ExprKind::Call { args, .. } => {
                // A `mut` arg is a place (never a promoted constant); a constant
                // arg references no local.
                for (arg, reaches_storage) in args.with_storage_reach(true) {
                    if reaches_storage && let Some(index) = arg.expr.as_expr().and_then(local) {
                        out.insert(index);
                    }
                }
            }
            // A local holding a reference, stored as a field of a fresh
            // aggregate, shares its pointee with that aggregate, through which
            // later code (a captured closure, a stored reference) may modify
            // it. One holding none is copied in.
            ExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    if let Some(index) = field.value.as_expr().and_then(shared_local) {
                        out.insert(index);
                    }
                }
            }
            ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                for &elem in elements {
                    if let Some(index) = elem.as_expr().and_then(shared_local) {
                        out.insert(index);
                    }
                }
            }
            ExprKind::VariantConstruct { payload: p, .. } => {
                if let Some(index) = p.as_expr().and_then(shared_local) {
                    out.insert(index);
                }
            }
            ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Cast { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::LabeledBlock { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Switch { .. }
            | ExprKind::Assign { .. }
            | ExprKind::Index { .. }
            | ExprKind::FieldAccess { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::VariantPayload { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::Local { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::PackedArray(_)
            | ExprKind::Dead
            | ExprKind::EnumConstruct { .. } => {}
        },
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(groups: &AliasGroups, local: u32) -> Option<Vec<u32>> {
        groups.class_of(local).map(|(_, m)| {
            let mut v: Vec<u32> = m.to_vec();
            v.sort_unstable();
            v
        })
    }

    #[test]
    fn disjoint_edges_form_separate_groups() {
        let groups = alias_groups_from_edges(vec![(1, 2), (3, 4)]);
        assert_eq!(members(&groups, 1), Some(vec![1, 2]));
        assert_eq!(members(&groups, 2), Some(vec![1, 2]));
        assert_eq!(members(&groups, 3), Some(vec![3, 4]));
        assert_eq!(members(&groups, 5), None);
    }

    #[test]
    fn shared_endpoints_merge_transitively() {
        let groups = alias_groups_from_edges(vec![(1, 2), (2, 3), (10, 11)]);
        assert_eq!(members(&groups, 1), Some(vec![1, 2, 3]));
        assert_eq!(members(&groups, 3), Some(vec![1, 2, 3]));
        assert_eq!(members(&groups, 10), Some(vec![10, 11]));
    }

    #[test]
    fn no_edges_yields_no_groups() {
        let groups = alias_groups_from_edges(Vec::new());
        assert!(groups.is_empty());
        assert_eq!(members(&groups, 0), None);
    }

    #[test]
    fn one_large_group_is_linear() {
        const N: u32 = 20_000;
        let star: Vec<(u32, u32)> = (1..=N).map(|i| (0, i)).collect();
        let groups = alias_groups_from_edges(star);
        assert_eq!(
            groups.class_of(0).map(|(_, m)| m.len()),
            Some(N as usize + 1)
        );
        assert_eq!(
            groups.class_of(N).map(|(_, m)| m.len()),
            Some(N as usize + 1)
        );
    }

    /// A parent chain as long as the class, a depth recursion does not survive.
    #[test]
    fn long_chain_collapses_to_one_group() {
        const N: u32 = 20_000;
        let chain: Vec<(u32, u32)> = (0..N).map(|i| (i, i + 1)).collect();
        let groups = alias_groups_from_edges(chain);
        assert_eq!(
            groups.class_of(0).map(|(_, m)| m.len()),
            Some(N as usize + 1)
        );
        assert_eq!(
            groups.class_of(N).map(|(_, m)| m.len()),
            Some(N as usize + 1)
        );
    }
}
