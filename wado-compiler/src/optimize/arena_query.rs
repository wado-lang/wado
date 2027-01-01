//! Arena-side structural queries shared by the rewrite-engine rules, reading the
//! [`Body`] directly so the ported passes need no `Body ↔ tree` bridge. A new
//! see-through node kind must be taught to `storage_root` / `strip_refs` here
//! *and* to `niri/place.rs`, which keeps its own transparent-wrapper set.
//!
//! After operand promotion a pure read lives in the value pool rather than the
//! skeleton, where a node walk cannot see it; the `promoted_*` queries supply
//! exactly that, scoped to the *reachable* operands — the pool is append-only, so
//! seeding from it wholesale would keep long-folded locals alive forever.

use std::ops::ControlFlow;

use cranelift_entity::EntityRef;

use super::value_copy::mutation::{Witness, expr_witnesses};
use crate::compiler_item::SeqField;
use crate::hashmap;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirBinaryOp, NirFunction, NirLocal, NirUnaryOp};
use crate::nir_arena::{
    BlockId, Body, ExprId, ExprKind, ExprNode, NodeRef, Operand, PatId, PatKind, StmtId, StmtKind,
};
use crate::nir_engine::Engine;
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{ConstIdentity, ValueId, ValueKind};
use crate::niri::EditSink;
use crate::optimize::const_folding::EngineSink;
use crate::optimize::mod_ref;
use crate::optimize::value_copy::mutation::MutationOracle;
use crate::rarity::{Mark, Rarity};
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

/// What a read-only query reads: a body, and the type table its type ids
/// index. An engine session is one; so is a bare body a summary walks.
pub(super) trait BodyView {
    fn body(&self) -> &Body;
    fn types(&self) -> &TypeTable;
}

impl BodyView for Engine<'_> {
    fn body(&self) -> &Body {
        self.body
    }

    fn types(&self) -> &TypeTable {
        self.type_table()
    }
}

/// The locals of a body that may hold the null a move leaves in the place it
/// empties: one assigned whole, or bound to what may itself be empty. A
/// parameter is handed an object, a literal builds one, and a local bound to a
/// local holds what that one does.
pub(super) struct EmptiableLocals {
    /// `None` in a program that moves nothing.
    is_moved: Option<FuncId>,
    locals: IndexSet<u32>,
}

impl EmptiableLocals {
    /// Those of `body`, in a program whose `is_moved` intrinsic is `is_moved`.
    pub(super) fn of(body: &Body, is_moved: Option<FuncId>) -> Self {
        let mut locals = IndexSet::default();
        if is_moved.is_none() {
            return Self { is_moved, locals };
        }
        let mut copies: Vec<(u32, u32)> = Vec::new();
        body.for_each_reachable_node(|node| match node {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } = &body.stmts[s].kind
                {
                    let literal = value.as_expr().is_some_and(|e| {
                        matches!(
                            body.exprs[e].kind,
                            ExprKind::StructLiteral { .. }
                                | ExprKind::TupleLiteral { .. }
                                | ExprKind::ArrayLiteral { .. }
                        )
                    });
                    if let Some(source) = operand_local(body, *value) {
                        copies.push((*local_index, source));
                    } else if !literal {
                        locals.insert(*local_index);
                    }
                }
            }
            NodeRef::Expr(e) => {
                if let ExprKind::Assign { target, .. } = &body.exprs[e].kind {
                    locals.extend(operand_local(body, (*target).into()));
                }
            }
            NodeRef::Pat(p) => {
                if let PatKind::Binding { local_index, .. } = &body.pats[p].kind {
                    locals.insert(*local_index);
                }
            }
            NodeRef::Block(_) => {}
        });
        let mut grew = true;
        while grew {
            grew = false;
            for &(copy, source) in &copies {
                grew |= locals.contains(&source) && locals.insert(copy);
            }
        }
        Self { is_moved, locals }
    }

    /// Add a local minted since, which may be empty.
    pub(super) fn insert(&mut self, local: u32) {
        self.locals.insert(local);
    }

    /// Those that `block` asks `is_moved` of outside the blocks of `spared`.
    /// Reading a field of an empty one traps, so a pass that takes such a read
    /// out of its branch must leave a field of these behind the question.
    pub(super) fn asked_in(
        &self,
        body: &Body,
        block: BlockId,
        spared: &IndexSet<BlockId>,
    ) -> IndexSet<u32> {
        let mut asked = IndexSet::default();
        if self.locals.is_empty() {
            return asked;
        }
        body.walk_nodes_under::<()>(NodeRef::Block(block), |node| {
            match node {
                NodeRef::Block(b) if spared.contains(&b) => {
                    return ControlFlow::Continue(false);
                }
                NodeRef::Expr(e) => {
                    if let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind
                        && Some(*func_id) == self.is_moved
                    {
                        let places = args.iter().filter_map(|arg| operand_local(body, arg.expr));
                        asked.extend(places.filter(|local| self.locals.contains(local)));
                    }
                }
                NodeRef::Block(_) | NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
            }
            ControlFlow::Continue(true)
        });
        asked
    }
}

/// Every reachable block, each before the blocks nested under it.
pub(super) fn reachable_blocks(body: &Body) -> Vec<BlockId> {
    let mut out = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Block(b) = node {
            out.push(b);
        }
    });
    out
}

/// The locals more than one reachable `Let` binds. A duplicated body (a fused
/// iterator's loop body copied to each exit of `next`) binds one local in each
/// copy, so a pass that reads one `Let` as the local's only definition, and
/// rewrites every `Let` of it alike, must pass these by.
pub(super) fn rebound_locals(body: &Body) -> IndexSet<u32> {
    let mut seen = IndexSet::default();
    let mut out = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
            && !seen.insert(*local_index)
        {
            out.insert(*local_index);
        }
    });
    out
}

/// Every expression a statement evaluates and throws away. A block's tail is
/// excluded — it may be the block's value, and a wrong answer there is unsound.
pub(super) fn discarded_exprs(body: &Body) -> IndexSet<ExprId> {
    let mut out = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Block(b) = node
            && let Some((_, dropped)) = body.blocks[b].stmts.split_last()
        {
            for s in dropped {
                if let StmtKind::Expr(Operand::Expr(e)) = body.stmts[*s].kind {
                    out.insert(e);
                }
            }
        }
    });
    out
}

/// Every local a reachable promoted operand reads — the `Opaque(Local)` leaves
/// of the values the skeleton still carries. A pass deciding a local is unused
/// unions this into its skeleton census.
///
/// A rule inside an engine session asks [`crate::nir_engine::Engine`], which
/// memoizes it; this entry point is for the standalone passes.
pub(super) fn promoted_local_reads(body: &Body, out: &mut IndexSet<u32>) {
    body.promoted_local_reads(out);
}

/// How many of `node`'s operand slots read `idx` through a promoted value. A
/// skeleton use census adds this at each node it visits.
///
/// A buried read (`Binary(Opaque(Local x), 1)`) counts like a bare one: a gate
/// that pairs a total against a specific-shape tally reads the imbalance as
/// "a read this rewrite cannot reach", which both are.
pub(super) fn promoted_read_count_at(body: &Body, node: NodeRef, idx: u32) -> usize {
    let mut count = 0;
    body.for_each_operand(node, |op| {
        if let Some(v) = op.as_value()
            && body.values.value_reads_local(v, idx)
        {
            count += 1;
        }
    });
    count
}

/// Every local `node`'s operand slots read through a promoted value, into
/// `out`. A skeleton census adds this at each node it visits.
pub(super) fn promoted_reads_at(body: &Body, node: NodeRef, out: &mut IndexSet<u32>) {
    body.for_each_operand(node, |op| {
        if let Some(v) = op.as_value() {
            body.values.collect_opaque_locals(v, out);
        }
    });
}

/// The values of the reachable operands that are exactly `Opaque(Local idx)`.
/// A pass rewriting *every* read of `idx` — globalizing it, propagating it away
/// — can replace these, because the local fills the slot whole;
/// [`buried_promoted_reads`] names the ones it cannot.
pub(super) fn bare_promoted_reads(body: &Body, idx: u32) -> IndexSet<ValueId> {
    let mut out = IndexSet::default();
    for node in reachable_nodes(body) {
        body.for_each_operand(node, |op| {
            if bare_promoted_local(body, op) == Some(idx)
                && let Some(v) = op.as_value()
            {
                out.insert(v);
            }
        });
    }
    out
}

/// Every local a reachable operand reads *without* filling its slot — a leaf of
/// a compound value (`Binary(Opaque(Local x), 1)`), which no operand rewrite can
/// reach. A pass that rewrites the reads of a local and then drops it must
/// refuse these. One walk answers for every local.
pub(super) fn buried_promoted_reads(body: &Body) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    let mut seen = IndexSet::default();
    for node in reachable_nodes(body) {
        body.for_each_operand(node, |op| {
            if let Some(v) = op.as_value()
                && bare_promoted_local(body, op).is_none()
            {
                body.values
                    .collect_opaque_locals_seen(v, &mut seen, &mut out);
            }
        });
    }
    out
}

/// Every node reachable from the body root.
///
/// A body with no blocks has no root to walk from — a scratch arena a pass is
/// still filling — so every node it holds counts. A census may over-count, which
/// only keeps something alive; missing a read is what would miscompile.
pub(super) fn reachable_nodes(body: &Body) -> Vec<NodeRef> {
    let mut out = Vec::new();
    body.for_each_reachable_node(|n| out.push(n));
    out
}

/// The single optional payload-binding local of a variant arm's `bindings`,
/// as two distinct outcomes callers tell apart (so `?` propagates the reject):
/// `Some(None)` = no binding (`[]` or `[_]`); `Some(Some(idx))` = one `Binding`
/// slot; `None` = reject (multiple bindings, or a nested subpattern the
/// `labeled_block_fusion` payload substitution does not handle).
#[allow(clippy::option_option)]
pub(super) fn single_payload_binding(body: &Body, bindings: &[PatId]) -> Option<Option<u32>> {
    match bindings {
        [] => Some(None),
        [single] => match &body.pats[*single].kind {
            PatKind::Wildcard => Some(None),
            PatKind::Binding { local_index, .. } => Some(Some(*local_index)),
            _ => None,
        },
        _ => None,
    }
}

/// If `expr` is a place rooted at a local — `x`, `x.f`, `x[i]`, `*x`, and any
/// chain thereof — return that root local index; otherwise `None`.
///
/// Deliberately narrower than [`storage_root`]: stopping at `&x` lets
/// `copy_prop`'s mutation collector dispatch on the wrapper (a `&T` receiver is
/// not written through, so it is correctly not marked; `&mut x` is caught by
/// its own arm). Widening through references would over-mark and cost
/// propagations.
pub(super) fn place_root_local(body: &Body, expr: ExprId) -> Option<u32> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::FieldAccess { expr: inner, .. } | ExprKind::Index { expr: inner, .. } => {
            inner.as_expr().and_then(|e| place_root_local(body, e))
        }
        ExprKind::Unary {
            op: NirUnaryOp::Deref,
            expr: inner,
        } => inner.as_expr().and_then(|e| place_root_local(body, e)),
        _ => None,
    }
}

/// A place as its root local plus the field-index chain leading off it.
pub(super) type Place = (u32, Vec<u32>);

/// The [`Place`] of an expression — its root local and field-access chain —
/// seeing through `&`/`&mut`/deref wrappers (so an inlined `self.f` whose
/// receiver became `&mut b` still roots at `b`). `None` at an `Index` or any
/// non-place step: a non-field place can never be a prefix of a pure
/// Local/field place, so it never overlaps one.
pub(super) fn place_path(body: &Body, expr: ExprId) -> Option<Place> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some((*index, Vec::new())),
        ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } => {
            let (root, mut fields) = place_path(body, inner.as_expr()?)?;
            fields.push(*field_index);
            Some((root, fields))
        }
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: inner,
        } => place_path(body, inner.as_expr()?),
        _ => None,
    }
}

/// Whether place `q` is a (non-strict) prefix of place `p`: same root and `q`'s
/// field chain leads `p`'s. Replacing the handle at `q` replaces the object a
/// reference to `p` observes.
pub(super) fn is_place_prefix(q: &Place, p: &Place) -> bool {
    q.0 == p.0 && q.1.len() <= p.1.len() && q.1 == p.1[..q.1.len()]
}

/// The local whose interior storage `expr` reaches, seeing through the sharing
/// projections — field access, indexing, variant payload, a transparent cast,
/// and `&`/`&mut`/`*` — but not an arithmetic unary. The root-only query for the
/// escape / aliasing / mutation analyses. `None` does not mean fresh:
/// `container.index(i)` still aliases, so pair it with a freshness gate.
pub(super) fn storage_root(body: &Body, expr: ExprId) -> Option<u32> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: inner,
        }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. }
        | ExprKind::Index { expr: inner, .. } => storage_root(body, inner.as_expr()?),
        _ => None,
    }
}

/// The local `node` writes: the storage root of an `Assign` target, or of a
/// `&mut` handing the place to a callee. One definition of the write channels,
/// so a whole-body scan and a subtree one cannot disagree.
///
/// Not the `&mut self` receiver, which carries no `&mut` node and takes the
/// whole-program context `alias.rs` has to decide.
pub(super) fn local_written_by(body: &Body, node: NodeRef) -> Option<u32> {
    let NodeRef::Expr(e) = node else {
        return None;
    };
    match &body.exprs[e].kind {
        ExprKind::Assign { target, .. } => storage_root(body, *target),
        ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr,
        } => storage_root(body, expr.as_expr()?),
        _ => None,
    }
}

/// [`Body::breaks_to`] under the name the optimizer's own walks use it by.
pub(super) fn has_break_to(body: &Body, node: NodeRef, label: &str) -> bool {
    body.breaks_to(node, label)
}

/// Strip outer auto-ref / deref wrappers (`&`, `&mut`, `*`) from an expression,
/// returning the inner value's id.
pub(super) fn strip_refs(body: &Body, id: ExprId) -> ExprId {
    match &body.exprs[id].kind {
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: inner,
            // A promoted `Operand::Value` inner cannot be stripped further; the
            // wrapper id is the leaf.
        } => inner.as_expr().map_or(id, |e| strip_refs(body, e)),
        _ => id,
    }
}

/// Whether `expr` sits directly under a `&` or `&mut`, so its storage rather
/// than its value is what the parent takes.
pub(super) fn is_addressed(engine: &Engine, expr: ExprId) -> bool {
    let Some(NodeRef::Expr(parent)) = engine.parent_of(NodeRef::Expr(expr)) else {
        return false;
    };
    matches!(
        engine.body.exprs[parent].kind,
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            ..
        }
    )
}

/// Strip a single `$value_copy$T(inner)` wrapper, returning its inner
/// expression, or `None` when `e` is not a one-argument value-copy call.
pub(super) fn strip_one_value_copy(
    body: &Body,
    e: ExprId,
    value_copy_ids: &IndexSet<FuncId>,
) -> Option<ExprId> {
    let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
        return None;
    };
    if value_copy_ids.contains(func_id) && args.len() == 1 {
        args[0].expr.as_expr()
    } else {
        None
    }
}

/// See [`Body::collect_local_reads`].
pub(super) fn collect_reads(body: &Body, out: &mut IndexSet<u32>) {
    body.collect_local_reads(out);
}

/// Every local a pattern binds, appended to `out` if not already there.
pub(super) fn collect_pattern_bindings(body: &Body, pattern: PatId, out: &mut Vec<u32>) {
    body.for_each_node_under(NodeRef::Pat(pattern), |node| {
        if let NodeRef::Pat(p) = node
            && let PatKind::Binding { local_index, .. } = &body.pats[p].kind
            && !out.contains(local_index)
        {
            out.push(*local_index);
        }
    });
}

/// Whether `accepts` holds for the value of every `Return` under `node`, nested
/// ones included.
pub(super) fn every_return(
    body: &Body,
    node: NodeRef,
    mut accepts: impl FnMut(Option<Operand>) -> bool,
) -> bool {
    body.find_in_nodes_under(node, |n| match n {
        NodeRef::Stmt(s) => match body.stmts[s].kind {
            StmtKind::Return { value } if !accepts(value) => Some(()),
            _ => None,
        },
        _ => None,
    })
    .is_none()
}

/// Whether a value of `ty` can hold a reference into the heap. Wider than
/// `value_copy::is_reference_type`, which answers only for `&T` / `&mut T`.
pub(super) fn holds_reference(type_table: &TypeTable, ty: TypeId) -> bool {
    !matches!(
        type_table.get(type_table.representation_head(ty)),
        ResolvedType::Primitive(_)
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Unit
            | ResolvedType::Never
    )
}

/// Whether `id` is a bare `Local(idx)` reference.
pub(super) fn is_local(body: &Body, id: ExprId, idx: u32) -> bool {
    matches!(&body.exprs[id].kind, ExprKind::Local { index, .. } if *index == idx)
}

/// Whether `op` reads exactly `Local(idx)` — a bare skeleton `Local`, or the
/// promoted value that extracts back to one. Interchangeable in an operand slot,
/// so a rewrite substituting one substitutes the other.
pub(super) fn is_local_operand(body: &Body, op: Operand, idx: u32) -> bool {
    match op {
        Operand::Expr(e) => is_local(body, e, idx),
        Operand::Value(_) => bare_promoted_local(body, op) == Some(idx),
    }
}

/// The local a promoted operand reads whole: `Some(idx)` when the operand is
/// exactly `Opaque(Local idx)`. `None` for a skeleton operand, or a value that
/// is more than that leaf.
pub(super) fn bare_promoted_local(body: &Body, op: Operand) -> Option<u32> {
    let ValueKind::Opaque(oid) = body.values.kind(op.as_value()?) else {
        return None;
    };
    Some(body.values.promoted_opaque_local(*oid))
}

/// The local an operand reads: a bare skeleton `Local`, or the promoted value
/// that extracts back to one.
pub(crate) fn operand_local(body: &Body, op: Operand) -> Option<u32> {
    match op {
        Operand::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Local { index, .. } => Some(*index),
            _ => None,
        },
        Operand::Value(_) => bare_promoted_local(body, op),
    }
}

/// The `(left, op, right)` of a binary node, skeleton or promoted. The two
/// worlds spell the node differently and every reader of one wants both.
pub(super) fn binary_parts(body: &Body, op: Operand) -> Option<(Operand, NirBinaryOp, Operand)> {
    match op {
        Operand::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Binary { left, op, right } => Some((*left, *op, *right)),
            _ => None,
        },
        Operand::Value(v) => match body.values.kind(v) {
            ValueKind::Binary { lhs, op, rhs, .. } => {
                Some((Operand::Value(*lhs), *op, Operand::Value(*rhs)))
            }
            _ => None,
        },
    }
}

/// Whether `idx` appears anywhere in the expression subtree at `id`. Matches
/// the coverage of the tree `expr_mentions_local` (every nested statement,
/// block, and `ConstantValue` pattern expression is walked).
pub(super) fn expr_mentions_local(body: &Body, id: ExprId, idx: u32) -> bool {
    node_mentions_local(body, NodeRef::Expr(id), idx)
}

/// Every local `op` reads, skeleton or promoted.
pub(super) fn operand_read_locals(body: &Body, op: Operand) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    match op {
        Operand::Value(v) => body.values.collect_opaque_locals(v, &mut out),
        Operand::Expr(e) => body.for_each_node_under(NodeRef::Expr(e), |n| {
            if let NodeRef::Expr(x) = n
                && let ExprKind::Local { index, .. } = &body.exprs[x].kind
            {
                out.insert(*index);
            }
            promoted_reads_at(body, n, &mut out);
        }),
    }
    out
}

fn node_mentions_local(body: &Body, node: NodeRef, idx: u32) -> bool {
    mentions_local_except(body, node, None, idx)
}

/// Whether `idx` appears anywhere under `node` outside the `skip` subtree.
pub(super) fn mentions_local_except(
    body: &Body,
    node: NodeRef,
    skip: Option<NodeRef>,
    idx: u32,
) -> bool {
    if Some(node) == skip {
        return false;
    }
    if let NodeRef::Expr(id) = node
        && is_local(body, id, idx)
    {
        return true;
    }
    let mut found = false;
    body.for_each_operand(node, |op| {
        if !found && let Some(v) = op.as_value() {
            found = body.values.value_reads_local(v, idx);
        }
    });
    if found {
        return true;
    }
    body.for_each_child(node, |c| {
        if !found {
            found = mentions_local_except(body, c, skip, idx);
        }
    });
    found
}

/// [`expr_mentions_local`] for every subtree of a body and every local, at the
/// cost of one walk: a body asked about many locals is not walked per local.
pub(super) struct MentionIndex {
    /// The address of the indexed body: the spans name its nodes only.
    body: usize,
    /// Each node's subtree as a range of pre-order positions.
    span: IndexMap<NodeRef, (u32, u32)>,
    /// Per local, the ascending positions of the nodes that mention it themselves.
    at: IndexMap<u32, Vec<u32>>,
}

impl MentionIndex {
    pub(super) fn new(body: &Body) -> Self {
        let mut index = Self {
            body: std::ptr::from_ref(body).addr(),
            span: IndexMap::default(),
            at: IndexMap::default(),
        };
        index.enter(body, NodeRef::Block(body.root()), &mut 0);
        index
    }

    fn enter(&mut self, body: &Body, node: NodeRef, next: &mut u32) {
        let start = *next;
        *next += 1;
        let mut own: IndexSet<u32> = IndexSet::default();
        if let NodeRef::Expr(id) = node
            && let ExprKind::Local { index, .. } = &body.exprs[id].kind
        {
            own.insert(*index);
        }
        promoted_reads_at(body, node, &mut own);
        for local in own {
            self.at.entry(local).or_default().push(start);
        }
        let mut kids = Vec::new();
        body.for_each_child(node, |c| kids.push(c));
        for c in kids {
            self.enter(body, c, next);
        }
        self.span.insert(node, (start, *next));
    }

    pub(super) fn indexes(&self, body: &Body) -> bool {
        self.body == std::ptr::from_ref(body).addr()
    }

    /// Whether `idx` appears anywhere under `node`, a node of the indexed body.
    pub(super) fn mentions(&self, node: NodeRef, idx: u32) -> bool {
        let (start, end) = self.span[&node];
        self.at.get(&idx).is_some_and(|at| {
            let first = at.partition_point(|&p| p < start);
            at.get(first).is_some_and(|&p| p < end)
        })
    }
}

/// Whether any `Loop` statement is nested anywhere under `block`. Exhaustive
/// via `for_each_child`, so it sees loops in `if`/`match`/`switch` arms, break
/// values, and every other position — not just direct `Block`/`LabeledBlock`
/// nesting. Shared by the inliner (cold-cost) and labeled-block fusion
/// (unlabeled-break capture guard).
pub(super) fn block_contains_loop(body: &Body, block: BlockId) -> bool {
    contains_loop(body, NodeRef::Block(block))
}

/// Whether `node` is or holds a `loop` statement.
pub(super) fn contains_loop(body: &Body, node: NodeRef) -> bool {
    body.find_in_nodes_under(node, |n| is_loop(body, n).then_some(()))
        .is_some()
}

/// Whether the arena holds a `loop`, live or orphaned. A superset of the live
/// ones, so `false` lets a pass over loops skip the body.
pub(super) fn body_contains_loop(body: &Body) -> bool {
    body.stmts
        .iter_with_orphans()
        .any(|(_, s)| matches!(s.kind, StmtKind::Loop { .. }))
}

/// [`body_contains_loop`], for an `if` in either position.
pub(super) fn body_contains_if(body: &Body) -> bool {
    body.stmts
        .iter_with_orphans()
        .any(|(_, s)| matches!(s.kind, StmtKind::If { .. }))
        || body
            .exprs
            .iter_with_orphans()
            .any(|(_, e)| matches!(e.kind, ExprKind::If { .. }))
}

/// Whether `node` is a `loop` statement.
pub(super) fn is_loop(body: &Body, node: NodeRef) -> bool {
    matches!(node, NodeRef::Stmt(s) if matches!(body.stmts[s].kind, StmtKind::Loop { .. }))
}

/// The structured-control path from the root down to `stmt`'s enclosing chain:
/// an outermost-first list of `(block, stmt_index)`.
fn stmt_block_path(e: &Engine, stmt: StmtId) -> Vec<(BlockId, usize)> {
    let mut path = Vec::new();
    let mut last = stmt;
    let mut node = e.parent_of(NodeRef::Stmt(stmt));
    while let Some(n) = node {
        match n {
            NodeRef::Block(b) => {
                if let Some(pos) = e.body.blocks[b].stmts.iter().position(|&x| x == last) {
                    path.push((b, pos));
                }
                node = e.parent_of(NodeRef::Block(b));
            }
            NodeRef::Stmt(s) => {
                last = s;
                node = e.parent_of(NodeRef::Stmt(s));
            }
            NodeRef::Expr(_) | NodeRef::Pat(_) => node = e.parent_of(n),
        }
    }
    path.reverse();
    path
}

/// Whether `def_stmt` **dominates** the insertion point `before_stmt` (insert
/// *before* it): in structured control flow, `def_stmt`'s enclosing block must be
/// the deepest block common to both paths (not nested in a sibling branch
/// `before_stmt` does not enter) and `def_stmt` must sit strictly earlier there.
pub(super) fn def_dominates(e: &Engine, def_stmt: StmtId, before_stmt: StmtId) -> bool {
    let dp = stmt_block_path(e, def_stmt);
    let mp = stmt_block_path(e, before_stmt);
    let mut l = 0;
    while l < dp.len() && l < mp.len() && dp[l].0 == mp[l].0 {
        l += 1;
    }
    l > 0 && dp.len() == l && dp[l - 1].1 < mp[l - 1].1
}

/// Whether a read of `local` placed before `before_stmt` reads a value: a
/// parameter is entry-defined, any other local needs its `let` to dominate the
/// point. Answers where, not which version.
pub(super) fn local_available_at(e: &Engine, local: u32, before_stmt: StmtId) -> bool {
    e.is_param(local)
        || e.local_def(local)
            .is_some_and(|def| def_dominates(e, def, before_stmt))
}

/// Whether `stmt` never falls through to the statement after it: a `return` /
/// `break` / `continue`, a call to a `-> !` function such as `panic`, or a
/// `loop` whose only exits are labeled breaks to an enclosing block.
pub(super) fn stmt_diverges(body: &Body, stmt: StmtId, type_table: &TypeTable) -> bool {
    match &body.stmts[stmt].kind {
        StmtKind::Return { .. } | StmtKind::Break { .. } | StmtKind::Continue => true,
        StmtKind::Expr(e) => e
            .as_expr()
            .is_some_and(|e| type_table.is_never(body.exprs[e].type_id)),
        StmtKind::Loop { .. } => body.loops_forever(stmt),
        StmtKind::Let { .. }
        | StmtKind::LetDestructure { .. }
        | StmtKind::If { .. }
        | StmtKind::LabeledBlock { .. } => false,
    }
}

/// The program's marker builtins, each with what it states.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MarkerBuiltins([(Option<FuncId>, Mark); Mark::ALL.len()]);

impl MarkerBuiltins {
    pub(crate) fn of(project: &NirPackage) -> Self {
        Self(Mark::ALL.map(|mark| (project.intrinsic_func_id(mark.intrinsic()), mark)))
    }

    /// The builtins of a program that names no marker.
    #[cfg(test)]
    pub(crate) fn unnamed() -> Self {
        Self(Mark::ALL.map(|mark| (None, mark)))
    }

    /// What a call to `func` states, where `func` is a marker.
    pub(crate) fn mark(self, func: FuncId) -> Option<Mark> {
        self.0
            .iter()
            .find(|(named, _)| *named == Some(func))
            .map(|&(_, mark)| mark)
    }

    /// Whether a call to `func` states `rarity`.
    pub(crate) fn states(self, func: FuncId, rarity: Rarity) -> bool {
        self.mark(func).is_some_and(|mark| mark.states(rarity))
    }

    /// Whether the program names no marker stating `rarity`.
    fn none_states(self, rarity: Rarity) -> bool {
        !self
            .0
            .iter()
            .any(|&(named, mark)| named.is_some() && mark.states(rarity))
    }
}

/// The calls to a marker that run wherever `root` does: those under no branch or
/// loop within it. Such a marker states how rarely the branch into `root` is
/// taken. Writing a value over `root` erases it while that branch stands, and
/// collapsing that branch onto `root` leaves it stating the rarity of a branch
/// that is gone, on the path the branch stood on.
pub(crate) fn unconditional_markers(
    body: &Body,
    root: NodeRef,
    is_marker: impl Fn(FuncId) -> bool,
) -> Vec<ExprId> {
    let mut found = Vec::new();
    body.walk_nodes_under::<()>(root, |node| {
        ControlFlow::Continue(match node {
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Call { func_id, .. } if is_marker(*func_id) => {
                    found.push(e);
                    false
                }
                ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Switch { .. } => false,
                ExprKind::Binary {
                    op: NirBinaryOp::And | NirBinaryOp::Or,
                    ..
                } => false,
                _ => true,
            },
            NodeRef::Stmt(s) => !matches!(
                body.stmts[s].kind,
                StmtKind::If { .. } | StmtKind::Loop { .. }
            ),
            NodeRef::Block(_) | NodeRef::Pat(_) => true,
        })
    });
    found
}

/// Collapse the branch into `root` onto it, as far as its markers go: each one
/// [`unconditional_markers`] finds becomes the empty block a unit statement is.
pub(super) fn shed_unconditional_markers(
    engine: &mut Engine,
    root: NodeRef,
    markers: MarkerBuiltins,
) {
    let calls = unconditional_markers(engine.body, root, |f| markers.mark(f).is_some());
    shed_marker_calls(&mut EngineSink { engine }, calls);
}

/// Replace each marker call in `calls` with the empty block a unit statement is.
pub(crate) fn shed_marker_calls<S: EditSink>(sink: &mut S, calls: Vec<ExprId>) {
    for call in calls {
        let ExprNode { span, type_id, .. } = sink.body().exprs[call];
        let empty = sink.alloc_block(Vec::new(), span);
        sink.replace_kind(call, ExprKind::plain_block(empty, type_id, "shed"));
    }
}

/// What the markers of one body stating one [`Rarity`] make rare: per block,
/// the position from which its statements, and everything under them, run
/// only on a path through a marker. That is the marker's basic block, read in
/// nested IR as the points every path through which passes the marker: the
/// statements after it, and the ones ahead of it that cannot leave the block
/// first. A statement covers its block as a marker does when every path
/// through it passes one: a loop or a labeled block whose block is rare from
/// its start, or a branch each of whose arms is.
#[derive(Clone)]
pub(crate) struct RareRuns {
    markers: MarkerBuiltins,
    rarity: Rarity,
    starts: IndexMap<BlockId, usize>,
}

impl RareRuns {
    /// No run, for a function without a body.
    pub(crate) fn none(markers: MarkerBuiltins, rarity: Rarity) -> Self {
        Self {
            markers,
            rarity,
            starts: IndexMap::default(),
        }
    }

    /// The runs of `body`, or none when the program names no marker stating
    /// `rarity`.
    pub(crate) fn of(body: &Body, markers: MarkerBuiltins, rarity: Rarity) -> Self {
        let mut runs = Self::none(markers, rarity);
        // Nearly every body holds no marker, which one pass over the arena
        // settles more cheaply than the walk.
        let named = || {
            body.exprs.iter_with_orphans().any(|(_, n)| {
                matches!(&n.kind, ExprKind::Call { func_id, .. }
                    if markers.states(*func_id, rarity))
            })
        };
        if !markers.none_states(rarity) && named() {
            runs.scan(body).block(body.root());
        }
        runs
    }

    /// Record the runs under `e`, a subtree spliced in since.
    pub(crate) fn add_under(&mut self, body: &Body, e: ExprId) {
        if !self.markers.none_states(self.rarity) {
            self.scan(body).expr(e);
        }
    }

    fn scan<'a>(&'a mut self, body: &'a Body) -> RunScan<'a> {
        RunScan {
            body,
            markers: self.markers,
            rarity: self.rarity,
            starts: &mut self.starts,
        }
    }

    /// What `stmt` states, where it is a call to a marker, which emits nothing.
    pub(crate) fn marker_at(&self, body: &Body, stmt: StmtId) -> Option<Mark> {
        let StmtKind::Expr(op) = &body.stmts[stmt].kind else {
            return None;
        };
        match &body.exprs[op.as_expr()?].kind {
            ExprKind::Call { func_id, .. } => self.markers.mark(*func_id),
            _ => None,
        }
    }

    /// Whether `stmt` is a marker stating the rarity these runs are of.
    pub(crate) fn is_run_marker(&self, body: &Body, stmt: StmtId) -> bool {
        self.marker_at(body, stmt)
            .is_some_and(|mark| mark.states(self.rarity))
    }

    /// Whether no block turns rare.
    pub(crate) fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// Where `block` turns rare, if it does.
    pub(crate) fn start(&self, block: BlockId) -> Option<usize> {
        self.starts.get(&block).copied()
    }

    /// The statements of `block` ahead of its rare run: all of them when it has
    /// none.
    pub(crate) fn hot<'b>(&self, body: &'b Body, block: BlockId) -> &'b [StmtId] {
        let stmts = &body.blocks[block].stmts;
        &stmts[..self.start(block).unwrap_or(stmts.len())]
    }

    /// The statement each rare run opens with.
    pub(crate) fn heads<'b>(&'b self, body: &'b Body) -> impl Iterator<Item = StmtId> + 'b {
        self.starts
            .iter()
            .map(|(&block, &start)| body.blocks[block].stmts[start])
    }

    /// Every expression a rare run holds.
    pub(crate) fn exprs(&self, body: &Body) -> IndexSet<ExprId> {
        let mut out = IndexSet::default();
        for (&block, &start) in &self.starts {
            for &stmt in &body.blocks[block].stmts[start..] {
                body.for_each_node_under(NodeRef::Stmt(stmt), |n| {
                    if let NodeRef::Expr(e) = n {
                        out.insert(e);
                    }
                });
            }
        }
        out
    }
}

/// One walk over a body's reachable blocks, recording each rare run.
struct RunScan<'a> {
    body: &'a Body,
    markers: MarkerBuiltins,
    rarity: Rarity,
    starts: &'a mut IndexMap<BlockId, usize>,
}

impl RunScan<'_> {
    /// Record `block`'s rare run, and answer whether it covers the whole block.
    fn block(&mut self, block: BlockId) -> bool {
        let body = self.body;
        let stmts = &body.blocks[block].stmts;
        // Every statement is visited, so the runs nested under each are recorded.
        let covering: Vec<bool> = stmts.iter().map(|&s| self.covers(s)).collect();
        let Some(first) = covering.iter().position(|&c| c) else {
            return false;
        };
        let start = stmts[..first]
            .iter()
            .rposition(|&s| node_escapes(body, NodeRef::Stmt(s)))
            .map_or(0, |i| i + 1);
        self.starts.insert(block, start);
        start == 0
    }

    /// Whether every path through `stmt` passes a marker.
    fn covers(&mut self, stmt: StmtId) -> bool {
        let body = self.body;
        match &body.stmts[stmt].kind {
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(*condition, std::iter::once(*then_block), *else_block),
            StmtKind::Loop { body: b } | StmtKind::LabeledBlock { block: b, .. } => self.block(*b),
            StmtKind::Let {
                value: Some(op), ..
            }
            | StmtKind::LetDestructure { value: op, .. }
            | StmtKind::Expr(op)
            | StmtKind::Return { value: Some(op) }
            | StmtKind::Break {
                value: Some(op), ..
            } => self.operand(*op),
            StmtKind::Let { value: None, .. }
            | StmtKind::Return { value: None }
            | StmtKind::Break { value: None, .. } => false,
            StmtKind::Continue => false,
        }
    }

    /// Whether every path through `op` passes a marker. A promoted value holds
    /// no block, so only an expression can.
    fn operand(&mut self, op: Operand) -> bool {
        op.as_expr().is_some_and(|e| self.expr(e))
    }

    fn expr(&mut self, e: ExprId) -> bool {
        let body = self.body;
        match &body.exprs[e].kind {
            ExprKind::Call { func_id, .. } if self.markers.states(*func_id, self.rarity) => true,
            // The right operand runs only when the left does not decide.
            ExprKind::Binary {
                left,
                op: NirBinaryOp::And | NirBinaryOp::Or,
                right,
            } => {
                let left = self.operand(*left);
                self.operand(*right);
                left
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(*condition, std::iter::once(*then_branch), *else_branch),
            ExprKind::Switch {
                scrutinee,
                arms,
                default,
                ..
            } => self.branches(*scrutinee, arms.iter().copied(), Some(*default)),
            ExprKind::LabeledBlock { block, .. } => self.block(*block),
            // A guard runs only when the arms before it fail to match and its
            // own pattern matches, so the first arm's runs on every path when
            // that pattern is a catch-all. An arm's body runs only when its
            // pattern and guard pass; the match is exhaustive, so every path
            // that no guard leaves enters one body.
            ExprKind::Match { expr, arms } => {
                let first_guard = arms
                    .first()
                    .filter(|arm| body.pattern_is_catch_all(arm.pattern))
                    .and_then(|arm| arm.guard?.as_expr());
                let leaves = expr
                    .as_expr()
                    .into_iter()
                    .chain(arms.iter().filter_map(|arm| arm.guard?.as_expr()))
                    .any(|e| node_escapes(body, NodeRef::Expr(e)));
                let head = self.in_order(
                    [expr.as_expr(), first_guard]
                        .into_iter()
                        .flatten()
                        .collect(),
                );
                let mut every_arm = !leaves;
                for arm in arms {
                    if let Some(guard) = arm.guard.and_then(Operand::as_expr)
                        && Some(guard) != first_guard
                    {
                        self.expr(guard);
                    }
                    every_arm &= self.operand(arm.body);
                }
                head || every_arm
            }
            ExprKind::Dead
            | ExprKind::PackedArray(_)
            | ExprKind::Local { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Assign { .. }
            | ExprKind::Cast { .. }
            | ExprKind::Call { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::FieldAccess { .. }
            | ExprKind::Index { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::VariantConstruct { .. }
            | ExprKind::EnumConstruct { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::VariantPayload { .. } => {
                let mut operands = Vec::new();
                body.for_each_child(NodeRef::Expr(e), |child| {
                    let NodeRef::Expr(operand) = child else {
                        unreachable!("an operand is an expression");
                    };
                    operands.push(operand);
                });
                self.in_order(operands)
            }
        }
    }

    /// Whether every path through operands evaluated one after another passes
    /// a marker: one of them covers, and none ahead of it can leave first.
    fn in_order(&mut self, operands: Vec<ExprId>) -> bool {
        let mut covered = false;
        let mut escaped = false;
        for operand in operands {
            // Visited whatever the answer, so the runs under it are recorded.
            let covers = self.expr(operand);
            covered |= covers && !escaped;
            escaped = escaped || (!covered && node_escapes(self.body, NodeRef::Expr(operand)));
        }
        covered
    }

    /// Whether every path through a branch passes a marker: through the part
    /// every path runs (`head`), or through each arm. A missing `otherwise`
    /// falls through without entering an arm, and a `head` that can leave
    /// ends a path before any.
    fn branches(
        &mut self,
        head: Operand,
        arms: impl Iterator<Item = BlockId>,
        otherwise: Option<BlockId>,
    ) -> bool {
        let leaves = head
            .as_expr()
            .is_some_and(|e| node_escapes(self.body, NodeRef::Expr(e)));
        let head = self.operand(head);
        let mut every_arm = otherwise.is_some() && !leaves;
        for arm in arms.chain(otherwise) {
            every_arm &= self.block(arm);
        }
        head || every_arm
    }
}

/// Whether control can leave the statements `stmts` other than by falling off
/// their end. A `return` always can. A `break` or `continue` only does when its
/// target — a label, or the nearest enclosing loop — is outside, which the
/// statements' own labels and loop depth decide.
pub(super) fn control_escapes(body: &Body, stmts: &[StmtId]) -> bool {
    stmts.iter().any(|&s| node_escapes(body, NodeRef::Stmt(s)))
}

/// [`control_escapes`] for one node.
fn node_escapes(body: &Body, node: NodeRef) -> bool {
    escapes_from(body, node, &mut Vec::new(), 0)
}

fn escapes_from<'a>(
    body: &'a Body,
    node: NodeRef,
    labels: &mut Vec<&'a str>,
    loops: usize,
) -> bool {
    let scoped = |labels: &mut Vec<&'a str>, label: &'a str, block, loops| {
        labels.push(label);
        let out = escapes_from(body, NodeRef::Block(block), labels, loops);
        labels.pop();
        out
    };
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::Return { .. } => return true,
            StmtKind::Continue => return loops == 0,
            StmtKind::Break { label, .. } => match label {
                None => return loops == 0,
                Some(l) if !labels.contains(&l.as_str()) => return true,
                Some(_) => {}
            },
            StmtKind::Loop { body: b } => {
                return escapes_from(body, NodeRef::Block(*b), labels, loops + 1);
            }
            StmtKind::LabeledBlock { label, block, .. } => {
                return scoped(labels, label, *block, loops);
            }
            _ => {}
        },
        NodeRef::Expr(e) => {
            if let ExprKind::LabeledBlock { label, block, .. } = &body.exprs[e].kind {
                return scoped(labels, label, *block, loops);
            }
        }
        _ => {}
    }
    let mut escaped = false;
    body.for_each_child(node, |c| {
        escaped = escaped || escapes_from(body, c, labels, loops);
    });
    escaped
}

/// The functions `entries` do not reach through `edges`, indexed by store
/// position: every path into one passes a site `edges` leaves out. `edges`
/// names what a function calls from the sites that count.
///
/// Over the sites no cold marker covers, it answers the cold
/// functions: whatever runs in one runs only once a cold path is taken.
pub(super) fn unreached_through<'a, Callees: IntoIterator<Item = &'a FuncId>>(
    project: &NirPackage,
    entries: &IndexSet<usize>,
    edges: impl Fn(usize) -> Callees,
) -> Vec<bool> {
    let mut reached = vec![false; project.functions.len()];
    for &entry in entries {
        reached[entry] = true;
    }
    let mut work: Vec<usize> = entries.iter().copied().collect();
    while let Some(caller) = work.pop() {
        for callee in edges(caller) {
            if !reached[callee.index()] {
                reached[callee.index()] = true;
                work.push(callee.index());
            }
        }
    }
    reached.into_iter().map(|reached| !reached).collect()
}

/// What one body runs cold, and what it calls outside that.
#[derive(Debug, Default, PartialEq)]
pub(super) struct BodyHeat {
    /// Every expression in a cold run.
    pub(super) cold: IndexSet<ExprId>,
    /// The callees of the sites no cold marker covers.
    pub(super) hot_callees: IndexSet<FuncId>,
}

impl BodyHeat {
    pub(super) fn of(func: &NirFunction, markers: MarkerBuiltins) -> Self {
        let Some(body) = func.body.as_ref().filter(|_| !func.is_dead) else {
            return Self::default();
        };
        let cold = RareRuns::of(body, markers, Rarity::Cold).exprs(body);
        let mut hot_callees = IndexSet::default();
        body.for_each_reachable_node(|node| {
            if let NodeRef::Expr(e) = node
                && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
                && !cold.contains(&e)
            {
                hot_callees.insert(*func_id);
            }
        });
        Self { cold, hot_callees }
    }
}

/// The cold functions, by [`unreached_through`] over a fresh walk of the bodies.
pub(super) fn cold_functions_of(
    project: &NirPackage,
    entries: &IndexSet<usize>,
    markers: MarkerBuiltins,
) -> Vec<bool> {
    let heat: Vec<_> = project
        .functions
        .iter()
        .map(|f| BodyHeat::of(&f.borrow(), markers))
        .collect();
    unreached_through(project, entries, |caller| &heat[caller].hot_callees)
}

/// [`is_pure_expr`] for an operand: a promoted constant is pure.
pub(super) fn is_pure_operand(body: &Body, op: Operand) -> bool {
    op.as_expr().is_none_or(|e| is_pure_expr(body, e))
}

/// Binary ops that are pure and total (cannot trap, no side effects), so an
/// instance can be computed early or once. `Div` / `Mod` are excluded: they
/// trap on a zero divisor.
pub(super) fn is_hoistable_binop(op: NirBinaryOp) -> bool {
    matches!(
        op,
        NirBinaryOp::Add
            | NirBinaryOp::Sub
            | NirBinaryOp::Mul
            | NirBinaryOp::Eq
            | NirBinaryOp::NotEq
            | NirBinaryOp::NotIdentical
            | NirBinaryOp::Lt
            | NirBinaryOp::LtEq
            | NirBinaryOp::Gt
            | NirBinaryOp::GtEq
            | NirBinaryOp::And
            | NirBinaryOp::Or
            | NirBinaryOp::BitAnd
            | NirBinaryOp::BitOr
            | NirBinaryOp::BitXor
            | NirBinaryOp::Shl
            | NirBinaryOp::Shr
    )
}

/// Unary ops that are pure and total, the unary counterpart of
/// [`is_hoistable_binop`]. `Deref` and the reference constructors are not
/// arithmetic.
pub(super) fn is_hoistable_unop(op: NirUnaryOp) -> bool {
    matches!(op, NirUnaryOp::Neg | NirUnaryOp::Not | NirUnaryOp::BitNot)
}

/// What a pure expression computes, by shape: its locals as the caller maps
/// them, the fields read off them, and total arithmetic over those. Two equal
/// shapes are one value where nothing between them writes what they read.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum PureShape {
    Local(u32),
    Value(u32),
    Constant(ConstIdentity),
    Field(Box<Self>, u32),
    Unary(u8, Box<Self>),
    Binary(u8, Box<Self>, Box<Self>),
    Cast(TypeId, Box<Self>),
}

impl PureShape {
    /// The shape of `op`, with `local` giving each `Local` leaf's, or `None`
    /// where some part is not one.
    pub(super) fn of(
        body: &Body,
        op: Operand,
        local: &mut impl FnMut(u32) -> Option<Self>,
    ) -> Option<Self> {
        let e = match op {
            Operand::Expr(e) => e,
            Operand::Value(v) => {
                return Some(
                    body.values
                        .constant_identity(v)
                        .map_or(Self::Value(v.index()), Self::Constant),
                );
            }
        };
        let mut sub = |op: Operand| Self::of(body, op, local).map(Box::new);
        Some(match &body.exprs[e].kind {
            ExprKind::Local { index, .. } => return local(*index),
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => Self::Field(sub(*expr)?, *field_index),
            ExprKind::Binary { left, op, right } if is_hoistable_binop(*op) => {
                Self::Binary(*op as u8, sub(*left)?, sub(*right)?)
            }
            ExprKind::Unary { op, expr } if is_hoistable_unop(*op) => {
                Self::Unary(*op as u8, sub(*expr)?)
            }
            ExprKind::Cast { expr, target_type } => Self::Cast(*target_type, sub(*expr)?),
            _ => return None,
        })
    }

    /// How many nodes the shape holds.
    pub(super) fn size(&self) -> usize {
        match self {
            Self::Local(_) | Self::Value(_) | Self::Constant(..) => 1,
            Self::Field(inner, _) | Self::Unary(_, inner) | Self::Cast(_, inner) => {
                1 + inner.size()
            }
            Self::Binary(_, l, r) => 1 + l.size() + r.size(),
        }
    }

    /// The locals the shape reads.
    pub(super) fn locals(&self, out: &mut Vec<u32>) {
        match self {
            Self::Local(index) => out.push(*index),
            Self::Value(_) | Self::Constant(..) => {}
            Self::Field(inner, _) | Self::Unary(_, inner) | Self::Cast(_, inner) => {
                inner.locals(out);
            }
            Self::Binary(_, l, r) => {
                l.locals(out);
                r.locals(out);
            }
        }
    }
}

/// What the `List` or `String` literal `e`, or a newtype's, holds in `field`.
pub(crate) fn seq_literal_field(
    body: &Body,
    type_table: &TypeTable,
    e: ExprId,
    field: SeqField,
) -> Option<Operand> {
    let ExprKind::StructLiteral {
        struct_type,
        fields,
        ..
    } = &body.exprs[e].kind
    else {
        return None;
    };
    if !type_table.is_seq_container(type_table.representation_head(*struct_type)) {
        return None;
    }
    fields
        .iter()
        .find(|f| f.field_index == field.index())
        .map(|f| f.value)
}

/// What `S { f: v, .. }.f` at `field_access` projects, when the receiver is the
/// literal itself and every other field is pure — so dropping the struct with it
/// discards no side effect.
pub(super) fn projected_const_field(body: &Body, field_access: ExprId) -> Option<Operand> {
    let ExprKind::FieldAccess {
        expr, field_index, ..
    } = &body.exprs[field_access].kind
    else {
        return None;
    };
    let ExprKind::StructLiteral { fields, .. } = &body.exprs[expr.as_expr()?].kind else {
        return None;
    };
    let mut projected = None;
    for f in fields {
        if f.field_index == *field_index {
            projected = Some(f.value);
        } else if !is_pure_operand(body, f.value) {
            return None;
        }
    }
    projected
}

/// True when the expression has no observable effect *and cannot trap* — the
/// predicate for a pass that *deletes* an expression, where dropping a `100 / x`
/// would erase a trap the program is entitled to. [`is_pure_expr`] stays
/// trap-agnostic for reordering and CSE. With a type table a `FieldAccess` on a
/// non-null receiver is non-trapping; pass `None` to stay conservative.
pub(super) fn is_pure_nontrapping_expr_typed(
    body: &Body,
    id: ExprId,
    types: Option<&TypeTable>,
) -> bool {
    is_pure_expr(body, id) && !mod_ref::ModRef::of_expr_typed(body, id, types).may_trap
}

/// [`is_pure_nontrapping_expr_typed`] for an operand.
pub(super) fn is_pure_nontrapping_operand_typed(
    body: &Body,
    op: Operand,
    types: Option<&TypeTable>,
) -> bool {
    match op {
        Operand::Expr(e) => is_pure_nontrapping_expr_typed(body, e, types),
        Operand::Value(v) => !body.values.may_trap(v),
    }
}

/// True when the expression at `id` and every sub-expression has no observable
/// effect. The arena counterpart of `elide_local::is_pure_expr`; the two must
/// agree, since both gate the same rewrites.
pub(super) fn is_pure_expr(body: &Body, id: ExprId) -> bool {
    match &body.exprs[id].kind {
        ExprKind::PackedArray(_)
        | ExprKind::Local { .. }
        | ExprKind::GlobalVarGet { .. }
        | ExprKind::EnumConstruct { .. } => true,
        ExprKind::Binary { left, right, .. } => {
            is_pure_operand(body, *left) && is_pure_operand(body, *right)
        }
        ExprKind::Unary { expr: inner, .. } => is_pure_operand(body, *inner),
        ExprKind::Cast { expr: inner, .. }
        | ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::VariantTag { expr: inner }
        | ExprKind::VariantTest { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. } => is_pure_operand(body, *inner),
        ExprKind::Index { expr: e, index: i } => {
            is_pure_operand(body, *e) && is_pure_operand(body, *i)
        }
        ExprKind::StructLiteral { fields, .. } => {
            fields.iter().all(|f| is_pure_operand(body, f.value))
        }
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
            elements.iter().all(|&e| is_pure_operand(body, e))
        }
        ExprKind::VariantConstruct { payload, .. } => is_pure_operand(body, *payload),
        ExprKind::ClosureToCanonical { functor, .. } => is_pure_operand(body, *functor),
        ExprKind::LabeledBlock { block, .. } => is_pure_block(body, *block),
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            condition.as_expr().is_none_or(|e| is_pure_expr(body, e))
                && is_pure_block(body, *then_branch)
                && else_branch.is_none_or(|b| is_pure_block(body, b))
        }
        // Calls, mutations, closures, control-flow exits, and anything that
        // could suspend are conservatively impure.
        _ => false,
    }
}

fn is_pure_block(body: &Body, block: BlockId) -> bool {
    body.blocks[block]
        .stmts
        .iter()
        .all(|s| match &body.stmts[*s].kind {
            StmtKind::Expr(e) => is_pure_operand(body, *e),
            StmtKind::Let { value, .. } => value.is_none_or(|value| is_pure_operand(body, value)),
            _ => false,
        })
}

// ---------------------------------------------------------------------------
// Per-node trap taxonomy
// ---------------------------------------------------------------------------
//
// Which operation traps is listed once, on the operation itself
// (`NirBinaryOp::may_trap`, `NirUnaryOp::may_trap`, `ValuePool::may_trap`), so
// no two passes reasoning about trap preservation can drift apart — an earlier
// trap-deletion P0 was exactly that. These answer per node what
// `mod_ref::ModRef::may_trap` accumulates recursively.

/// [`NirUnaryOp::may_trap`] knowing the operand: `*&x` reads `x` back, and a
/// reference just taken is never null.
pub(super) fn unary_may_trap(body: &Body, op: NirUnaryOp, operand: Operand) -> bool {
    op.may_trap()
        && !operand.as_expr().is_some_and(|e| {
            matches!(
                body.exprs[e].kind,
                ExprKind::Unary {
                    op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                    ..
                }
            )
        })
}

/// Whether a promoted value in one of `node`'s own operand slots may trap. A
/// value has no skeleton node, so a walk over nodes meets its trap here, at the
/// node holding it; one that asks only [`expr_node_may_trap`] loses `1 / 0`
/// once promotion freezes it into the pool.
pub(super) fn operand_values_may_trap(body: &Body, node: NodeRef) -> bool {
    let mut may_trap = false;
    body.for_each_operand(node, |op| {
        may_trap |= op.as_value().is_some_and(|v| body.values.may_trap(v));
    });
    may_trap
}

/// Whether the expression *node* at `id` — its own operation only, not its
/// children — may trap. The recursive trap of a whole subtree is
/// `mod_ref::ModRef::of_expr(..).may_trap`; this is the per-node contribution
/// a walker consults while it recurses itself.
///
/// A `FieldAccess` traps only on a null receiver, and every type a field access
/// can name is a non-null heap value in NIR — a struct, a tuple, a reference, or
/// a generic struct instance (a cell / `List` / user generic). `Option` is the
/// one nullable type, and it is read via `VariantPayload`, never `FieldAccess`;
/// its null niche is a WIR representation, chosen after the NIR optimizer has
/// run. An affine place a move emptied holds null too. Each read of one stands
/// behind an `is_moved` test, so only what takes a read out of its branch asks
/// about that, of [`EmptiableLocals`].
/// Provable only with a type table.
pub(super) fn field_receiver_nonnull(
    body: &Body,
    types: Option<&TypeTable>,
    receiver: Operand,
) -> bool {
    let Some(types) = types else {
        return false;
    };
    let ty = body.operand_type(receiver);
    matches!(
        types.get_pruned(ty),
        Some(
            ResolvedType::Struct { .. }
                | ResolvedType::Tuple(_)
                | ResolvedType::Ref(_)
                | ResolvedType::MutRef(_),
        )
    )
}

/// Without a type table `FieldAccess` is conservatively trap-capable.
pub(super) fn expr_node_may_trap(body: &Body, id: ExprId) -> bool {
    expr_node_may_trap_typed(body, id, None)
}

/// [`expr_node_may_trap`], with a type table to settle a field read.
pub(super) fn expr_node_may_trap_typed(body: &Body, id: ExprId, types: Option<&TypeTable>) -> bool {
    match &body.exprs[id].kind {
        ExprKind::Binary { op, .. } => op.may_trap(),
        ExprKind::Unary { op, expr } => unary_may_trap(body, *op, *expr),
        ExprKind::FieldAccess { expr, .. } => !field_receiver_nonnull(body, types, *expr),
        // Heap projections on a possibly-null (or case-mismatched, or short)
        // receiver.
        ExprKind::Index { .. }
        | ExprKind::VariantTag { .. }
        | ExprKind::VariantTest { .. }
        | ExprKind::VariantPayload { .. } => true,
        // A callee may trap (`panic`, OOB index, division, `unreachable`).
        ExprKind::Call { .. } | ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => true,
        // A store traps exactly where reading its target would, and the target
        // is a child node that answers for itself.
        ExprKind::Assign { .. }
        // Pure value ops, constructors, constant leaves, global reads/writes,
        // and control-flow (whose sub-trees carry their own traps). Every cast
        // is total: a float saturates into an integer, and a cast between
        // non-numeric types is a representation no-op, never a `ref.cast`.
        | ExprKind::Cast { .. }
        | ExprKind::GlobalVarGet { .. }
        | ExprKind::GlobalVarSet { .. }
        | ExprKind::Local { .. }
        | ExprKind::PackedArray(_)
        | ExprKind::EnumConstruct { .. }
        | ExprKind::StructLiteral { .. }
        | ExprKind::TupleLiteral { .. }
        | ExprKind::ArrayLiteral { .. }
        | ExprKind::VariantConstruct { .. }
        | ExprKind::ClosureToCanonical { .. }
        | ExprKind::LabeledBlock { .. }
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Switch { .. }
        | ExprKind::Dead => false,
    }
}

// ---------------------------------------------------------------------------
// Mutated-root queries — the canonical "which locals may a subtree mutate"
// facility.
// ---------------------------------------------------------------------------

/// Flow-insensitive `&mut`-alias map: per `&mut`-typed local, the function locals
/// its reference may point into. Built in one walk plus a fixpoint over
/// ref-to-ref copies; every other shape leaves the provenance unknown, so a write
/// may hit any `mut_referenced` local. A mut-ref parameter aliases nothing — a caller
/// cannot hold a reference into this frame's fresh locals.
#[derive(Debug, Default)]
pub(super) struct MutRefAliases {
    entries: hashmap::IndexMap<u32, AliasEntry>,
    /// Locals whose storage some `&mut` may alias — the conservative target
    /// set for writes through an unknown-provenance reference.
    mut_referenced: IndexSet<u32>,
}

#[derive(Debug, Default)]
struct AliasEntry {
    roots: IndexSet<u32>,
    copies: IndexSet<u32>,
    unknown: bool,
    saw_def: bool,
}

/// Root of a written-through place chain (an `Assign` target's receiver).
pub(super) enum WriteRoot {
    /// Chain bottoms out at a local (derefs of ref locals resolve through
    /// [`MutRefAliases`]).
    Local(u32),
    /// Chain passed a deref of a non-place (a call result, a ref stored in an
    /// aggregate): the written storage may belong to any `&mut`-referenced local.
    Aliased,
    /// Fresh temporary storage (a literal receiver, no deref): mutating it
    /// cannot touch a named local.
    Temp,
}

pub(super) fn write_root(body: &Body, e: ExprId, derefed: bool) -> WriteRoot {
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => WriteRoot::Local(*index),
        ExprKind::Unary {
            op: NirUnaryOp::Deref,
            expr: inner,
        } => match inner.as_expr() {
            Some(ie) => write_root(body, ie, true),
            None => WriteRoot::Aliased,
        },
        // Below a deref, a projection reads the reference out of an aggregate.
        ExprKind::FieldAccess { .. } | ExprKind::VariantPayload { .. } | ExprKind::Index { .. }
            if derefed =>
        {
            WriteRoot::Aliased
        }
        // `*&place` is the place itself.
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } => match inner.as_expr() {
            Some(ie) => write_root(body, ie, false),
            None => WriteRoot::Temp,
        },
        ExprKind::Cast { expr: inner, .. }
        | ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. }
        | ExprKind::Index { expr: inner, .. } => match inner.as_expr() {
            Some(ie) => write_root(body, ie, derefed),
            None if derefed => WriteRoot::Aliased,
            None => WriteRoot::Temp,
        },
        _ if derefed => WriteRoot::Aliased,
        _ => WriteRoot::Temp,
    }
}

impl MutRefAliases {
    /// Build the alias map for one function body. `locals` is the owning
    /// function's local table; locals `0..param_count` are its parameters
    /// (the layout `wir_build` also relies on).
    pub(super) fn of_body(
        body: &Body,
        locals: &[NirLocal],
        param_count: usize,
        type_table: &TypeTable,
    ) -> Self {
        let mut map = Self::default();
        for (i, l) in locals.iter().enumerate().skip(param_count) {
            if type_table.is_mut_ref(l.type_id) {
                map.entries.entry(i as u32).or_default();
            }
        }
        let mut mut_ref_locals: IndexSet<u32> = IndexSet::default();
        map.build_walk(body, NodeRef::Block(body.root()), &mut mut_ref_locals);
        // A ref-typed local with no recognized definition (a pattern binding,
        // an engine-synthesized slot) has unknown provenance.
        for e in map.entries.values_mut() {
            if !e.saw_def {
                e.unknown = true;
            }
        }
        // Fixpoint over ref-to-ref copies.
        loop {
            let mut changed = false;
            let keys: Vec<u32> = map.entries.keys().copied().collect();
            for k in &keys {
                let copies: Vec<u32> = map.entries[k].copies.iter().copied().collect();
                for c in copies {
                    let Some(src) = map.entries.get(&c) else {
                        continue;
                    };
                    let add_roots: Vec<u32> = src.roots.iter().copied().collect();
                    let add_unknown = src.unknown;
                    let e = map.entries.get_mut(k).expect("key from entries");
                    for r in add_roots {
                        changed |= e.roots.insert(r);
                    }
                    if add_unknown && !e.unknown {
                        e.unknown = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        // Storage reachable through a `&mut`-referenced ref local is too.
        for r in mut_ref_locals {
            if let Some(e) = map.entries.get(&r) {
                let roots: Vec<u32> = e.roots.iter().copied().collect();
                for root in roots {
                    map.mut_referenced.insert(root);
                }
            }
        }
        map
    }

    fn build_walk(&mut self, body: &Body, node: NodeRef, mut_ref_locals: &mut IndexSet<u32>) {
        match node {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } = &body.stmts[s].kind
                {
                    self.classify_def(body, *local_index, *value);
                }
            }
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Assign { target, value } => {
                    if let ExprKind::Local { index, .. } = &body.exprs[*target].kind {
                        self.classify_def(body, *index, *value);
                    }
                }
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: inner,
                } => {
                    if let Some(ie) = inner.as_expr() {
                        self.record_mut_ref_target(body, ie, mut_ref_locals);
                    }
                }
                ExprKind::Call { args, .. } => {
                    for arg in args {
                        if arg.is_mut
                            && let Some(ae) = arg.expr.as_expr()
                        {
                            self.record_mut_ref_target(body, ae, mut_ref_locals);
                        }
                    }
                }
                _ => {}
            },
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
        body.for_each_child(node, |c| self.build_walk(body, c, mut_ref_locals));
    }

    /// Record the storage a `&mut place` (or `mut`-flagged argument) may
    /// alias: a plain local root goes into `mut_referenced`; a chain through a ref
    /// local defers to that local's resolved roots (`mut_ref_locals`).
    fn record_mut_ref_target(
        &mut self,
        body: &Body,
        e: ExprId,
        mut_ref_locals: &mut IndexSet<u32>,
    ) {
        if let WriteRoot::Local(root) = write_root(body, e, false) {
            if self.entries.contains_key(&root) {
                mut_ref_locals.insert(root);
            } else {
                self.mut_referenced.insert(root);
            }
        }
    }

    fn classify_def(&mut self, body: &Body, local: u32, value: Operand) {
        if !self.entries.contains_key(&local) {
            return;
        }
        enum Def {
            Root(u32),
            Copy(u32),
            Unknown,
        }
        let def = match value.as_expr().map(|ve| &body.exprs[ve].kind) {
            Some(ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            }) => match inner.as_expr().map(|ie| write_root(body, ie, false)) {
                Some(WriteRoot::Local(root)) => {
                    if self.entries.contains_key(&root) {
                        Def::Copy(root)
                    } else {
                        Def::Root(root)
                    }
                }
                Some(WriteRoot::Temp | WriteRoot::Aliased) | None => Def::Unknown,
            },
            Some(ExprKind::Local { index, .. }) => Def::Copy(*index),
            Some(_) | None => Def::Unknown,
        };
        let e = self.entries.get_mut(&local).expect("checked above");
        e.saw_def = true;
        match def {
            Def::Root(r) => {
                e.roots.insert(r);
            }
            Def::Copy(r) => {
                e.copies.insert(r);
            }
            Def::Unknown => e.unknown = true,
        }
    }

    /// Invoke `sink` with `root` plus every local the stored `&mut` in `root`
    /// may point into (all of `mut_referenced` for unknown provenance).
    fn expand(&self, root: u32, sink: &mut impl FnMut(u32)) {
        sink(root);
        if let Some(e) = self.entries.get(&root) {
            for &r in &e.roots {
                sink(r);
            }
            if e.unknown {
                for &b in &self.mut_referenced {
                    sink(b);
                }
            }
        }
    }
}

/// One mutation of a local root: a whole-value rebind (`x = v`) or a write
/// into storage the root owns or aliases (field / index / payload / deref
/// store, `&mut` escape, mutating callee channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum RootMutation {
    Rebind(u32),
    Through(u32),
}

impl RootMutation {
    pub(super) fn local(self) -> u32 {
        match self {
            RootMutation::Rebind(l) | RootMutation::Through(l) => l,
        }
    }
}

fn is_mut_ref_typed(body: &Body, e: ExprId, type_table: &TypeTable) -> bool {
    type_table.is_mut_ref(body.exprs[e].type_id)
}

/// Report every local root the node `id` itself may mutate, the caller's walk
/// driving traversal into children. The one shared witness→root dispatch, with a
/// single bodyless-callee fallback: an argument's declared `mut` bit, and a
/// receiver's type.
pub(super) fn for_each_mutated_root(
    body: &Body,
    id: ExprId,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
    sink: &mut impl FnMut(RootMutation),
) {
    mutated_roots_besides(body, id, None, type_table, oracle, aliases, sink);
}

/// [`for_each_mutated_root`], leaving out every write made through the local
/// `through` where one is named.
fn mutated_roots_besides(
    body: &Body,
    id: ExprId,
    through: Option<u32>,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
    sink: &mut impl FnMut(RootMutation),
) {
    let expand = |sink: &mut dyn FnMut(RootMutation), root: u32| {
        if through != Some(root) {
            aliases.expand(root, &mut |r| sink(RootMutation::Through(r)));
        }
    };
    let through_storage = |sink: &mut dyn FnMut(RootMutation), e: ExprId| {
        // A rootless chain here is a fresh temporary (a struct literal
        // receiver, say): mutating it cannot touch a named local.
        if let Some(root) = storage_root(body, e) {
            expand(sink, root);
        }
    };
    expr_witnesses(body, id, oracle, &mut |w| match w {
        Witness::Rebind(l) => sink(RootMutation::Rebind(l)),
        Witness::Write(inner) => {
            let Some(ie) = inner.as_expr() else {
                return;
            };
            match write_root(body, ie, false) {
                WriteRoot::Local(root) => expand(sink, root),
                WriteRoot::Aliased => {
                    for &b in &aliases.mut_referenced {
                        sink(RootMutation::Through(b));
                    }
                }
                WriteRoot::Temp => {}
            }
        }
        Witness::MutRef(e) => through_storage(sink, e),
        Witness::CalleeArg {
            expr,
            verdict,
            is_mut,
        } => {
            if verdict.unwrap_or(is_mut) {
                through_storage(sink, expr);
            }
        }
        Witness::Receiver { expr, verdict } => {
            if verdict.unwrap_or_else(|| is_mut_ref_typed(body, expr, type_table)) {
                through_storage(sink, expr);
            }
        }
        Witness::IndirectArg(e) => {
            if is_mut_ref_typed(body, e, type_table) {
                through_storage(sink, e);
            }
        }
    });
}

/// Every mutation of a local root anywhere in the subtree at `node`, on any
/// path. [`super::writes::Summaries`] adds what a store through an alias or a
/// call may change.
pub(super) fn for_each_mutation_under(
    body: &Body,
    node: NodeRef,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
    sink: &mut impl FnMut(RootMutation),
) {
    mutations_under_besides(body, node, None, type_table, oracle, aliases, sink);
}

/// Whether anything in the subtree at `node` mutates `root` other than
/// through the local `through`.
pub(super) fn mutates_besides(
    body: &Body,
    node: NodeRef,
    root: u32,
    through: u32,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
) -> bool {
    let mut mutates = false;
    mutations_under_besides(
        body,
        node,
        Some(through),
        type_table,
        oracle,
        aliases,
        &mut |rm| {
            mutates |= rm.local() == root;
        },
    );
    mutates
}

/// [`for_each_mutation_under`], leaving out every write made through the
/// local `through` where one is named.
fn mutations_under_besides(
    body: &Body,
    node: NodeRef,
    through: Option<u32>,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
    sink: &mut impl FnMut(RootMutation),
) {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if let NodeRef::Expr(e) = n {
            mutated_roots_besides(body, e, through, type_table, oracle, aliases, sink);
        }
        body.for_each_child(n, |c| stack.push(c));
    }
}

/// Whether WIR will expect a value from `block`'s tail. Walks the parent map,
/// which is bounded by tree depth.
pub(super) fn block_yields_value(engine: &Engine, block: BlockId) -> bool {
    node_yields_value(engine, NodeRef::Block(block))
}

/// Whether `op` is the operand slot `node` sits in.
fn operand_is(op: Operand, node: NodeRef) -> bool {
    matches!((op.as_expr(), node), (Some(e), NodeRef::Expr(n)) if e == n)
}

fn node_yields_value(engine: &Engine, node: NodeRef) -> bool {
    let Some(parent) = engine.parent_of(node) else {
        return false;
    };
    // WIR sizes a value region from the owning expression's own type, so a
    // branch of a non-unit one yields whether or not anything reads it. A
    // unit-typed owner still yields where its own position recovers a value,
    // which is what the walk answers. One of type `!` yields nowhere.
    let inherits = |pe| match engine.body.exprs[pe].type_id {
        TypeTable::NEVER => false,
        TypeTable::UNIT => node_yields_value(engine, NodeRef::Expr(pe)),
        _ => true,
    };
    match parent {
        NodeRef::Expr(pe) => match &engine.body.exprs[pe].kind {
            ExprKind::LabeledBlock { .. } => inherits(pe),
            // What a branching construct tests is read whatever the construct
            // yields; only what it selects among inherits its position. A
            // scrutinee read as a branch is what strips an `if` condition of
            // its value and leaves the branch reading nothing.
            ExprKind::If { condition, .. } => operand_is(*condition, node) || inherits(pe),
            ExprKind::Switch { scrutinee, .. } => operand_is(*scrutinee, node) || inherits(pe),
            // A `Match` holds its arm bodies as operands too, so the tested
            // operand is whatever is not one of them — the scrutinee or a guard.
            ExprKind::Match { arms, .. } => {
                !arms.iter().any(|arm| operand_is(arm.body, node)) || inherits(pe)
            }
            _ => true,
        },
        NodeRef::Stmt(ps) => match &engine.body.stmts[ps].kind {
            StmtKind::Let { .. }
            | StmtKind::LetDestructure { .. }
            | StmtKind::Return { value: Some(_) }
            | StmtKind::Break { value: Some(_), .. } => true,
            StmtKind::Expr(_) => node_yields_value(engine, NodeRef::Stmt(ps)),
            StmtKind::If { .. } => match node {
                NodeRef::Expr(_) => true,
                NodeRef::Block(_) => node_yields_value(engine, NodeRef::Stmt(ps)),
                NodeRef::Stmt(_) | NodeRef::Pat(_) => false,
            },
            StmtKind::Loop { .. }
            | StmtKind::LabeledBlock { .. }
            | StmtKind::Break { value: None, .. }
            | StmtKind::Return { value: None }
            | StmtKind::Continue => false,
        },
        NodeRef::Block(pb) => {
            let NodeRef::Stmt(s) = node else {
                return false;
            };
            engine.body.blocks[pb].stmts.last() == Some(&s)
                && node_yields_value(engine, NodeRef::Block(pb))
        }
        NodeRef::Pat(_) => false,
    }
}

/// `node` and every ancestor up to the body root, innermost first.
pub(super) fn ancestors<'e>(
    engine: &'e Engine,
    node: NodeRef,
) -> impl Iterator<Item = NodeRef> + 'e {
    std::iter::successors(Some(node), |&n| engine.parent_of(n))
}

/// What `accept` makes of the `let` that binds `local` and the value it binds,
/// where that `let` is the local's one version. `accept` runs first: asking for
/// the one version walks the local's reads.
pub(super) fn bound_once<T>(
    engine: &mut Engine,
    local: u32,
    accept: impl FnOnce(&Engine, StmtId, Operand) -> Option<T>,
) -> Option<T> {
    let def = engine.local_def(local)?;
    let StmtKind::Let {
        value: Some(value), ..
    } = engine.body.stmts[def].kind
    else {
        return None;
    };
    let accepted = accept(engine, def, value)?;
    engine.local_has_one_version(local).then_some(accepted)
}

/// Build a `Local` read expression for `index`.
pub(super) fn local_read(engine: &mut Engine, index: u32, span: Span) -> Operand {
    let ty = engine.locals()[index as usize].type_id;
    let name = engine.local_name(index);
    let e = engine.alloc_expr(ExprKind::Local { index, name }, ty, span);
    Operand::Expr(e)
}

/// The local `node` binds and the value it binds to it: `let dst = value` or
/// `dst = value`. The one reader of the copy shape every alias collector asks
/// about, so they cannot drift apart over which statements count.
pub(crate) fn copy_edge(body: &Body, node: NodeRef) -> Option<(u32, Operand)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    use crate::nir_arena::{BlockNode, StmtNode};
    use crate::type_table::TypeTable;

    /// A block no longer in the tree may still list a statement whose
    /// expression a rewrite moved to where its value is read.
    #[test]
    fn an_orphaned_block_discards_nothing() {
        let mut body = Body::empty();
        let expr = body.exprs.push(ExprNode {
            kind: ExprKind::Dead,
            type_id: TypeTable::I32,
            span: Span::default(),
        });
        let read = |kind| StmtNode {
            kind,
            span: Span::default(),
        };
        let value = Operand::Expr(expr);
        let dropped = body.stmts.push(read(StmtKind::Expr(value)));
        let tail = body.stmts.push(read(StmtKind::Expr(value)));
        body.blocks.push(BlockNode {
            stmts: vec![dropped, tail],
            span: Span::default(),
        });
        let returned = body
            .stmts
            .push(read(StmtKind::Return { value: Some(value) }));
        let root = body.blocks.push(BlockNode {
            stmts: vec![returned],
            span: Span::default(),
        });
        body.set_root(root);
        assert!(discarded_exprs(&body).is_empty());
    }
}
