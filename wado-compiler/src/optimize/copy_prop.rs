//! Copy propagation for Wado NIR: eliminates a trivial `let x = y`,
//! `let x = &y`, `let x = &mut y`, or a copy of a promoted operand by
//! propagating the source to every use of the target. `can_propagate_copy` holds
//! the safety gates. Runs as a [`Rule`] whose `apply_block` fires at the body
//! root and drives the analyse/substitute fixpoint to convergence in one shot.

use std::cell::Cell;
use std::cmp::Ordering;

use cranelift_entity::EntityRef;

use crate::compiler_trace;
use crate::graph::DisjointSets;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::nir::{FuncId, FuncParts, NirLocal, NirUnaryOp};
use crate::nir_arena::{
    BlockId, Body, ExprId, ExprKind, NodeRef, Operand, PatId, PatKind, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueId;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::arena_query::{
    MutRefAliases, RootMutation, for_each_mutated_root, for_each_mutation_under, mutates_besides,
    operand_read_locals, promoted_reads_at,
};
use super::gate::{FunctionGate, GatedPass};
use super::value_copy::mutation::MutationOracle;
use crate::optimize::arena_query::{
    bare_promoted_local, buried_promoted_reads, promoted_local_reads, reachable_nodes,
};
use crate::optimize::heap_effect::{
    FrameParam, HeapEffects, HeapEffectsCache, LazyHeapFrame, field_path,
};
use crate::optimize::value_copy::mutation::build_param_mut;

#[derive(Debug, Clone)]
struct CopyBinding {
    target_local: u32,
    source: CopySource,
    type_id: TypeId,
    /// Whether the source value is stable across the target's scope: never
    /// mutated — by assignment, `&mut`, or through a [`MutRefAliases`] alias —
    /// after the binding in its block, with every read of the target after it, a
    /// backward read crossing a loop iteration. So a source reassigned elsewhere
    /// in the function still propagates. Always `true` for a promoted value.
    source_scope_stable: bool,
    /// Whether [`substitute_promoted_reads`] can rewrite every promoted read of
    /// the target: each fills its slot whole (`Opaque(Local target)`), and the
    /// source is one an operand slot can hold — a pooled value, or a bare local
    /// it mints a read node for.
    promoted_reads_substitutable: bool,
}

impl CopySource {
    /// The source local index for the index-bearing sources; `None` for a
    /// promoted-value source (always stable — a pooled `ValueId` is immutable).
    fn local_index(&self) -> Option<u32> {
        match self {
            CopySource::Local { index, .. }
            | CopySource::Ref { index, .. }
            | CopySource::MutRef { index, .. } => Some(*index),
            CopySource::RefProjection { root_local, .. } => Some(*root_local),
            CopySource::Promoted(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
enum CopySource {
    Local {
        index: u32,
        name: String,
    },
    Ref {
        index: u32,
        name: String,
        inner_type_id: TypeId,
    },
    MutRef {
        index: u32,
        name: String,
        inner_type_id: TypeId,
    },
    /// `let x = Operand::Value(v)` — a copy of a promoted operand. `x`'s reads
    /// forward to `Operand::Value(v)` directly; the pooled value is immutable so
    /// the copy is unconditionally stable.
    Promoted(ValueId),
    /// `let x = &place` / `&mut place` (a pure `FieldAccess` chain rooted at
    /// `root_local`), re-materialized at `x`'s single use. Single-use +
    /// `source_scope_stable` keep capture-at-binding semantics: a root reassigned
    /// before the use blocks the propagation.
    RefProjection {
        root_local: u32,
        op: NirUnaryOp,
        projection: ExprId,
    },
}

#[derive(Debug, Default)]
struct LocalUsage {
    read_count: u32,
    /// Number of `let` statements defining this local. More than one means
    /// multiple reaching defs on disjoint paths (the shape
    /// `labeled_block_fusion` produces reusing one binding slot across break
    /// sites); forwarding every read to one source would leak it across paths.
    def_count: u32,
    is_assigned: bool,
    has_field_mutation: bool,
    address_taken: bool,
    mut_ref_taken: bool,
}

impl LocalUsage {
    fn never_written(&self) -> bool {
        !self.is_assigned && !self.has_field_mutation && !self.mut_ref_taken
    }
}

/// If `expr` is `builtin::copy_value::<T>(inner)`, return `inner`; else `expr`.
/// `copy_value_id` is the builtin's `FuncId` (resolved once at the pass top);
/// identity is an integer compare against the call node's `func_id`.
fn unwrap_copy_value(body: &Body, expr: ExprId, copy_value_id: Option<FuncId>) -> ExprId {
    if let ExprKind::Call { func_id, args, .. } = &body.exprs[expr].kind
        && copy_value_id == Some(*func_id)
        && args.len() == 1
    {
        return args[0].expr.as_expr().unwrap_or(expr);
    }
    expr
}

fn analyze_copy_binding(
    body: &Body,
    stmt: StmtId,
    copy_value_id: Option<FuncId>,
) -> Option<CopyBinding> {
    let StmtKind::Let {
        local_index,
        value: Some(value),
        skip_value_copy,
        type_id: let_type_id,
        ..
    } = &body.stmts[stmt].kind
    else {
        return None;
    };
    let (local_index, value, skip_value_copy, let_type_id) =
        (*local_index, *value, *skip_value_copy, *let_type_id);
    // `let x = Operand::Value(v)`: a copy of a promoted operand. Forward `x`'s
    // reads to it (the value is pooled-immutable, so it is always stable). This
    // is independent of `skip_value_copy` — the source is a value, not a place.
    //
    // Only a constant. A pooled value is re-materialised at each use, which for
    // a constant is cheaper than sharing and for a computation need not be —
    // and `licm` binds one precisely to evaluate it once outside a loop, so
    // forwarding it back is the hoist undone. The two then alternate for as
    // long as the fixed-point loop runs.
    if let Operand::Value(v) = value
        && body.values.kind(v).is_operand_constant()
    {
        return Some(CopyBinding {
            target_local: local_index,
            source: CopySource::Promoted(v),
            type_id: let_type_id,
            source_scope_stable: true,
            promoted_reads_substitutable: false,
        });
    }
    let value = unwrap_copy_value(body, value.as_expr()?, copy_value_id);
    let value_type = body.exprs[value].type_id;

    // A `skip_value_copy` binding names its source rather than owning a copy, so
    // propagating it is if anything safer — the two already share. Only a bare
    // local qualifies: for a reference the flag records that ownership analysis
    // reasoned about this binding, which `can_propagate_copy`'s reference gates are
    // not. `licm` sets the flag on its hoists, and this clears the one left when
    // a later pass reduces a hoisted field chain to a local read.
    if skip_value_copy && !matches!(&body.exprs[value].kind, ExprKind::Local { .. }) {
        return None;
    }

    let source = match &body.exprs[value].kind {
        ExprKind::Local { index, name } => CopySource::Local {
            index: *index,
            name: name.clone(),
        },
        ExprKind::Unary { op, expr: inner }
            if matches!(op, NirUnaryOp::Ref | NirUnaryOp::MutRef) =>
        {
            let op = *op;
            let is_ref = matches!(op, NirUnaryOp::Ref);
            let ie = inner.as_expr()?;
            if let ExprKind::Local { index, name } = &body.exprs[ie].kind {
                let inner_type_id = body.exprs[ie].type_id;
                if is_ref {
                    CopySource::Ref {
                        index: *index,
                        name: name.clone(),
                        inner_type_id,
                    }
                } else {
                    CopySource::MutRef {
                        index: *index,
                        name: name.clone(),
                        inner_type_id,
                    }
                }
            } else {
                let root_local = body.field_chain_root(ie)?;
                CopySource::RefProjection {
                    root_local,
                    op,
                    projection: ie,
                }
            }
        }
        _ => return None,
    };

    Some(CopyBinding {
        target_local: local_index,
        source,
        type_id: value_type,
        // Filled in by `analyze_block`, which knows the binding's position.
        source_scope_stable: false,
        promoted_reads_substitutable: false,
    })
}

struct AnalysisResult {
    bindings: Vec<CopyBinding>,
    usage: IndexMap<u32, LocalUsage>,
    /// The locals a reachable promoted operand reads, built once alongside the
    /// usage counts — the substitution needs the same set.
    promoted_reads: IndexSet<u32>,
}

/// Per-round analysis inputs: the callee oracle, the function-wide
/// `&mut`-alias map, and the per-block mutation/read index scans, all built
/// once per fixpoint round and shared across every nesting level.
struct AnalysisCtx<'a> {
    type_table: &'a TypeTable,
    oracle: &'a MutationOracle<'a>,
    copy_value_id: Option<FuncId>,
    aliases: MutRefAliases,
    scans: IndexMap<BlockId, BlockScan>,
    heap: LazyHeapFrame<'a, 'a>,
}

impl AnalysisCtx<'_> {
    /// Whether a store through another handle, or a call, in `stmts` may put a
    /// new object on the place `projection` names, which starts at `root`.
    fn projection_replaced(
        &self,
        body: &Body,
        root: u32,
        projection: ExprId,
        stmts: &[StmtId],
    ) -> bool {
        let Some((_, path)) = field_path(body, projection) else {
            return true;
        };
        let mut between: IndexSet<NodeRef> = IndexSet::default();
        for &s in stmts {
            body.for_each_node_under(NodeRef::Stmt(s), |n| {
                between.insert(n);
            });
        }
        self.heap
            .get(body)
            .place_replaced(self.heap.effects, body, root, &path, |site| {
                between.contains(&site)
            })
    }

    /// Whether `stmt` is `local = value` whose value writes `local` nowhere.
    fn stores_after_reading(&self, body: &Body, stmt: StmtId, local: u32) -> bool {
        assign_of(body, stmt).is_some_and(|(target, value)| {
            let mut writes = false;
            if let Some(value) = value.as_expr() {
                for_each_mutation_under(
                    body,
                    NodeRef::Expr(value),
                    self.type_table,
                    self.oracle,
                    &self.aliases,
                    &mut |m| writes |= m.local() == local,
                );
            }
            assigned_local(body, target) == Some(local) && !writes
        })
    }
}

/// Per-block mutation / read positions, keyed by the block's own statement
/// indices. `mut_indices` holds each local's sorted mutating statements: a
/// binding at `k` is source-scope-stable iff its source has none after `k`, and
/// the full list answers the projection check's open-interval question.
/// `first_read` is the earliest read, which guards against backward reads, and
/// `last_read` the latest, past which a source may change freely.
#[derive(Default)]
struct BlockScan {
    mut_indices: IndexMap<u32, Vec<usize>>,
    first_read: IndexMap<u32, usize>,
    last_read: IndexMap<u32, usize>,
}

/// Build every block's [`BlockScan`] in ONE top-down walk, recording each read /
/// mutation into all enclosing blocks at their current statement index rather
/// than re-walking subtrees per nesting level (O(N²) on deep bodies).
/// [`for_each_mutated_root`] decides what counts, so a read-only `x.len()`
/// does not end `x`'s interval while `r.f = v` through a `&mut` alias does.
fn scan_blocks(
    body: &Body,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
) -> IndexMap<BlockId, BlockScan> {
    let mut scans = IndexMap::default();
    let mut frames: Vec<(BlockId, usize)> = Vec::new();
    scan_node(
        body,
        NodeRef::Block(body.root()),
        type_table,
        oracle,
        aliases,
        &mut frames,
        &mut scans,
    );
    scans
}

fn scan_node(
    body: &Body,
    node: NodeRef,
    type_table: &TypeTable,
    oracle: &MutationOracle<'_>,
    aliases: &MutRefAliases,
    frames: &mut Vec<(BlockId, usize)>,
    scans: &mut IndexMap<BlockId, BlockScan>,
) {
    if let NodeRef::Block(b) = node {
        scans.entry(b).or_default();
        let stmts = body.blocks[b].stmts.clone();
        for (i, &s) in stmts.iter().enumerate() {
            frames.push((b, i));
            scan_node(
                body,
                NodeRef::Stmt(s),
                type_table,
                oracle,
                aliases,
                frames,
                scans,
            );
            frames.pop();
        }
        return;
    }
    let mut promoted: IndexSet<u32> = IndexSet::default();
    promoted_reads_at(body, node, &mut promoted);
    let record_read = |scans: &mut IndexMap<BlockId, BlockScan>, index: u32| {
        for &(b, i) in frames.iter() {
            let scan = scans.get_mut(&b).expect("enclosing block was scanned");
            scan.first_read.entry(index).or_insert(i);
            scan.last_read.insert(index, i);
        }
    };
    for index in &promoted {
        record_read(scans, *index);
    }
    if let NodeRef::Expr(id) = node {
        if let ExprKind::Local { index, .. } = &body.exprs[id].kind {
            record_read(scans, *index);
        }
        for_each_mutated_root(body, id, type_table, oracle, aliases, &mut |rm| {
            let l = rm.local();
            for &(b, i) in frames.iter() {
                let v = scans
                    .get_mut(&b)
                    .expect("enclosing block was scanned")
                    .mut_indices
                    .entry(l)
                    .or_default();
                if v.last() != Some(&i) {
                    v.push(i);
                }
            }
        });
    }
    let mut kids = Vec::new();
    body.for_each_child(node, |c| kids.push(c));
    for c in kids {
        scan_node(body, c, type_table, oracle, aliases, frames, scans);
    }
}

fn analyze_function_body(body: &Body, ctx: &AnalysisCtx<'_>) -> AnalysisResult {
    let mut result = AnalysisResult {
        bindings: Vec::new(),
        usage: IndexMap::default(),
        promoted_reads: IndexSet::default(),
    };
    analyze_block(body, body.root(), &mut result, ctx);
    // A local read only through a promoted `Operand::Value` (`Opaque(Local)`) is
    // invisible to the skeleton walk above; count it so copy-prop does not treat
    // the local as dead / single-use and eliminate it out from under the promoted
    // read. Empty (behavior-neutral) until operand promotion runs.
    promoted_local_reads(body, &mut result.promoted_reads);
    for idx in result.promoted_reads.clone() {
        result.usage.entry(idx).or_default().read_count += 2;
    }
    let buried = buried_promoted_reads(body);
    for binding in &mut result.bindings {
        binding.promoted_reads_substitutable = matches!(
            binding.source,
            CopySource::Promoted(_) | CopySource::Local { .. }
        ) && !buried.contains(&binding.target_local);
    }
    result
}

fn analyze_block(body: &Body, block: BlockId, result: &mut AnalysisResult, ctx: &AnalysisCtx<'_>) {
    let stmts = body.blocks[block].stmts.clone();
    for (k, &stmt) in stmts.iter().enumerate() {
        match &body.stmts[stmt].kind {
            StmtKind::Let { local_index, .. } => {
                result.usage.entry(*local_index).or_default().def_count += 1;
            }
            StmtKind::LetDestructure { pattern, .. } => {
                count_pattern_defs(body, *pattern, result);
            }
            _ => {}
        }
        if let Some(mut binding) = analyze_copy_binding(body, stmt, ctx.copy_value_id) {
            // The target's uses are confined to this block from `k` onward, so
            // the source is stable iff every read of the target sits after the
            // binding AND the source is not mutated in those statements (a
            // promoted value is unconditionally stable). A `RefProjection` needs
            // the precise capture-at-binding condition — see `refproj_scope_stable`.
            let scan = ctx.scans.get(&block).expect("block was scanned");
            binding.source_scope_stable = match &binding.source {
                CopySource::RefProjection {
                    root_local,
                    projection,
                    ..
                } => {
                    refproj_scope_stable(
                        *root_local,
                        binding.target_local,
                        k,
                        &scan.mut_indices,
                        &scan.first_read,
                        |u| {
                            mutates_besides(
                                body,
                                NodeRef::Stmt(stmts[u]),
                                *root_local,
                                binding.target_local,
                                ctx.type_table,
                                ctx.oracle,
                                &ctx.aliases,
                            )
                        },
                    ) && scan.first_read.get(&binding.target_local).is_none_or(|&u| {
                        !ctx.projection_replaced(body, *root_local, *projection, &stmts[k + 1..=u])
                    })
                }
                _ => match binding.source.local_index() {
                    Some(src) => {
                        // A target read at or before the binding is a
                        // backward / cross-iteration read the "mutations
                        // after `k`" interval cannot reason about — the same
                        // guard the `RefProjection` path applies. Past the
                        // target's last read, `src = …` gives the source a new
                        // value and leaves the one the target shared alone; an
                        // in-place write would reach wherever the target went.
                        // At that read only `src = value` is admitted, whose
                        // value reads the target before the store writes the
                        // source, and writes the source nowhere itself.
                        let target = binding.target_local;
                        let last_read = scan.last_read.get(&target).copied();
                        scan.first_read.get(&target).is_none_or(|&u| u > k)
                            && scan.mut_indices.get(&src).is_none_or(|muts| {
                                muts.iter().filter(|&&i| i > k).all(|&i| {
                                    last_read.is_some_and(|u| match i.cmp(&u) {
                                        Ordering::Greater => replaces_local(body, stmts[i], src),
                                        Ordering::Equal => {
                                            ctx.stores_after_reading(body, stmts[i], src)
                                        }
                                        Ordering::Less => false,
                                    })
                                })
                            })
                    }
                    None => true,
                },
            };
            result.bindings.push(binding);
        }
        analyze_stmt(body, stmt, result, ctx);
    }
}

/// Whether `stmt` is `local = …` whose value neither reads nor writes `local`.
fn replaces_local(body: &Body, stmt: StmtId, local: u32) -> bool {
    assign_of(body, stmt).is_some_and(|(target, value)| {
        assigned_local(body, target) == Some(local)
            && !operand_read_locals(body, value).contains(&local)
    })
}

/// Whether `stmt` is `to = from`.
fn assigns_read_of(body: &Body, stmt: StmtId, to: u32, from: u32) -> bool {
    assign_of(body, stmt).is_some_and(|(target, value)| {
        assigned_local(body, target) == Some(to)
            && body.local_read(value).map(|(v, _)| v) == Some(from)
    })
}

/// Whether `stmt` is `x = x`, which copy propagation leaves of `let t = x; …;
/// x = t`.
fn assigns_itself(body: &Body, stmt: StmtId) -> bool {
    assign_of(body, stmt)
        .and_then(|(target, _)| assigned_local(body, target))
        .is_some_and(|x| assigns_read_of(body, stmt, x, x))
}

fn assign_of(body: &Body, stmt: StmtId) -> Option<(ExprId, Operand)> {
    let StmtKind::Expr(op) = &body.stmts[stmt].kind else {
        return None;
    };
    match &body.exprs[op.as_expr()?].kind {
        ExprKind::Assign { target, value } => Some((*target, *value)),
        _ => None,
    }
}

fn assigned_local(body: &Body, target: ExprId) -> Option<u32> {
    body.local_read(target.into()).map(|(index, _)| index)
}

/// Stability for a `RefProjection` source rooted at `root`, bound at statement
/// `k`, whose target is re-materialized at its single use. Sound iff no mutation
/// of `root` falls in `(k, use]`: mutations at or before the binding predate the
/// captured object, and mutations after the single use cannot reach it. A write
/// at the use made through the target itself is made through the reference the
/// use takes again, so only `mutates_at_use(use)`, the others, count there.
/// Without a recorded read the target is dead — treat as stable and let DCE
/// remove it.
fn refproj_scope_stable(
    root: u32,
    target: u32,
    k: usize,
    mut_indices: &IndexMap<u32, Vec<usize>>,
    first_read: &IndexMap<u32, usize>,
    mutates_at_use: impl FnOnce(usize) -> bool,
) -> bool {
    let Some(&use_at) = first_read.get(&target) else {
        return true;
    };
    // A use recorded at or before the binding is a backward/cross-iteration read
    // the `(k, use]` interval cannot reason about; be conservative.
    if use_at <= k {
        return false;
    }
    let Some(muts) = mut_indices.get(&root) else {
        return true;
    };
    !muts.iter().any(|&m| m > k && m < use_at)
        && (!muts.contains(&use_at) || !mutates_at_use(use_at))
}

/// Count every `Binding` local a destructuring pattern introduces as a def.
fn count_pattern_defs(body: &Body, pat: PatId, result: &mut AnalysisResult) {
    match &body.pats[pat].kind {
        PatKind::Binding { local_index, .. } => {
            result.usage.entry(*local_index).or_default().def_count += 1;
        }
        PatKind::Tuple(pats, _) | PatKind::Or(pats) => {
            for p in pats {
                count_pattern_defs(body, *p, result);
            }
        }
        PatKind::Variant { bindings, .. } => {
            for p in bindings {
                count_pattern_defs(body, *p, result);
            }
        }
        PatKind::Struct { fields, .. } => {
            for f in fields {
                count_pattern_defs(body, f.pattern, result);
            }
        }
        PatKind::Wildcard
        | PatKind::Literal(_)
        | PatKind::Enum { .. }
        | PatKind::ConstantValue { .. }
        | PatKind::Range { .. } => {}
    }
}

fn analyze_stmt(body: &Body, stmt: StmtId, result: &mut AnalysisResult, ctx: &AnalysisCtx<'_>) {
    let mut kids = Vec::new();
    body.for_each_child(NodeRef::Stmt(stmt), |c| kids.push(c));
    for c in kids {
        match c {
            NodeRef::Expr(e) => analyze_expr(body, e, result, ctx),
            NodeRef::Block(b) => analyze_block(body, b, result, ctx),
            NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
        }
    }
}

fn analyze_expr(body: &Body, id: ExprId, result: &mut AnalysisResult, ctx: &AnalysisCtx<'_>) {
    // The shared witness→root dispatch (`arena_query::for_each_mutated_root`)
    // — one root resolution and one bodyless-callee fallback, shared with the
    // scope-stability scan.
    for_each_mutated_root(
        body,
        id,
        ctx.type_table,
        ctx.oracle,
        &ctx.aliases,
        &mut |rm| match rm {
            RootMutation::Rebind(l) => {
                result.usage.entry(l).or_default().is_assigned = true;
            }
            RootMutation::Through(l) => {
                result.usage.entry(l).or_default().has_field_mutation = true;
            }
        },
    );
    match &body.exprs[id].kind {
        ExprKind::Local { index, .. } => {
            result.usage.entry(*index).or_default().read_count += 1;
        }
        ExprKind::Assign { target, value } => {
            let (target, value) = (*target, *value);
            analyze_expr(body, target, result, ctx);
            if let Some(ve) = value.as_expr() {
                analyze_expr(body, ve, result, ctx);
            }
        }
        ExprKind::Unary { op, expr: inner } => {
            let (op, inner) = (*op, *inner);
            if matches!(op, NirUnaryOp::Ref | NirUnaryOp::MutRef)
                && let Some(ie) = inner.as_expr()
                && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
            {
                let usage = result.usage.entry(*index).or_default();
                usage.address_taken = true;
                usage.mut_ref_taken |= op == NirUnaryOp::MutRef;
            }
            if let Some(ie) = inner.as_expr() {
                analyze_expr(body, ie, result, ctx);
            }
        }
        _ => {
            let mut kids = Vec::new();
            body.for_each_child(NodeRef::Expr(id), |c| kids.push(c));
            for c in kids {
                match c {
                    NodeRef::Expr(e) => analyze_expr(body, e, result, ctx),
                    NodeRef::Block(b) => analyze_block(body, b, result, ctx),
                    NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
                }
            }
        }
    }
}

/// Over-approximation of `lower::plan::value_copy::needs_value_copy`;
/// a `true` here can only cost a missed propagation.
fn needs_value_copy(type_id: TypeId, type_table: &TypeTable) -> bool {
    matches!(
        type_table.get(type_id),
        ResolvedType::Struct { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::Variant { .. }
            | ResolvedType::BuiltinArray(_)
    )
}

/// Whether `let target = source` binds two locals nothing ever writes, which
/// then name one permanent value. Even a reference to the target may name the
/// source instead, since no write can tell the two places apart and `ref_eq`
/// leaves open whether two places are one. An inlined `fn f(xs: Array<T>)`
/// reading `&xs` leaves that shape (`core:simd`'s `lane(&lanes, k)`).
///
/// Both must be declared immutable as well, unless they hold a struct, a tuple
/// or an array. A `&mut xs[i]` on a list of variants lowers to a shared read
/// whose payload the caller then writes (`mut_ref_variant_element`), so a `mut`
/// binding of one is written where no write to it shows.
fn names_one_value(
    binding: &CopyBinding,
    target_usage: &LocalUsage,
    usage: &IndexMap<u32, LocalUsage>,
    type_table: &TypeTable,
    locals: &[NirLocal],
) -> bool {
    let CopySource::Local { index, .. } = &binding.source else {
        return false;
    };
    let declared_immutable = |local: u32| !locals[local as usize].is_mut;
    (writes_show(binding.type_id, type_table)
        || declared_immutable(binding.target_local) && declared_immutable(*index))
        && target_usage.never_written()
        && usage.get(index).is_none_or(LocalUsage::never_written)
}

/// The locals grouped by the copies between them, `let x = y` and `x = y`, with
/// how many of a group's values come from elsewhere. Where one does, every local
/// of the group names that object from its first write on: all of them are in
/// scope of the write that brings it, so a loop bringing the next one renews
/// them too.
struct Handings {
    groups: DisjointSets,
    /// By the local standing for the group.
    origins: Vec<u32>,
}

impl Handings {
    fn of(body: &Body, local_count: usize, param_count: usize) -> Self {
        let mut groups = DisjointSets::new(local_count);
        let mut origins = vec![0; local_count];
        origins[..param_count].fill(1);
        let mut write = |to: u32, value: Option<Operand>| match value
            .and_then(|value| body.local_read(value))
        {
            Some((from, _)) => {
                groups.union(to, from);
            }
            None => origins[to as usize] += 1,
        };
        body.for_each_reachable_node(|node| match node {
            NodeRef::Stmt(stmt) => {
                if let StmtKind::Let {
                    local_index, value, ..
                } = &body.stmts[stmt].kind
                {
                    write(*local_index, *value);
                }
            }
            NodeRef::Expr(expr) => {
                if let ExprKind::Assign { target, value } = &body.exprs[expr].kind
                    && let Some(to) = assigned_local(body, *target)
                {
                    write(to, Some(*value));
                }
            }
            NodeRef::Pat(pat) => {
                if let PatKind::Binding { local_index, .. } = &body.pats[pat].kind {
                    write(*local_index, None);
                }
            }
            NodeRef::Block(_) => {}
        });
        groups.flatten();
        for local in 0..local_count {
            let group = groups.root(local as u32) as usize;
            if group != local {
                origins[group] += origins[local];
            }
        }
        Self { groups, origins }
    }

    /// Whether `target` and the local `binding` copies always name one object,
    /// which a write through either then reaches. It must be of a type whose
    /// writes all show, as [`writes_show`] says.
    fn one_object(&self, binding: &CopyBinding, type_table: &TypeTable) -> bool {
        let CopySource::Local { index, .. } = &binding.source else {
            return false;
        };
        let group = self.groups.root(binding.target_local);
        writes_show(binding.type_id, type_table)
            && group == self.groups.root(*index)
            && self.origins[group as usize] == 1
    }
}

/// Whether a local of the type is only ever written by an assignment naming it
/// or through the object it holds.
fn writes_show(type_id: TypeId, type_table: &TypeTable) -> bool {
    matches!(
        type_table.get(type_id),
        ResolvedType::Struct { .. } | ResolvedType::Tuple(_) | ResolvedType::BuiltinArray(_)
    )
}

fn can_propagate_copy(
    binding: &CopyBinding,
    usage: &IndexMap<u32, LocalUsage>,
    handings: &Handings,
    type_table: &TypeTable,
    promoted_reads: &IndexSet<u32>,
    locals: &[NirLocal],
) -> bool {
    if promoted_reads.contains(&binding.target_local) && !binding.promoted_reads_substitutable {
        return false;
    }
    let Some(target_usage) = usage.get(&binding.target_local) else {
        return true;
    };
    // Multi-def target: a single source cannot cover every reaching def (see
    // `LocalUsage::def_count`).
    if target_usage.def_count > 1 {
        return false;
    }
    if target_usage.is_assigned {
        return false;
    }
    if handings.one_object(binding, type_table) {
        return true;
    }
    if target_usage.has_field_mutation && needs_value_copy(binding.type_id, type_table) {
        return false;
    }
    if target_usage.address_taken
        && !names_one_value(binding, target_usage, usage, type_table, locals)
    {
        return false;
    }

    match &binding.source {
        CopySource::Local { index, .. } => {
            // A scope-stable source is provably unchanged across every use of
            // the target (the target's reads are confined to the binding's
            // scope), so the coarse whole-function source gates below — which
            // would otherwise reject e.g. a loop counter copied inside the loop
            // — do not apply.
            if binding.source_scope_stable {
                return true;
            }
            let source_usage = usage.get(index);
            if let Some(su) = source_usage
                && su.is_assigned
            {
                return false;
            }
            let is_value_type = needs_value_copy(binding.type_id, type_table);
            // Neither binding is ever written — the target is already known
            // unassigned and, if address-taken, one value with the source
            // (`names_one_value`), and the source is neither
            // assigned, field-mutated, nor address-taken — so the copy only
            // names a second, permanently identical object. Nothing can observe
            // the sharing, whatever the read counts, so the coarse value-type
            // gates below (which exist to keep two mutable views apart) do not
            // apply.
            if is_value_type
                && !target_usage.has_field_mutation
                && source_usage
                    .is_none_or(|su| !su.is_assigned && !su.has_field_mutation && !su.address_taken)
            {
                return true;
            }
            if is_value_type
                && target_usage.read_count == 1
                && let Some(su) = source_usage
                && su.has_field_mutation
            {
                return false;
            }
            let single_use_value_copy = is_value_type && target_usage.read_count == 1;
            if let Some(su) = source_usage
                && !single_use_value_copy
                && su.address_taken
            {
                return false;
            }
            if is_value_type
                && !single_use_value_copy
                && let Some(su) = source_usage
                && (su.read_count > 1 || su.address_taken)
            {
                return false;
            }
            true
        }
        CopySource::Ref { index, .. } | CopySource::MutRef { index, .. } => {
            if target_usage.read_count != 1 {
                compiler_trace!(
                    "copy_prop",
                    "reference {} to {index}: {} reads",
                    binding.target_local,
                    target_usage.read_count
                );
                return false;
            }
            // Nothing writes the referent between the binding and the one
            // read, so taking the reference there takes the same one.
            if binding.source_scope_stable {
                return true;
            }
            if let Some(su) = usage.get(index)
                && su.is_assigned
            {
                compiler_trace!(
                    "copy_prop",
                    "reference {} to {index}: referent is assigned",
                    binding.target_local
                );
                return false;
            }
            true
        }
        CopySource::RefProjection { .. } => {
            target_usage.read_count == 1 && binding.source_scope_stable
        }
        // A pooled value is immutable, so forwarding it to every read is always
        // sound; the read becomes `Operand::Value(v)`, re-emitted by the extractor.
        CopySource::Promoted(_) => true,
    }
}

/// Substitute the reads that live in the value pool: an operand that is exactly
/// `Opaque(Local target)` becomes the target's source. Runs before the skeleton
/// pass drops the bindings, over the targets
/// [`CopyBinding::promoted_reads_substitutable`] approved.
fn substitute_promoted_reads(engine: &mut Engine, substitutions: &IndexMap<u32, CopySource>) {
    let mut plan: Vec<(NodeRef, ValueId, CopySource)> = Vec::new();
    for node in reachable_nodes(engine.body) {
        let body = &*engine.body;
        body.for_each_operand(node, |op| {
            if let Some(v) = op.as_value()
                && let Some(target) = bare_promoted_local(body, op)
                && let Some(source) = substitutions.get(&target)
            {
                plan.push((node, v, source.clone()));
            }
        });
    }
    for (node, value, source) in plan {
        let new = match source {
            CopySource::Promoted(v) => Operand::Value(v),
            CopySource::Local { index, name } => {
                let type_id = engine.locals()[index as usize].type_id;
                let span = engine.body.span_of(node);
                Operand::Expr(engine.alloc_expr(ExprKind::Local { index, name }, type_id, span))
            }
            CopySource::Ref { .. }
            | CopySource::MutRef { .. }
            | CopySource::RefProjection { .. } => {
                unreachable!("`promoted_reads_substitutable` admits only value and local sources")
            }
        };
        engine.redirect_value_operand(node, value, new);
    }
}

fn apply_in_block(
    engine: &mut Engine,
    block: BlockId,
    substitutions: &IndexMap<u32, CopySource>,
    dead_locals: &IndexSet<u32>,
) {
    let kept: Vec<StmtId> = engine.body.blocks[block]
        .stmts
        .iter()
        .copied()
        .filter(|s| match &engine.body.stmts[*s].kind {
            StmtKind::Let { local_index, .. } => !dead_locals.contains(local_index),
            _ => true,
        })
        .collect();
    engine.set_block_stmts(block, kept);

    let stmts = engine.body.blocks[block].stmts.clone();
    for &stmt in &stmts {
        apply_in_node(engine, NodeRef::Stmt(stmt), substitutions, dead_locals);
    }
    let kept: Vec<StmtId> = stmts
        .into_iter()
        .filter(|&s| !assigns_itself(engine.body, s))
        .collect();
    engine.set_block_stmts(block, kept);
}

fn apply_in_node(
    engine: &mut Engine,
    node: NodeRef,
    substitutions: &IndexMap<u32, CopySource>,
    dead_locals: &IndexSet<u32>,
) {
    match node {
        NodeRef::Expr(id) => apply_in_expr(engine, id, substitutions, dead_locals),
        NodeRef::Block(b) => apply_in_block(engine, b, substitutions, dead_locals),
        NodeRef::Stmt(s) => {
            let mut kids = Vec::new();
            engine
                .body
                .for_each_child(NodeRef::Stmt(s), |c| kids.push(c));
            for c in kids {
                apply_in_node(engine, c, substitutions, dead_locals);
            }
        }
        NodeRef::Pat(_) => {}
    }
}

fn apply_in_expr(
    engine: &mut Engine,
    id: ExprId,
    substitutions: &IndexMap<u32, CopySource>,
    dead_locals: &IndexSet<u32>,
) {
    let sub = if let ExprKind::Local { index, .. } = &engine.body.exprs[id].kind {
        substitutions.get(index).cloned()
    } else {
        None
    };
    if let Some(mut source) = sub {
        // Resolve `Local → Local` substitution chains before planting the read:
        // replacing a use of `t` with its source local `s` creates a NEW read
        // of `s`, and `s` may itself be a copy target this run drops
        // (`let s = q; let t = s; use(t)` — both bindings in `dead_locals`).
        // One-step substitution would strand that read on a dropped binding.
        // Each hop applies an approved substitution, so the composition is the
        // approved semantics; `def_count == 1` per target rules out cycles, the
        // fuel is a defensive bound.
        let mut fuel = 32;
        while fuel > 0 {
            let CopySource::Local { index, .. } = &source else {
                break;
            };
            let Some(next) = substitutions.get(index) else {
                break;
            };
            source = next.clone();
            fuel -= 1;
        }
        match source {
            CopySource::Local { index, name } => {
                engine.replace_expr_kind(id, ExprKind::Local { index, name });
            }
            CopySource::Ref {
                index,
                name,
                inner_type_id,
            } => emit_ref(engine, id, NirUnaryOp::Ref, index, name, inner_type_id),
            CopySource::MutRef {
                index,
                name,
                inner_type_id,
            } => emit_ref(engine, id, NirUnaryOp::MutRef, index, name, inner_type_id),
            CopySource::RefProjection { op, projection, .. } => {
                let cloned = engine.clone_expr(projection);
                engine.replace_expr_kind(
                    id,
                    ExprKind::Unary {
                        op,
                        expr: cloned.into(),
                    },
                );
            }
            CopySource::Promoted(v) => {
                engine.redirect_expr(id, Operand::Value(v));
            }
        }
        return;
    }

    let mut kids = Vec::new();
    engine
        .body
        .for_each_child(NodeRef::Expr(id), |c| kids.push(c));
    for c in kids {
        apply_in_node(engine, c, substitutions, dead_locals);
    }
}

/// Replace expression `id` with `&src` / `&mut src` (the propagated ref source),
/// keeping `id`'s own `type_id` / span.
fn emit_ref(
    engine: &mut Engine,
    id: ExprId,
    op: NirUnaryOp,
    index: u32,
    name: String,
    inner_type_id: TypeId,
) {
    let span = engine.body.exprs[id].span;
    let inner = engine.alloc_expr(ExprKind::Local { index, name }, inner_type_id, span);
    engine.replace_expr_kind(
        id,
        ExprKind::Unary {
            op,
            expr: inner.into(),
        },
    );
}

/// Whole-function copy-propagation fixpoint driven from the engine session
/// root. Mirrors the standalone driver's loop: analyse → filter → substitute
/// until no further bindings can be propagated.
fn propagate_at_root(
    engine: &mut Engine,
    oracle: &MutationOracle<'_>,
    copy_value_id: Option<FuncId>,
    params: &[FrameParam],
    effects: &HeapEffects<'_>,
) -> bool {
    let param_count = params.len();
    let type_table = engine.type_table();
    let mut ever_changed = false;
    loop {
        let aliases = MutRefAliases::of_body(engine.body, engine.locals(), param_count, type_table);
        let scans = scan_blocks(engine.body, type_table, oracle, &aliases);
        let ctx = AnalysisCtx {
            type_table,
            oracle,
            copy_value_id,
            aliases,
            scans,
            heap: LazyHeapFrame::new(effects, params.to_vec()),
        };
        let analysis = analyze_function_body(engine.body, &ctx);
        if analysis.bindings.is_empty() {
            break;
        }
        let handings = Handings::of(engine.body, engine.locals().len(), param_count);
        let promoted_reads = analysis.promoted_reads;
        let eliminable: Vec<CopyBinding> = analysis
            .bindings
            .into_iter()
            .filter(|b| {
                can_propagate_copy(
                    b,
                    &analysis.usage,
                    &handings,
                    type_table,
                    &promoted_reads,
                    engine.locals(),
                )
            })
            .collect();
        if eliminable.is_empty() {
            break;
        }
        let target_set: IndexSet<u32> = eliminable.iter().map(|b| b.target_local).collect();
        let mut substitutions: IndexMap<u32, CopySource> = IndexMap::default();
        let mut has_deferred = false;
        for binding in eliminable {
            let source_conflicts = match &binding.source {
                CopySource::Local { index, .. }
                | CopySource::Ref { index, .. }
                | CopySource::MutRef { index, .. } => target_set.contains(index),
                CopySource::RefProjection { root_local, .. } => target_set.contains(root_local),
                // No source *binding*, but the value's leaves read locals.
                CopySource::Promoted(v) => {
                    let mut leaves = IndexSet::default();
                    engine.body.values.collect_opaque_locals(*v, &mut leaves);
                    leaves.iter().any(|l| target_set.contains(l))
                }
            };
            if source_conflicts {
                has_deferred = true;
            } else {
                substitutions.insert(binding.target_local, binding.source);
            }
        }
        if substitutions.is_empty() {
            break;
        }
        let dead_locals: IndexSet<u32> = substitutions.keys().copied().collect();
        substitute_promoted_reads(engine, &substitutions);
        let root = engine.body.root();
        apply_in_block(engine, root, &substitutions, &dead_locals);
        for &local in &dead_locals {
            engine.note_elided_local(local);
        }
        ever_changed = true;
        if !has_deferred {
            break;
        }
    }
    ever_changed
}

/// Standalone-session rule whose single `apply_block` performs the whole-
/// function copy-propagation fixpoint at the body root.
pub(super) struct CopyPropRule<'a> {
    oracle: MutationOracle<'a>,
    copy_value_id: Option<FuncId>,
    /// The function's parameters, locals `0..params.len()` (external storage
    /// the `&mut`-alias map treats as rooting no function local).
    params: Vec<FrameParam>,
    effects: &'a HeapEffects<'a>,
    applied: Cell<bool>,
}

impl Rule for CopyPropRule<'_> {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        if engine.parent_of(NodeRef::Block(block)).is_some() {
            return false;
        }
        if self.applied.replace(true) {
            return false;
        }
        propagate_at_root(
            engine,
            &self.oracle,
            self.copy_value_id,
            &self.params,
            self.effects,
        )
    }
}

pub fn propagate_copies(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    heap: &mut HeapEffectsCache,
) -> bool {
    let copy_value_id = project.intrinsic_func_id(Intrinsic::CopyValue);
    let type_table = project.type_table.borrow();
    let param_mut = build_param_mut(project);
    let effects = heap.effects(project, &type_table, gate.exec());
    let type_table = &*type_table;
    let functions = &project.functions;
    let len = functions.len();
    gate.run_gated_par(GatedPass::CopyProp, len, |buffers, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        if func.body.is_none() {
            return false;
        }
        let rule = CopyPropRule {
            oracle: MutationOracle::new(&param_mut),
            copy_value_id,
            params: FrameParam::of(&func.params),
            effects: &effects,
            applied: Cell::new(false),
        };
        let FuncParts {
            body,
            locals,
            name,
            params,
            ..
        } = func.parts();
        let body = body.expect("checked above");
        let mut engine = Engine::new(body, buffers, locals, params, type_table);
        let changed = engine.run(&[&rule]);
        if changed {
            compiler_trace!("opt_loop", "copy_prop changed {name}");
        }
        changed
    })
}
