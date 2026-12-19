//! Loop-versioned bounds-check elimination, for the checks
//! `condition_implication` cannot statically prove: the loop becomes
//! `if H < B { <clone, checks deleted> } else { <original> }`, sound by
//! per-iteration transitivity from the guard's `i <= H`. A fast arm that is
//! exactly `a[i] = CONST; i += 1` then collapses to one [`try_fill_idiom`].
//!
//! A check may index past the guard variable, `a[i + k]` with `k` a constant
//! or a loop-invariant local, and the checks may bound against different
//! lengths: each distinct `i + k < B` adds its own residual term, which also
//! keeps `B - k` and `i + k` clear of the wrap. An `i32` index may scale `i`
//! too, `a[i * s + k]` with `s` a positive constant or an invariant local: the
//! row walk of a matrix stored row-major. The guard may offset `i` as well,
//! `i + g < H`, as a loop taking two elements a step writes.
//!
//! Where the entry value reads as no constant, the check's floor joins the
//! residual too: `i >= FLOOR` at the version point, carried to every later
//! value by a step the residual proves non-negative and clear of the wrap. A
//! check that is a floor alone, its upper bound already proved, versions on
//! those terms by themselves.
//!
//! A check under an in-body `if i + g < B` that `i + k < B` with `k <= g`, or
//! a floor under `i + k`, follows from the guard once `i + g` cannot wrap: its
//! residual term under `i < H` is `H + g - 1 <= MAX`, whatever `B` is.
//!
//! A check may also index a [`Partner`], a local stepping with `i` by the same
//! constant, as a back-reference copy's `from` steps with its `to`: the
//! residual reads `j - i` once, at the version point.
//!
//! The residual's terms run eagerly, `&` rather than `&&`, wherever none can
//! trap.

mod relational;
mod reload;

use std::ops::ControlFlow;
use std::sync::Arc;

use cranelift_entity::EntityRef;

use crate::call_args::CallArgs;
use crate::compiler_item::SeqField;
use crate::nir::{FuncParts, FunctionRef, NirBinaryOp, NirUnaryOp};
use crate::nir_arena::{ArenaCallArg, BlockId, Body, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, EngineBuffers, Rule};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::parallel::Executor;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::arena_query::{
    MarkerBuiltins, block_contains_loop, has_break_to, is_pure_nontrapping_operand_typed,
    local_read,
};
use super::condition_implication::{
    Binds, BoundKey, Conjunct, FieldPath, InductionStep, LeConjunct, VAR_OFFSET_MAX_DEPTH,
    break_guard_cmp, build_copy_bindings, capture_block_binding, check_conjuncts_with_le,
    eliminate_condition, induction_entry, induction_step, is_seq_length, negated_operand,
    panic_guard_check, parse_bound, parse_break_guard_head, parse_const_i64, parse_var_offset,
    peel_capture_block, resolve, stmt_modifies,
};
use super::const_branch_prune::BranchPruneRule;
use super::dce::{DescriptorCache, callee_descriptor};
use super::elide_local::ElideRule;
use super::field_facts::BindingsMemo;
use super::heap_effect::{FrameParam, HeapEffectsCache, LazyHeapFrame};
use super::writes::{EngineFacts, modifies_any_root};
use super::{bounds, value_range};
use crate::module_source::ModuleSource;
use crate::nir::FuncId;
use crate::nir_arena;
use crate::optimize::arena_query::{
    binary_parts, expr_node_may_trap_typed, is_pure_operand, local_written_by,
    mentions_local_except, operand_local,
};
use crate::optimize::mod_ref::{CallFacts, summarize};

/// A versionable loop: guard `var CMP bound` with in-body panic checks
/// `var + shift < B`, `B` and the shift's local and stride loop-invariant
/// locals of the guard's type (or constants).
struct Plan {
    /// Block holding the `Loop` statement.
    parent: BlockId,
    /// The `Loop` statement to version.
    loop_stmt: StmtId,
    /// The loop body block.
    loop_body: BlockId,
    /// Index of the guard statement within the loop body.
    guard_idx: usize,
    /// Guard variable `i`.
    var: u32,
    /// Guard bound `H`: a local, or a constant.
    bound: BoundKey,
    /// `true` for `i <= H` (residual `H < B`), `false` for `i < H`
    /// (residual `H <= B`).
    guard_le: bool,
    /// The constant `g` a guard `i + g < H` adds to `i`, `0` for none.
    guard_offset: i64,
    /// Whether `var`'s type is unsigned, which the residual compares as.
    unsigned: bool,
    /// The largest value of `var`'s type, which a step must not carry it past.
    type_max: u64,
    /// The distinct limits the deleted checks put on `var`, one residual term
    /// apiece.
    limits: Vec<Limit>,
    /// The floor the checks demand, when it is the residual's to establish.
    floor: Option<RuntimeFloor>,
    /// Where a [`BoundKey::Field`] limit's bound is reloaded.
    reload: Option<Reload>,
    /// The locals rising in lockstep with `var` whose checks version too.
    partners: Vec<Partner>,
}

/// A local that rises in lockstep with the guard variable: its one write is
/// `j = j + c`, `c` the guard variable's own constant step, both after the
/// guard and with no `continue` between them, so `j - var` holds still across
/// the loop. A check `j + k < B` (or `<=`) then holds wherever the guard admits
/// `var`, once the version point finds the largest `var` the guard admits plus
/// `(j - var) + k` under `B` (at it), and a floor
/// `j >= f` once it finds `j` there, as `j` only rises. Nothing reads
/// `var + (j - var)` at run time, so only the residual's `i64` sums must not
/// wrap.
struct Partner {
    local: u32,
    /// The step `local` and `var` share.
    step: i64,
    limits: Vec<Limit>,
    /// The strongest floor the checks demand of `local`, `i64::MIN` for none.
    floor: i64,
}

/// A bound the loop reloads: see [`reload`]. The bound's own local is the
/// [`BoundKey::Field`] limit's root.
struct Reload {
    /// Each statement of the original loop after which the fast loop re-tests
    /// the bound, with its block.
    points: Vec<(BlockId, StmtId)>,
}

/// What a check makes of the guard variable before comparing: `var * stride +
/// local + konst`. `konst` is non-negative, and the residual's terms on
/// `local` and the stride make them so too (see [`limit_terms`]), which keeps
/// `var + shift` from lying below `var`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shift {
    stride: Option<BoundKey>,
    local: Option<u32>,
    konst: i64,
}

impl Shift {
    const NONE: Shift = Shift {
        stride: None,
        local: None,
        konst: 0,
    };

    /// A constant shift, with neither a stride nor a local.
    fn is_konst(self) -> bool {
        self.stride.is_none() && self.local.is_none()
    }

    fn plus(self, c: i64) -> Option<Shift> {
        let konst = self.konst.checked_add(c)?;
        (konst >= 0).then_some(Shift { konst, ..self })
    }
}

/// The limit one check puts on the guard variable: `var + shift < bound`, or
/// `<=` where `inclusive`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Limit {
    shift: Shift,
    /// A local, or a constant.
    bound: BoundKey,
    /// `var + shift <= bound`, which only an `i32` `var` versions: its
    /// residual compares in `i64`, where `bound + 1` cannot wrap.
    inclusive: bool,
}

/// A floor the residual tests at the version point, with the step that carries
/// it: non-negative, and leaving `H` a step below [`Plan::type_max`] so none
/// wraps.
struct RuntimeFloor {
    demanded: i64,
    step: InductionStep,
}

/// The two blocks [`apply_version`] produces for a versioned loop: the version
/// `if`'s then-block (holding exactly the fast `Loop` stmt) and the fast loop's
/// body. The guard fields the fill idiom needs live on the paired [`Plan`].
struct FastArm {
    version_if: StmtId,
    then_block: BlockId,
    fast_body: BlockId,
}

/// A leaf loop [`try_fill_idiom`] may collapse, under an unshifted guard
/// `var CMP bound` at the head of its body.
struct FillLoop {
    /// The block whose repeating decides whether a conditional write may be
    /// replayed once: the loop's own, or the version `if`'s.
    parent: BlockId,
    /// The block holding `loop_stmt`, where the fill replaces it.
    block: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
    /// The statement outside which a conditionally written local must not be
    /// named.
    scope: StmtId,
    var: u32,
    bound: BoundKey,
    /// `true` for `var <= bound`, `false` for `var < bound`.
    guard_le: bool,
}

/// Version eligible loops in every function. Returns whether anything changed.
pub(super) fn version_loops(
    project: &mut NirPackage,
    cache: &mut DescriptorCache,
    exec: &Arc<Executor>,
    heap: &mut HeapEffectsCache,
    bindings: &mut BindingsMemo,
) -> bool {
    let fill_id = project.intern_extern(&FunctionRef {
        module_source: ModuleSource::builtin(),
        name: "array_fill".to_string(),
        monomorph_info: None,
        method_info: None,
    });
    let descriptors = cache.descriptors(project);
    let markers = MarkerBuiltins::of(project);
    // Only a body with a loop is versioned, so a program with none pays nothing.
    if !project
        .functions
        .iter()
        .any(|f| f.borrow().body.as_ref().is_some_and(body_contains_loop))
    {
        return false;
    }
    let (summaries, builtins) = summarize(project, exec);
    let type_table = project.type_table.borrow();
    let facts = EngineFacts::new(project, &type_table, exec, bindings);
    let effects = heap.effects(project, &type_table, exec);
    let type_table = &*type_table;
    let versioned = exec.map_init(
        &project.functions,
        EngineBuffers::default,
        |buffers, func_rc| {
            let mut func = func_rc.borrow_mut();
            if !func.body.as_ref().is_some_and(body_contains_loop) {
                return false;
            }
            let id = func.id;
            let FuncParts {
                body,
                locals,
                params,
                address_taken_locals,
                ..
            } = func.parts();
            let frame = LazyHeapFrame::new(&effects, FrameParam::of(params));
            let body = body.expect("checked above");
            let mut engine = facts.engine(id, body, buffers, locals, params, address_taken_locals);

            let binds = build_copy_bindings(&engine);
            let mut loops: Vec<(BlockId, StmtId, BlockId)> = Vec::new();
            collect_loops(engine.body, engine.body.root(), &mut loops);
            let mut plans: Vec<Plan> = Vec::new();
            // The leaf loops with no check to version, which may be a fill as they
            // stand: one whose stores constant folding proved in bounds is as much
            // a fill as one a version proves them in.
            let mut unversioned: Vec<FillLoop> = Vec::new();
            for (parent, loop_stmt, loop_body) in loops {
                if let Some(plan) = analyze_loop(
                    &engine, &binds, type_table, &frame, parent, loop_stmt, loop_body,
                ) {
                    plans.push(plan);
                } else if !block_contains_loop(engine.body, loop_body)
                && let Some((0, var, bound, guard_le, 0)) =
                    parse_loop_guard(&engine, &binds, loop_body)
                // A wrapped `H + 1` counts past any `i32` array only when
                // `var` is an `i32`.
                && engine.locals()[var as usize].type_id == TypeTable::I32
                {
                    unversioned.push(FillLoop {
                        parent,
                        block: parent,
                        loop_stmt,
                        loop_body,
                        scope: loop_stmt,
                        var,
                        bound,
                        guard_le,
                    });
                }
            }
            let fast_arms: Vec<FastArm> = plans
                .iter()
                .map(|plan| apply_version(&mut engine, &binds, type_table, plan))
                .collect();
            let related = relational::eliminate(&mut engine, descriptors);
            if plans.is_empty() && unversioned.is_empty() && !related {
                return false;
            }

            // Sweep the deleted checks' residue: the `if false { panic }` shells
            // and any now-write-only condition temps. The proofs are taken after
            // the splice, so the fast arm's cloned calls carry theirs.
            let proofs =
                bounds::analyze(engine.body, type_table, |fid| builtins[fid.index()]).proofs;
            let calls = CallFacts {
                effects: &summaries.effects,
                proofs: &proofs,
            };
            let elide_rule = ElideRule::new(calls);
            let prune_rule = BranchPruneRule { markers };
            let rules: [&dyn Rule; 2] = [&prune_rule, &elide_rule];
            if !plans.is_empty() || related {
                engine.run(&rules);
            }

            // Fill idiom over the cleaned fast arms; sweep again if it fired.
            let fast_fills = plans
                .iter()
                .zip(&fast_arms)
                .filter(|(plan, _)| {
                    plan.reload.is_none() && plan.guard_idx == 0 && plan.guard_offset == 0
                })
                .filter_map(|(plan, arm)| {
                    let [loop_stmt] = engine.body.blocks[arm.then_block].stmts[..] else {
                        return None;
                    };
                    Some(FillLoop {
                        parent: plan.parent,
                        block: arm.then_block,
                        loop_stmt,
                        loop_body: arm.fast_body,
                        scope: arm.version_if,
                        var: plan.var,
                        bound: plan.bound,
                        guard_le: plan.guard_le,
                    })
                })
                .collect::<Vec<_>>();
            let mut filled = false;
            for fill in fast_fills.iter().chain(&unversioned) {
                filled |= try_fill_idiom(&mut engine, &binds, descriptors, fill_id, fill);
            }
            if filled {
                engine.run(&rules);
            }
            filled || !plans.is_empty() || related
        },
    );
    versioned.into_iter().any(|changed| changed)
}

/// Whether any statement in `body` is a `Loop` (cheap pre-filter).
fn body_contains_loop(body: &nir_arena::Body) -> bool {
    body.stmts
        .iter()
        .any(|(_, s)| matches!(s.kind, StmtKind::Loop { .. }))
}

/// Collect every `Loop` statement reachable from `block` with its parent
/// block, recursing through nested statement and expression blocks.
pub(super) fn collect_loops(
    body: &nir_arena::Body,
    block: BlockId,
    out: &mut Vec<(BlockId, StmtId, BlockId)>,
) {
    for i in 0..body.blocks[block].stmts.len() {
        let s = body.blocks[block].stmts[i];
        if let StmtKind::Loop { body: lb } = &body.stmts[s].kind {
            out.push((block, s, *lb));
        }
        // Recurse into every nested block (loop bodies, if arms, expression
        // blocks) via the generic child walk.
        body.walk_nodes_under::<()>(NodeRef::Stmt(s), |n| {
            if let NodeRef::Block(b) = n {
                collect_loops(body, b, out);
                return ControlFlow::Continue(false);
            }
            ControlFlow::Continue(true)
        });
    }
}

/// Parse the loop-head guard `if !(var CMP bound) { break }`, or the
/// comparison turned round as in `if var >= bound { break }` (skipping
/// leading `let`s), through both the skeleton and promoted-operand forms, or
/// `var + g < bound` with `g` a positive constant. Returns `(guard_idx, var,
/// bound, guard_le, g)`, the bound a local or a constant.
fn parse_loop_guard(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
) -> Option<(usize, u32, BoundKey, bool, i64)> {
    let (guard_idx, cond) = parse_break_guard_head(engine, loop_body)?;
    let (var, off, h, op) = break_guard_cmp(engine, binds, cond)?;
    let h = match h {
        BoundKey::Field(..) => guard_bound_local(engine, binds, loop_body, cond)?,
        BoundKey::Local(_) | BoundKey::Const(_) => h,
    };
    if off < 0 || (off > 0 && op != NirBinaryOp::Lt) {
        return None;
    }
    let guard_le = match op {
        NirBinaryOp::LtEq => true,
        NirBinaryOp::Lt => false,
        NirBinaryOp::Add
        | NirBinaryOp::Sub
        | NirBinaryOp::Mul
        | NirBinaryOp::Div
        | NirBinaryOp::Mod
        | NirBinaryOp::Eq
        | NirBinaryOp::NotEq
        | NirBinaryOp::Gt
        | NirBinaryOp::GtEq
        | NirBinaryOp::And
        | NirBinaryOp::Or
        | NirBinaryOp::BitAnd
        | NirBinaryOp::BitOr
        | NirBinaryOp::BitXor
        | NirBinaryOp::Shl
        | NirBinaryOp::Shr
        | NirBinaryOp::NotIdentical => return None,
    };
    Some((guard_idx, var, h, guard_le, off))
}

/// The local a guard compares against, as written. [`break_guard_cmp`] reads a
/// `let` of a field (`let per_row = b.per_row`) as the field, which the
/// residual cannot re-read, where the guard reads the local.
fn guard_bound_local(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    cond: Operand,
) -> Option<BoundKey> {
    let cmp = negated_operand(engine, binds, cond).unwrap_or(cond);
    let (_, _, right) = binary_parts(engine.body, resolve(engine, binds, cmp))?;
    match parse_check_bound(engine, binds, loop_body, right)? {
        (bound @ BoundKey::Local(_), 0) => Some(bound),
        _ => None,
    }
}

/// A versionable in-body check over the guard variable.
struct Check {
    holder: NodeRef,
    cond: Operand,
    /// `None` for a check that is floors alone.
    limit: Option<Limit>,
    /// The strongest constant floor the check demands of `var`, or `i64::MIN`
    /// when it demands none. A floor under `var + shift` is demanded of `var`
    /// itself, which the shift's non-negativity makes sufficient.
    floor: i64,
    /// The [`InnerGuard`] the check rests on, whose bound must hold still
    /// between that guard and the check.
    rests_on: Option<InnerGuard>,
}

/// An in-body `if var + reach < bound { … }` over the checks in its then-arm,
/// `reach` a positive constant. The sum it tests may have wrapped, so it proves
/// a check `var + k < bound` with `k <= reach`, or a floor under `var + k`, only
/// where `var + reach` stays at or under the type's `max`: the limit
/// [`InnerGuard::wrap_free`] puts on `var`, which the guard's own bound need not
/// take part in. `arm` is the then-arm, the only place the guard holds.
#[derive(Clone, Copy)]
struct InnerGuard {
    reach: i64,
    bound: BoundKey,
    max: i64,
    arm: BlockId,
}

impl InnerGuard {
    fn parse(
        engine: &Engine,
        binds: &Binds,
        loop_body: BlockId,
        cond: Operand,
        arm: BlockId,
        var: u32,
        max: i64,
    ) -> Option<InnerGuard> {
        let (left, NirBinaryOp::Lt, right) =
            binary_parts(engine.body, resolve(engine, binds, cond))?
        else {
            return None;
        };
        let shift = parse_shift(engine, binds, left, var)?;
        // `B - c` would leave the subtraction's wrap to a residual term this
        // guard never puts on `B`.
        let (bound @ (BoundKey::Local(_) | BoundKey::Const(_)), 0) =
            parse_check_bound(engine, binds, loop_body, right)?
        else {
            return None;
        };
        (shift.is_konst() && shift.konst >= 1).then_some(InnerGuard {
            reach: shift.konst,
            bound,
            max,
            arm,
        })
    }

    /// `var + reach <= max`, as a limit: `var + (reach - 1) < max`.
    fn wrap_free(self) -> Limit {
        Limit {
            shift: Shift {
                konst: self.reach - 1,
                ..Shift::NONE
            },
            bound: BoundKey::Const(self.max),
            inclusive: false,
        }
    }
}

/// Collect every versionable check nested anywhere in `node`, which sits
/// under `guard` when one is given.
#[expect(clippy::too_many_arguments)]
fn collect_checks_in_node(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    node: NodeRef,
    var: u32,
    var_max: Option<i64>,
    guard: Option<InnerGuard>,
    out: &mut Vec<Check>,
) {
    engine.body.walk_nodes_under::<()>(node, |n| {
        if let NodeRef::Stmt(s) = n
            && let StmtKind::If {
                condition,
                then_block,
                else_block,
            } = engine.body.stmts[s].kind
            && let Some(inner) = var_max.and_then(|max| {
                InnerGuard::parse(engine, binds, loop_body, condition, then_block, var, max)
            })
        {
            let mut collect = |node, guard| {
                collect_checks_in_node(engine, binds, loop_body, node, var, var_max, guard, out);
            };
            if let Operand::Expr(e) = condition {
                collect(NodeRef::Expr(e), guard);
            }
            collect(NodeRef::Block(then_block), Some(inner));
            if let Some(else_block) = else_block {
                collect(NodeRef::Block(else_block), guard);
            }
            return ControlFlow::Continue(false);
        }
        if let Some(cond) = panic_guard_check(engine, n)
            && let Some(check) =
                parse_versionable_check(engine, binds, loop_body, n, cond, var, guard)
        {
            out.push(check);
        }
        ControlFlow::Continue(true)
    });
}

/// Read one panic guard as a versionable check: exactly one upper-bound
/// conjunct `var + shift < B` over the guard variable, and any number of
/// constant floors under that same index — the shape `assert 0 <= i < n`
/// lowers to — or under `var + k` with `k` a constant up to the shift's own,
/// which lies between `var` and the index and so wraps no more than it does.
/// Under an [`InnerGuard`], the upper-bound conjunct may be one the guard
/// proves, or absent, and the floors may reach as far as the guard's sum; the
/// check then rests on [`InnerGuard::wrap_free`].
/// Any other conjunct refuses the check, so versioning never deletes a
/// condition it has only half proved.
fn parse_versionable_check(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    holder: NodeRef,
    cond: Operand,
    var: u32,
    guard: Option<InnerGuard>,
) -> Option<Check> {
    let mut limit = None;
    let mut floors = Vec::new();
    for part in check_conjuncts_with_le(engine, binds, cond)? {
        let (left, right, admits_bound) = match part {
            LeConjunct::Part(Conjunct::Lt(left, right)) => (left, right, false),
            LeConjunct::Le(left, right) => (left, right, true),
            LeConjunct::Part(Conjunct::AtLeast(fvar, foff, f)) => {
                floors.push((local_shift(engine, binds, fvar, var)?.plus(foff)?, f));
                continue;
            }
        };
        if limit.is_some() {
            return None;
        }
        let mut parsed = parse_limit(engine, binds, loop_body, left, right, var)?;
        // `x <= B - c` is `x + (c - 1) < B` for `c >= 1`; any other `<=` stays
        // one.
        if admits_bound {
            match parsed.shift.plus(-1) {
                Some(shift) => parsed.shift = shift,
                // A residual over a shift's local costs more than zlib's match
                // scan, which leaves after a step or two, saves (fuel +1%).
                None if parsed.shift.is_konst() => parsed.inclusive = true,
                None => return None,
            }
        }
        limit = Some(parsed);
    }
    let proved = |l: &Limit, g: InnerGuard| {
        l.bound == g.bound && l.shift.is_konst() && l.shift.konst <= g.reach
    };
    let (limit, reach, rests_on) = match (limit, guard) {
        (Some(l), Some(g)) if proved(&l, g) => (Some(g.wrap_free()), g.reach, Some(g)),
        (None, Some(g)) if !floors.is_empty() => (Some(g.wrap_free()), g.reach, Some(g)),
        (Some(l), _) => (Some(l), l.shift.konst, None),
        (None, None) if !floors.is_empty() => (None, 0, None),
        (None, _) => return None,
    };
    let shift = limit.map_or(Shift::NONE, |l| l.shift);
    let mut floor = i64::MIN;
    for (floor_shift, f) in floors {
        let below_index = floor_shift.is_konst() && floor_shift.konst <= reach;
        if floor_shift != shift && !below_index {
            return None;
        }
        floor = floor.max(f);
    }
    // A strided check demands `var >= 0` too: with the residual's
    // `stride >= 1`, `var * stride` then lies at or above `var`, clear of the
    // wrap.
    if shift.stride.is_some() {
        floor = floor.max(0);
    }
    Some(Check {
        holder,
        cond,
        limit,
        floor,
        rests_on,
    })
}

/// Read `op` (through copy temps) as `var + shift`: a `+` tree, in any
/// association, of `var` or `var * stride` once, at most one other local, and
/// constants.
fn parse_shift(engine: &Engine, binds: &Binds, op: Operand, var: u32) -> Option<Shift> {
    let mut terms = Terms::default();
    terms.add_operand(engine, binds, op, var, 0)?;
    terms.shift()
}

/// [`parse_shift`] of the local `l`.
fn local_shift(engine: &Engine, binds: &Binds, l: u32, var: u32) -> Option<Shift> {
    let mut terms = Terms::default();
    terms.add_local(engine, binds, l, var, 0)?;
    terms.shift()
}

/// The terms of a `+` tree [`parse_shift`] has read so far.
#[derive(Default)]
struct Terms {
    var: bool,
    /// What `var` is multiplied by, when it is.
    stride: Option<BoundKey>,
    local: Option<u32>,
    konst: i64,
}

impl Terms {
    const VAR: Terms = Terms {
        var: true,
        stride: None,
        local: None,
        konst: 0,
    };

    fn shift(self) -> Option<Shift> {
        let local = Shift {
            stride: self.stride,
            local: self.local,
            konst: 0,
        };
        self.var.then_some(local)?.plus(self.konst)
    }

    /// `var * stride`, the stride a positive constant or a local other than
    /// `var` (the caller proves it loop-invariant).
    fn scaled(
        engine: &Engine,
        binds: &Binds,
        var_side: Operand,
        stride_side: Operand,
        var: u32,
        depth: u32,
    ) -> Option<Terms> {
        let mut inner = Terms::default();
        inner.add_operand(engine, binds, var_side, var, depth + 1)?;
        let exactly_var =
            inner.var && inner.stride.is_none() && inner.local.is_none() && inner.konst == 0;
        if !exactly_var {
            return None;
        }
        let stride = match parse_const_i64(engine, binds, stride_side) {
            Some(c) if c >= 1 => BoundKey::Const(c),
            Some(_) => return None,
            None => match operand_local(engine.body, stride_side)? {
                l if l == var => return None,
                l => BoundKey::Local(l),
            },
        };
        Some(Terms {
            stride: Some(stride),
            ..Terms::VAR
        })
    }

    fn add_operand(
        &mut self,
        engine: &Engine,
        binds: &Binds,
        op: Operand,
        var: u32,
        depth: u32,
    ) -> Option<()> {
        if depth >= VAR_OFFSET_MAX_DEPTH {
            return None;
        }
        if let Some(c) = parse_const_i64(engine, binds, op) {
            self.konst = self.konst.checked_add(c)?;
            return Some(());
        }
        if let Some(l) = operand_local(engine.body, op) {
            return self.add_local(engine, binds, l, var, depth);
        }
        match binary_parts(engine.body, resolve(engine, binds, op))? {
            (left, NirBinaryOp::Add, right) => {
                self.add_operand(engine, binds, left, var, depth + 1)?;
                self.add_operand(engine, binds, right, var, depth + 1)
            }
            (left, NirBinaryOp::Mul, right) => self.merge(
                Terms::scaled(engine, binds, left, right, var, depth)
                    .or_else(|| Terms::scaled(engine, binds, right, left, var, depth))?,
            ),
            _ => None,
        }
    }

    /// A copy temp whose value holds `var` is read through. Any other local is
    /// a term of its own, read where the residual is evaluated, so the caller
    /// checks that it holds still across the loop.
    fn add_local(
        &mut self,
        engine: &Engine,
        binds: &Binds,
        l: u32,
        var: u32,
        depth: u32,
    ) -> Option<()> {
        if l == var {
            return self.merge(Terms::VAR);
        }
        if let Some(&bound) = binds.get(&l) {
            let mut inner = Terms::default();
            if inner
                .add_operand(engine, binds, bound, var, depth + 1)
                .is_some()
                && inner.var
            {
                return self.merge(inner);
            }
        }
        self.merge(Terms {
            local: Some(l),
            ..Terms::default()
        })
    }

    fn merge(&mut self, other: Terms) -> Option<()> {
        if (self.var && other.var) || (self.local.is_some() && other.local.is_some()) {
            return None;
        }
        self.var |= other.var;
        self.stride = self.stride.or(other.stride);
        self.local = self.local.or(other.local);
        self.konst = self.konst.checked_add(other.konst)?;
        Some(())
    }
}

/// The most residual terms one loop is versioned on, each evaluated at every
/// entry to the loop.
const MAX_LIMITS: usize = 8;

/// Parse a check bound as a constant (the length of a list whose size is
/// known), or else as a direct local read, without resolving through copy
/// bindings. A local bound must stay the loop-invariant local itself
/// (typically a licm-hoisted `arr.used` preheader local): the residual
/// re-reads it before the loop, and a `binds`-resolved form (the underlying
/// field read) would compare a different representation. A local present as
/// a `let` initializer target is single-assignment by [`build_copy_bindings`]'
/// definition; in-loop re-bindings are rejected by `subtree_redefines`.
///
/// A local the loop binds anew each iteration to the length of a list or
/// string local is read through, as that length: a [`reload`] bound.
///
/// A local or a constant less a non-negative constant, `B - c`, reads as `B`
/// with the `c` it takes away: the form `condition_implication` leaves where
/// it merged `i < B` and `i + c < B` into one check.
fn parse_check_bound(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    op: Operand,
) -> Option<(BoundKey, i64)> {
    let op = peel_capture_block(engine, binds, op);
    if let Some(c) = parse_const_i64(engine, binds, op) {
        return Some((BoundKey::Const(c), 0));
    }
    if let Some(l) = operand_local(engine.body, op) {
        if subtree_redefines(engine, loop_body, &[l])
            && let Some(&read) = binds.get(&l)
            && is_seq_length(engine, binds, read)
            && let Some(field @ BoundKey::Field(..)) = parse_bound(engine, binds, read)
        {
            return Some((field, 0));
        }
        return Some((BoundKey::Local(l), 0));
    }
    let (minuend, NirBinaryOp::Sub, less) = binary_parts(engine.body, op)? else {
        return None;
    };
    let c = parse_const_i64(engine, binds, less).filter(|&c| c >= 0)?;
    let bound = match parse_const_i64(engine, binds, minuend) {
        Some(b) => BoundKey::Const(b),
        None => BoundKey::Local(operand_local(engine.body, minuend)?),
    };
    Some((bound, c))
}

/// Read the conjunct `left < right` as a limit on `var`. A constant `right`
/// takes away from its bound moves onto the shift: `i < B - c` is
/// `i + c < B` once the residual puts `B` at or over the shift's `konst`
/// ([`limit_terms`]), so the subtraction does not wrap.
fn parse_limit(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    left: Operand,
    right: Operand,
    var: u32,
) -> Option<Limit> {
    let shift = parse_shift(engine, binds, left, var)?;
    let (bound, less) = parse_check_bound(engine, binds, loop_body, right)?;
    Some(Limit {
        shift: shift.plus(less)?,
        bound,
        inclusive: false,
    })
}

/// The statements after the guard while `var` and `H` hold still, where the
/// guard fact `var <= H` holds, and the checks in them.
fn collect_window_checks(
    engine: &Engine,
    binds: &Binds,
    type_table: &TypeTable,
    loop_body: BlockId,
    guard_idx: usize,
    var: u32,
    h: BoundKey,
) -> (Vec<StmtId>, Vec<Check>) {
    let var_max = engine.locals().get(var as usize).and_then(|l| {
        let max = type_table.primitive_head(l.type_id)?.int_max()?;
        i64::try_from(max).ok()
    });
    let window: Vec<StmtId> = engine.body.blocks[loop_body]
        .stmts
        .iter()
        .skip(guard_idx + 1)
        .copied()
        .take_while(|&s| !stmt_modifies(engine, s, var, h))
        .collect();
    let mut checks = Vec::new();
    for &s in &window {
        collect_checks_in_node(
            engine,
            binds,
            loop_body,
            NodeRef::Stmt(s),
            var,
            var_max,
            None,
            &mut checks,
        );
    }
    (window, checks)
}

/// Analyze one loop for versioning. See the module docs for the conditions.
fn analyze_loop(
    engine: &Engine,
    binds: &Binds,
    type_table: &TypeTable,
    heap: &LazyHeapFrame,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
) -> Option<Plan> {
    // Leaf loops only: versioning a loop that contains another loop would
    // clone the inner loop as well, compounding code size.
    if block_contains_loop(engine.body, loop_body) {
        return None;
    }
    let (guard_idx, var, h, guard_le, offset) = parse_loop_guard(engine, binds, loop_body)?;
    let (window, checks) =
        collect_window_checks(engine, binds, type_table, loop_body, guard_idx, var, h);
    let is_i32 = engine.locals().get(var as usize)?.type_id == TypeTable::I32;
    let partners = if is_i32 && offset == 0 {
        lockstep_partners(engine, binds, loop_body, guard_idx, &window, var)
    } else {
        Vec::new()
    };
    // A floor is answered from the fast arm's own facts, so it must hold for
    // every collected check before any of them is deleted.
    let demanded = checks.iter().map(|c| c.floor).max().unwrap_or(i64::MIN);
    let mut limits: Vec<Limit> = Vec::new();
    for limit in checks.iter().filter_map(|c| c.limit) {
        // A constant shift on the guard's own bound decides the check: always
        // true unshifted under an unshifted guard, which is
        // `condition_implication`'s to refute, and never true past what the
        // guard admits, which leaves the check to the fast loop as it is.
        let decided = limit.bound == h
            && limit.shift.is_konst()
            && (offset == 0 || limit.shift.konst + i64::from(guard_le) > offset);
        if !decided && !limits.contains(&limit) {
            limits.push(limit);
        }
    }
    let floors_alone = checks.iter().any(|c| c.limit.is_none());
    let partner_limits: usize = partners.iter().map(|p| p.limits.len()).sum();
    if (limits.is_empty() && !floors_alone && partners.is_empty())
        || limits.len() + partner_limits > MAX_LIMITS
    {
        return None;
    }
    // One consistent signedness for guard, check, and residual comparisons.
    let locals = engine.locals();
    let ty = locals.get(var as usize)?.type_id;
    if !type_table.is_integer(ty) {
        return None;
    }
    let max = type_table.primitive_head(ty)?.int_max()?;
    let type_max = u64::try_from(max).expect("a scalar integer maximum fits u64");
    // A residual evaluated in `i64`, where no `i32` product or sum wraps, is
    // what reads a strided check or an offset guard. An offset guard also
    // leans on `var >= 0`, so `var + g` stays above `var`.
    if offset != 0 && (!is_i32 || demanded < 0 || !spells_same(type_table, ty, offset)?) {
        return None;
    }
    let of_ty = |l: u32| locals.get(l as usize).is_some_and(|d| d.type_id == ty);
    // Every local the residual reads, which must hold still across the loop.
    let mut invariant: Vec<u32> = Vec::new();
    // The one local a reloaded bound's length is read off.
    let mut reload: Option<u32> = None;
    let len_path = FieldPath::of(SeqField::Len.index());
    for limit in &limits {
        if let BoundKey::Field(root, path) = limit.bound {
            if path != len_path || reload.is_some_and(|r| r != root) {
                return None;
            }
            reload = Some(root);
        }
    }
    // The local a bound reads, `Some(None)` for a constant or a reloaded
    // length, `None` for neither.
    let bound_local = |b: BoundKey| match b {
        BoundKey::Local(l) if of_ty(l) => Some(Some(l)),
        BoundKey::Const(c) if spells_same(type_table, ty, c)? => Some(None),
        BoundKey::Field(..) if is_i32 => Some(None),
        BoundKey::Local(_) | BoundKey::Const(_) | BoundKey::Field(..) => None,
    };
    invariant.extend(bound_local(h)?);
    for check in &checks {
        if let Some(g) = check.rests_on
            && check.limit.is_some_and(|l| limits.contains(&l))
        {
            invariant.extend(bound_local(g.bound)?);
        }
    }
    for limit in &limits {
        invariant.extend(bound_local(limit.bound)?);
        if !spells_same(type_table, ty, limit.shift.konst)? || (limit.inclusive && !is_i32) {
            return None;
        }
        if let Some(s) = limit.shift.local {
            if !of_ty(s) {
                return None;
            }
            invariant.push(s);
        }
        if let Some(stride) = limit.shift.stride {
            if !is_i32 {
                return None;
            }
            invariant.extend(bound_local(stride)?);
        }
    }
    for partner in &partners {
        if !of_ty(partner.local) {
            return None;
        }
        for limit in &partner.limits {
            invariant.extend(bound_local(limit.bound)?);
        }
    }
    let floor = match demanded {
        i64::MIN => None,
        _ => match induction_entry(engine, binds, parent, loop_stmt, loop_body, var) {
            // The first guard's `var + g` must not wrap, as later ones cannot.
            Some(entry) if entry >= demanded && i32::try_from(entry + offset).is_ok() => None,
            // A constant entry below the floor is a loop no fast arm can take.
            Some(_) => return None,
            None => Some(runtime_floor(
                engine, binds, type_table, loop_body, var, ty, demanded,
            )?),
        },
    };
    // Floors a constant entry already meets are `condition_implication`'s.
    if limits.is_empty() && floor.is_none() && partners.is_empty() {
        return None;
    }
    let step_local = floor.as_ref().and_then(|f| match f.step {
        InductionStep::Local(s) => Some(s),
        InductionStep::Const(..) => None,
    });
    if step_local.is_some_and(|s| !of_ty(s)) {
        return None;
    }
    // `H`, every `B` and shift, and the step must be loop-invariant: the
    // residual is evaluated once at the version point. `var` re-bindings would
    // break the guard-to-check window scan the same way.
    invariant.extend(step_local);
    if engine.body.blocks[loop_body]
        .stmts
        .iter()
        .any(|&s| modifies_any_root(engine, NodeRef::Stmt(s), &invariant))
    {
        return None;
    }
    invariant.push(var);
    if subtree_redefines(engine, loop_body, &invariant) {
        return None;
    }
    let reload = match reload {
        Some(root) => {
            // `$lim` drops below every value to end the fast loop, which `<=`
            // would not compare past.
            if guard_le {
                return None;
            }
            let holders: Vec<NodeRef> = checks.iter().map(|c| c.holder).collect();
            let points = reload::points(
                engine, binds, heap, type_table, root, loop_body, guard_idx, &holders,
            )?;
            Some(Reload { points })
        }
        None => None,
    };
    Some(Plan {
        parent,
        loop_stmt,
        loop_body,
        guard_idx,
        var,
        bound: h,
        guard_le,
        guard_offset: offset,
        unsigned: type_table.is_unsigned_int(ty),
        type_max,
        limits,
        floor,
        reload,
        partners,
    })
}

/// The [`Partner`]s of `var`, with the checks over each that `window` holds
/// before the partner's own step: a check `j + k < B`, `k` a constant and `B`
/// a local or a constant, and floors under `j`. Any other check over `j` stays
/// in the fast loop.
fn lockstep_partners(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    guard_idx: usize,
    window: &[StmtId],
    var: u32,
) -> Vec<Partner> {
    let Some(InductionStep::Const(step)) = induction_step(engine, binds, loop_body, var) else {
        return Vec::new();
    };
    if step < 1 {
        return Vec::new();
    }
    let stmts = &engine.body.blocks[loop_body].stmts;
    let step_at = |l: u32| {
        stmts
            .iter()
            .position(|&s| stmt_modifies(engine, s, l, BoundKey::Const(0)))
    };
    let Some(var_at) = step_at(var) else {
        return Vec::new();
    };
    let mut written: Vec<u32> = Vec::new();
    for &s in stmts {
        engine.body.for_each_node_under(NodeRef::Stmt(s), |n| {
            if let Some(l) = local_written_by(engine.body, n)
                && l != var
                && !written.contains(&l)
            {
                written.push(l);
            }
        });
    }
    let mut partners = Vec::new();
    for j in written {
        if !matches!(induction_step(engine, binds, loop_body, j), Some(InductionStep::Const(c)) if c == step)
        {
            continue;
        }
        let Some(j_at) = step_at(j) else {
            continue;
        };
        let (first, last) = (j_at.min(var_at), j_at.max(var_at));
        if j_at <= guard_idx
            || stmts[first..=last]
                .iter()
                // A `continue` would skip one step of the pair and not the other.
                .any(|&s| value_range::continues_this_loop(engine.body, NodeRef::Stmt(s)))
        {
            continue;
        }
        let (_, checks) = partner_window_checks(engine, binds, loop_body, window, j);
        let mut partner = Partner {
            local: j,
            step,
            limits: Vec::new(),
            floor: i64::MIN,
        };
        for check in checks.iter().filter(|c| partner_versions(c)) {
            partner.floor = partner.floor.max(check.floor);
            if let Some(limit) = check.limit
                && !partner.limits.contains(&limit)
            {
                partner.limits.push(limit);
            }
        }
        // `j` only rises, so its floors hold once a limit keeps its last value
        // at or under a `B`, which no `i32` exceeds: `j + k < B` does for
        // `k >= -1`, `j + k <= B` for `k >= 0`. Without one, `j` may wrap past
        // the type maximum mid-loop, as the residual's `i64` sums do not.
        let caps = |l: &Limit| l.shift.konst >= i64::from(!l.inclusive).wrapping_neg();
        if partner.limits.iter().any(caps) {
            partners.push(partner);
        }
    }
    partners
}

/// The statements of `window` before `j`'s own step, where `j - var` is the
/// one the version point reads, and the checks over `j` in them.
fn partner_window_checks(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    window: &[StmtId],
    j: u32,
) -> (Vec<StmtId>, Vec<Check>) {
    let window: Vec<StmtId> = window
        .iter()
        .copied()
        .take_while(|&s| !stmt_modifies(engine, s, j, BoundKey::Const(0)))
        .collect();
    let mut checks = Vec::new();
    for &s in &window {
        collect_checks_in_node(
            engine,
            binds,
            loop_body,
            NodeRef::Stmt(s),
            j,
            None,
            None,
            &mut checks,
        );
    }
    (window, checks)
}

/// Whether a check over a [`Partner`] versions: a constant shift under a local
/// or constant bound, resting on no inner guard.
fn partner_versions(check: &Check) -> bool {
    check.rests_on.is_none()
        && check.limit.is_none_or(|l| {
            l.shift.is_konst() && matches!(l.bound, BoundKey::Local(_) | BoundKey::Const(_))
        })
}

/// Whether the residual's raw constant bits of `ty` spell `c`: only a value in
/// `0..=MAX` reads the same in every integer width. `None` for a type with no
/// integer maximum.
fn spells_same(type_table: &TypeTable, ty: TypeId, c: i64) -> Option<bool> {
    let max = type_table.primitive_head(ty)?.int_max()?;
    Some(u128::try_from(c).is_ok_and(|c| c <= max))
}

/// The floor terms for a loop whose entry reads as no constant: a step that
/// never lowers `var`, and the type maximum the no-wrap term compares against.
fn runtime_floor(
    engine: &Engine,
    binds: &Binds,
    type_table: &TypeTable,
    loop_body: BlockId,
    var: u32,
    ty: TypeId,
    demanded: i64,
) -> Option<RuntimeFloor> {
    if !spells_same(type_table, ty, demanded)? {
        return None;
    }
    let step = induction_step(engine, binds, loop_body, var)?;
    if let InductionStep::Const(k) = step
        && k < 0
    {
        return None;
    }
    Some(RuntimeFloor { demanded, step })
}

/// Read a local or constant bound as an operand of `var`'s type.
fn bound_read(engine: &mut Engine, var: u32, bound: BoundKey, span: Span) -> Operand {
    match bound {
        BoundKey::Local(b) => local_read(engine, b, span),
        BoundKey::Const(c) => {
            let ty = engine.locals()[var as usize].type_id;
            engine.const_operand(ValueKind::Int(c as u64, ty), ty)
        }
        BoundKey::Field(root, _) => {
            let base = local_read(engine, root, span);
            let e = engine.alloc_expr(
                ExprKind::FieldAccess {
                    expr: base,
                    field_index: SeqField::Len.index(),
                    field_name: SeqField::Len.field_name().to_string(),
                },
                TypeTable::I32,
                span,
            );
            Operand::Expr(e)
        }
    }
}

fn alloc_pred(
    engine: &mut Engine,
    left: Operand,
    op: NirBinaryOp,
    right: Operand,
    span: Span,
) -> Operand {
    alloc_binary(engine, left, op, right, TypeTable::BOOL, span)
}

/// `left && right` over two residual terms, as `left & right` where neither can
/// trap: running both costs the version point less than the branch a `&&`
/// takes, and the terms are a few compares apiece.
fn alloc_all(engine: &mut Engine, left: Operand, right: Operand, span: Span) -> Operand {
    let types = Some(engine.type_table());
    let eager = [left, right]
        .iter()
        .all(|&op| is_pure_nontrapping_operand_typed(engine.body, op, types));
    let op = if eager {
        NirBinaryOp::BitAnd
    } else {
        NirBinaryOp::And
    };
    alloc_pred(engine, left, op, right, span)
}

fn alloc_binary(
    engine: &mut Engine,
    left: Operand,
    op: NirBinaryOp,
    right: Operand,
    ty: TypeId,
    span: Span,
) -> Operand {
    let e = engine.alloc_expr(ExprKind::Binary { left, op, right }, ty, span);
    Operand::Expr(e)
}

/// What the fast loop's own guard bound is minted under, where the bound is
/// reloaded.
const LIMIT: &str = "bce_limit";

/// Apply one versioning plan: clone the loop, delete the implied checks in
/// the clone, and replace the loop with
/// `if <residual> { fast } else { original }`. Where the bound is reloaded, it
/// is `let $lim = H; if <residual> { fast } original`: the fast loop runs while
/// `var < $lim`, a failed re-test drops `$lim` below every value, and the
/// original loop takes over where the fast one stopped, or exits at once.
fn apply_version(
    engine: &mut Engine,
    binds: &Binds,
    type_table: &TypeTable,
    plan: &Plan,
) -> FastArm {
    let span = engine.body.stmts[plan.loop_stmt].span;
    let var_ty = engine.locals()[plan.var as usize].type_id;
    // The re-tests go into the original first, so the clone carries them at
    // the statements the analysis found, and come out of it after.
    let reload = plan.reload.as_ref().map(|reload| {
        let lim = engine.alloc_minted_local(LIMIT, var_ty, true);
        let floor = if plan.unsigned {
            0
        } else {
            let bits = type_table
                .primitive_head(var_ty)
                .and_then(PrimitiveType::int_max)
                .expect("the guard variable is an integer");
            !u64::try_from(bits).expect("a scalar integer maximum fits u64")
        };
        let mut retests = Vec::with_capacity(reload.points.len());
        for &(block, after) in &reload.points {
            let retest = alloc_retest(engine, plan, lim, floor, span);
            let mut stmts = engine.body.blocks[block].stmts.clone();
            let pos = stmts
                .iter()
                .position(|&s| s == after)
                .expect("a re-test point is a statement of its block");
            stmts.insert(pos + 1, retest);
            engine.set_block_stmts(block, stmts);
            retests.push((block, retest));
        }
        (lim, retests)
    });
    let fast_body = engine.clone_block(plan.loop_body);
    if let Some((lim, retests)) = &reload {
        for &(block, retest) in retests {
            let mut stmts = engine.body.blocks[block].stmts.clone();
            stmts.retain(|&s| s != retest);
            engine.set_block_stmts(block, stmts);
        }
        // The original guard with `$lim` for its bound: `var + g >= $lim`.
        let mut guarded = local_read(engine, plan.var, span);
        if plan.guard_offset != 0 {
            let g = engine.const_operand(ValueKind::Int(plan.guard_offset as u64, var_ty), var_ty);
            guarded = alloc_binary(engine, guarded, NirBinaryOp::Add, g, var_ty, span);
        }
        let lim_read = local_read(engine, *lim, span);
        let done = alloc_pred(engine, guarded, NirBinaryOp::GtEq, lim_read, span);
        let exit = engine.alloc_stmt(
            StmtKind::Break {
                label: None,
                value: None,
            },
            span,
        );
        let guard = alloc_if_then(engine, done, exit, span);
        let mut stmts = engine.body.blocks[fast_body].stmts.clone();
        stmts[plan.guard_idx] = guard;
        engine.set_block_stmts(fast_body, stmts);
    }
    // `fast_body` is a structural clone of `plan.loop_body`, so the guard/check
    // layout `analyze_loop` recorded on `plan` holds verbatim — no re-parse.
    eliminate_checks_in_fast(engine, binds, type_table, plan, fast_body);

    let fast_stmt = engine.alloc_stmt(StmtKind::Loop { body: fast_body }, span);
    let slow_stmt = engine.alloc_stmt(
        StmtKind::Loop {
            body: plan.loop_body,
        },
        span,
    );
    let then_block = engine.alloc_block(vec![fast_stmt], span);

    let residual = residual(engine, plan, span);
    let mut stmts = engine.body.blocks[plan.parent].stmts.clone();
    let pos = stmts
        .iter()
        .position(|&s| s == plan.loop_stmt)
        .expect("versioned loop stmt must be in its parent block");
    let else_block = reload
        .is_none()
        .then(|| engine.alloc_block(vec![slow_stmt], span));
    let if_stmt = engine.alloc_stmt(
        StmtKind::If {
            condition: residual,
            then_block,
            else_block,
        },
        span,
    );
    if let Some((lim, _)) = &reload {
        let h = bound_read(engine, plan.var, plan.bound, span);
        let init = alloc_local_set(engine, *lim, h, span);
        stmts.splice(pos..=pos, [init, if_stmt, slow_stmt]);
    } else {
        stmts[pos] = if_stmt;
    }
    engine.set_block_stmts(plan.parent, stmts);

    FastArm {
        version_if: if_stmt,
        then_block,
        fast_body,
    }
}

/// The condition under which the fast loop's checks all hold.
fn residual(engine: &mut Engine, plan: &Plan, span: Span) -> Operand {
    let mut residual = None;
    let mut and = |engine: &mut Engine, terms| {
        residual = Some(match residual {
            Some(rest) => alloc_all(engine, rest, terms, span),
            None => terms,
        });
    };
    for &limit in &plan.limits {
        let terms = limit_terms(engine, plan, limit, span);
        and(engine, terms);
    }
    for partner in &plan.partners {
        for &limit in &partner.limits {
            let terms = partner_limit_terms(engine, plan, partner.local, limit, span);
            and(engine, terms);
        }
        if partner.floor != i64::MIN {
            let ty = engine.locals()[plan.var as usize].type_id;
            let j = local_read(engine, partner.local, span);
            let floor = engine.const_operand(ValueKind::Int(partner.floor as u64, ty), ty);
            let at_least = alloc_pred(engine, j, NirBinaryOp::GtEq, floor, span);
            and(engine, at_least);
        }
    }
    if let Some(floor) = &plan.floor {
        and_floor_terms(engine, plan, floor, residual, span)
    } else {
        let residual = residual.expect("`analyze_loop` plans a limit or a floor");
        // A constant entry is `induction_entry`'s, which steps by one. A
        // partner's checks read `var` as never wrapping on its own step.
        let step = plan.partners.first().map_or(1, |p| p.step);
        and_no_wrap(engine, plan, &InductionStep::Const(step), residual, span)
    }
}

/// `if !<the reloaded limits' terms> { $lim = floor }`: the re-test after a
/// statement that may lower the reloaded bound, ending the fast loop at this
/// iteration's close when it did.
fn alloc_retest(engine: &mut Engine, plan: &Plan, lim: u32, floor: u64, span: Span) -> StmtId {
    let mut holds: Option<Operand> = None;
    for &limit in &plan.limits {
        if matches!(limit.bound, BoundKey::Field(..)) {
            let terms = limit_terms(engine, plan, limit, span);
            holds = Some(match holds {
                Some(rest) => alloc_all(engine, rest, terms, span),
                None => terms,
            });
        }
    }
    let holds = holds.expect("a reloaded plan has a reloaded limit");
    let failed = engine.alloc_expr(
        ExprKind::Unary {
            op: NirUnaryOp::Not,
            expr: holds,
        },
        TypeTable::BOOL,
        span,
    );
    let ty = engine.locals()[lim as usize].type_id;
    let floor = engine.const_operand(ValueKind::Int(floor, ty), ty);
    let end = alloc_local_set(engine, lim, floor, span);
    alloc_if_then(engine, Operand::Expr(failed), end, span)
}

/// `if condition { stmt }`.
fn alloc_if_then(engine: &mut Engine, condition: Operand, stmt: StmtId, span: Span) -> StmtId {
    let then_block = engine.alloc_block(vec![stmt], span);
    engine.alloc_stmt(
        StmtKind::If {
            condition,
            then_block,
            else_block: None,
        },
        span,
    )
}

/// The residual terms under which every `var` the guard admits keeps
/// `var + shift < B`: `H` at or under `B - konst - local` (strictly under for
/// `<=`), with `B >= konst` and a term on `local` keeping that subtraction and
/// the check's own addition clear of the wrap. The term is `local >= 0` for a
/// signed type and `local <= B - konst` for an unsigned one. An unshifted
/// check needs only the comparison. A strided check, or any under an offset
/// guard, takes [`wide_limit_terms`].
fn limit_terms(engine: &mut Engine, plan: &Plan, limit: Limit, span: Span) -> Operand {
    if limit.shift.stride.is_some() || plan.guard_offset != 0 || limit.inclusive {
        return wide_limit_terms(engine, plan, limit, span);
    }
    let ty = engine.locals()[plan.var as usize].type_id;
    let int = |e: &mut Engine, c: i64| e.const_operand(ValueKind::Int(c as u64, ty), ty);
    let bound = |e: &mut Engine| bound_read(e, plan.var, limit.bound, span);
    let less_konst = |e: &mut Engine| {
        let b = bound(e);
        if limit.shift.konst == 0 {
            return b;
        }
        let konst = int(e, limit.shift.konst);
        alloc_binary(e, b, NirBinaryOp::Sub, konst, ty, span)
    };
    let mut room = less_konst(engine);
    let mut clear = Vec::new();
    let bound_clear = match limit.bound {
        BoundKey::Const(c) => c >= limit.shift.konst,
        BoundKey::Local(_) => plan.unsigned && limit.shift.konst == 0,
        BoundKey::Field(..) => false,
    };
    if limit.shift != Shift::NONE && !bound_clear {
        let b = bound(engine);
        let konst = int(engine, limit.shift.konst);
        clear.push(alloc_pred(engine, b, NirBinaryOp::GtEq, konst, span));
    }
    if let Some(s) = limit.shift.local {
        let s_read = local_read(engine, s, span);
        clear.push(if plan.unsigned {
            let most = less_konst(engine);
            alloc_pred(engine, s_read, NirBinaryOp::LtEq, most, span)
        } else {
            let zero = int(engine, 0);
            alloc_pred(engine, s_read, NirBinaryOp::GtEq, zero, span)
        });
        let s_read = local_read(engine, s, span);
        room = alloc_binary(engine, room, NirBinaryOp::Sub, s_read, ty, span);
    }
    let op = if plan.guard_le {
        NirBinaryOp::Lt
    } else {
        NirBinaryOp::LtEq
    };
    let h_read = bound_read(engine, plan.var, plan.bound, span);
    let fits = alloc_pred(engine, h_read, op, room, span);
    conjoin(engine, clear, fits, span)
}

/// The residual terms for an `i32` check `var * stride + local + konst < B`
/// (the stride `1` where it has none, `<=` for an inclusive limit), compared in
/// `i64`: the largest `var` the guard admits (`H - g`, or `H - g - 1` under
/// `<`) lands under `B` (at it, inclusive), with
/// `local >= 0` and `stride >= 1`. With the check's demanded `var >= 0`, every
/// partial sum the loop computes then lies in `0..B`, so none wraps. Where that
/// largest `var` is `>= 0`, the only case the loop runs an iteration in,
/// `stride >= 1`, `local >= 0` and `konst >= 0` also keep it under `B` (at it,
/// inclusive). Under `B` is the headroom a `+ 1` step's wrap under a `<=` guard
/// rests on (see [`induction_entry`]); at it, [`and_no_wrap`] tests `H` itself.
fn wide_limit_terms(engine: &mut Engine, plan: &Plan, limit: Limit, span: Span) -> Operand {
    let ty = engine.locals()[plan.var as usize].type_id;
    let wide = |e: &mut Engine, expr| widen(e, expr, span);
    let long = |e: &mut Engine, c: i64| {
        e.const_operand(ValueKind::Int(c as u64, TypeTable::I64), TypeTable::I64)
    };
    let add = |e: &mut Engine, l, r| alloc_binary(e, l, NirBinaryOp::Add, r, TypeTable::I64, span);
    let mut clear = Vec::new();
    let h_read = bound_read(engine, plan.var, plan.bound, span);
    let mut reach = wide(engine, h_read);
    let below = plan.guard_offset + i64::from(!plan.guard_le);
    if below != 0 {
        let less = long(engine, -below);
        reach = add(engine, reach, less);
    }
    if let Some(stride) = limit.shift.stride {
        let stride = match stride {
            BoundKey::Local(s) => {
                let s_read = local_read(engine, s, span);
                let one = engine.const_operand(ValueKind::Int(1, ty), ty);
                clear.push(alloc_pred(engine, s_read, NirBinaryOp::GtEq, one, span));
                let s_read = local_read(engine, s, span);
                wide(engine, s_read)
            }
            BoundKey::Const(c) => long(engine, c),
            BoundKey::Field(..) => unreachable!("`Terms::scaled` reads a local or a constant"),
        };
        reach = alloc_binary(
            engine,
            reach,
            NirBinaryOp::Mul,
            stride,
            TypeTable::I64,
            span,
        );
    }
    if let Some(l) = limit.shift.local {
        let l_read = local_read(engine, l, span);
        let zero = engine.const_operand(ValueKind::Int(0, ty), ty);
        clear.push(alloc_pred(engine, l_read, NirBinaryOp::GtEq, zero, span));
        let l_read = local_read(engine, l, span);
        let l_wide = wide(engine, l_read);
        reach = add(engine, reach, l_wide);
    }
    if limit.shift.konst != 0 {
        let konst = long(engine, limit.shift.konst);
        reach = add(engine, reach, konst);
    }
    let fits = reaches_under(engine, plan, limit, reach, span);
    conjoin(engine, clear, fits, span)
}

/// `expr` cast to `i64`, where the residual's sums cannot wrap.
fn widen(engine: &mut Engine, expr: Operand, span: Span) -> Operand {
    Operand::Expr(engine.alloc_expr(
        ExprKind::Cast {
            expr,
            target_type: TypeTable::I64,
        },
        TypeTable::I64,
        span,
    ))
}

/// The residual term for a [`Partner`] `j`'s check `j + konst < B` (`<=` for an
/// inclusive limit), compared in `i64`: the largest `var` the guard admits,
/// plus `j - var` as it stands at the version point, plus `konst`, lands under
/// `B` (at it).
fn partner_limit_terms(
    engine: &mut Engine,
    plan: &Plan,
    j: u32,
    limit: Limit,
    span: Span,
) -> Operand {
    let wide = |e: &mut Engine, expr| widen(e, expr, span);
    let binary = |e: &mut Engine, l, op, r| alloc_binary(e, l, op, r, TypeTable::I64, span);
    let h_read = bound_read(engine, plan.var, plan.bound, span);
    let h = wide(engine, h_read);
    let j_read = local_read(engine, j, span);
    let j = wide(engine, j_read);
    let var_read = local_read(engine, plan.var, span);
    let var = wide(engine, var_read);
    let apart = binary(engine, j, NirBinaryOp::Sub, var);
    let konst = limit.shift.konst - i64::from(!plan.guard_le);
    let konst = engine.const_operand(ValueKind::Int(konst as u64, TypeTable::I64), TypeTable::I64);
    let reach = binary(engine, h, NirBinaryOp::Add, apart);
    let reach = binary(engine, reach, NirBinaryOp::Add, konst);
    reaches_under(engine, plan, limit, reach, span)
}

/// `reach < B` in `i64`, `<=` for an inclusive limit.
fn reaches_under(
    engine: &mut Engine,
    plan: &Plan,
    limit: Limit,
    reach: Operand,
    span: Span,
) -> Operand {
    let b_read = bound_read(engine, plan.var, limit.bound, span);
    let b = widen(engine, b_read, span);
    let op = if limit.inclusive {
        NirBinaryOp::LtEq
    } else {
        NirBinaryOp::Lt
    };
    alloc_pred(engine, reach, op, b, span)
}

/// `terms[0] && … && last`.
fn conjoin(engine: &mut Engine, terms: Vec<Operand>, last: Operand, span: Span) -> Operand {
    terms
        .into_iter()
        .rev()
        .fold(last, |rest, term| alloc_all(engine, term, rest, span))
}

/// Conjoin the floor terms onto the limits' `residual`, if any: `var >=
/// demanded`, `var <= MAX - g` under an offset guard, and the `step >= 0` /
/// `H <= MAX - step` pair that says `var` rises without wrapping.
fn and_floor_terms(
    engine: &mut Engine,
    plan: &Plan,
    floor: &RuntimeFloor,
    residual: Option<Operand>,
    span: Span,
) -> Operand {
    let ty = engine.locals()[plan.var as usize].type_id;
    let pred = |e: &mut Engine, l, op, r| alloc_pred(e, l, op, r, span);

    let var_read = local_read(engine, plan.var, span);
    let demanded = engine.const_operand(ValueKind::Int(floor.demanded as u64, ty), ty);
    let at_least = pred(engine, var_read, NirBinaryOp::GtEq, demanded);
    let mut out = match residual {
        Some(residual) => alloc_all(engine, residual, at_least, span),
        None => at_least,
    };
    // The first guard's `var + g` must not wrap; each later `var` is one the
    // guard admitted, plus a step the terms below keep clear of it.
    if plan.guard_offset != 0 {
        let var_read = local_read(engine, plan.var, span);
        let offset = u64::try_from(plan.guard_offset).expect("`parse_loop_guard` admits g > 0");
        let bits = plan.type_max - offset;
        let most = engine.const_operand(ValueKind::Int(bits, ty), ty);
        let room = pred(engine, var_read, NirBinaryOp::LtEq, most);
        out = alloc_all(engine, out, room, span);
    }
    and_no_wrap(engine, plan, &floor.step, out, span)
}

/// Conjoin onto `out` the terms that say `var` rises by `step` without
/// wrapping: `step >= 0` for a local step, and `H <= MAX - step`.
fn and_no_wrap(
    engine: &mut Engine,
    plan: &Plan,
    step: &InductionStep,
    mut out: Operand,
    span: Span,
) -> Operand {
    let ty = engine.locals()[plan.var as usize].type_id;
    let pred = |e: &mut Engine, l, op, r| alloc_pred(e, l, op, r, span);
    // A `<` limit puts the last `i + 1` at or under `B`, and a `<` guard under
    // `H`, so neither wraps. A `<=` limit admits `B` itself, which may be the
    // type maximum.
    let bounded = !plan.guard_le || plan.limits.iter().any(|l| !l.inclusive);
    let headroom = match *step {
        InductionStep::Const(k) if k <= 0 || (k == 1 && bounded) => return out,
        InductionStep::Const(k) => {
            let bits = plan.type_max.wrapping_sub(k as u64);
            engine.const_operand(ValueKind::Int(bits, ty), ty)
        }
        InductionStep::Local(s) => {
            let step_read = local_read(engine, s, span);
            let zero = engine.const_operand(ValueKind::Int(0, ty), ty);
            let rising = pred(engine, step_read, NirBinaryOp::GtEq, zero);
            out = alloc_all(engine, out, rising, span);
            let max = engine.const_operand(ValueKind::Int(plan.type_max, ty), ty);
            let step_read = local_read(engine, s, span);
            alloc_binary(engine, max, NirBinaryOp::Sub, step_read, ty, span)
        }
    };
    let h_read = bound_read(engine, plan.var, plan.bound, span);
    let no_wrap = pred(engine, h_read, NirBinaryOp::LtEq, headroom);
    alloc_all(engine, out, no_wrap, span)
}

/// In the fast clone, drive every implied check to `false` (the paired
/// `BranchPruneRule` removes the dead panic arms), and constify the
/// single-purpose `let $cond = <cmp>` temp feeding each check where it is
/// bound inside the region the check's fact holds in: the window, or the arm
/// of the guard the check rests on. There the comparison is provably constant,
/// so this is exact for any reader.
/// `fast_body` is a clone of `plan.loop_body`, so `plan`'s guard layout applies.
fn eliminate_checks_in_fast(
    engine: &mut Engine,
    binds: &Binds,
    type_table: &TypeTable,
    plan: &Plan,
    fast_body: BlockId,
) {
    let (window, checks) = collect_window_checks(
        engine,
        binds,
        type_table,
        fast_body,
        plan.guard_idx,
        plan.var,
        plan.bound,
    );
    for check in checks {
        // As in `condition_implication`: the elimination drops the condition
        // expression, so a condition that writes must stay.
        if !check.limit.is_none_or(|l| plan.limits.contains(&l))
            || !is_pure_operand(engine.body, check.cond)
        {
            continue;
        }
        let region = match check.rests_on {
            Some(g) => vec![NodeRef::Block(g.arm)],
            None => window.iter().map(|&s| NodeRef::Stmt(s)).collect(),
        };
        constify_check_temp(engine, binds, &check, plan.var, fast_body, region);
        eliminate_condition(engine, check.holder, check.cond);
    }
    for partner in &plan.partners {
        let (partner_window, checks) =
            partner_window_checks(engine, binds, fast_body, &window, partner.local);
        for check in checks {
            if !partner_versions(&check)
                || check.floor > partner.floor
                || !check.limit.is_none_or(|l| partner.limits.contains(&l))
                || !is_pure_operand(engine.body, check.cond)
            {
                continue;
            }
            let region = partner_window.iter().map(|&s| NodeRef::Stmt(s)).collect();
            constify_check_temp(engine, binds, &check, partner.local, fast_body, region);
            eliminate_condition(engine, check.holder, check.cond);
        }
    }
}

/// If the check condition reads a `let`-bound temp, replace that temp's
/// initializer in the fast clone with the constant the comparison provably
/// evaluates to (`!c` panics ⇒ `c` is `true`), deleting the per-iteration
/// compare. Overwritten only when the initializer structurally *is* that
/// comparison, a function-scoped slot being re-bindable, and only when the
/// `let` lies in `region`.
fn constify_check_temp(
    engine: &mut Engine,
    binds: &Binds,
    check: &Check,
    var: u32,
    fast_body: BlockId,
    region: Vec<NodeRef>,
) {
    let negated = negated_operand(engine, binds, check.cond);
    let Some(temp) = operand_local(engine.body, negated.unwrap_or(check.cond)) else {
        return;
    };
    let konst = negated.is_some();
    let limit = check.limit.filter(|_| konst);
    let mut stack = region;
    while let Some(n) = stack.pop() {
        if let NodeRef::Stmt(s) = n
            && let StmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } = &engine.body.stmts[s].kind
            && *local_index == temp
            && is_pure_operand(engine.body, *value)
            && is_check_comparison(engine, binds, fast_body, *value, var, limit)
        {
            let value = *value;
            let v = Operand::Value(
                engine
                    .body
                    .values
                    .alloc_unshared(ValueKind::Bool(konst), TypeTable::BOOL),
            );
            let redirected = match value {
                Operand::Expr(e) => engine.redirect_expr(e, v),
                Operand::Value(old) => engine.redirect_value_operand(NodeRef::Stmt(s), old, v),
            };
            assert!(redirected, "the `let` holds its value");
            return;
        }
        engine.body.for_each_child(n, |c| stack.push(c));
    }
}

/// Whether `value` is a bounds-check comparison over `var` — a relational
/// operator (`<`, `<=`, `>`, `>=`) with `var` as one operand, or the check's
/// own `var + shift < B` — in either the skeleton (`ExprKind::Binary`) or
/// promoted-operand (`ValueKind::Binary`) form. The eliminated check's
/// condition is exactly such a comparison, so this confirms the `let` being
/// constified is that comparison and not an unrelated binding reusing the
/// temp's local slot. `limit` is `None` where the temp holds the failing
/// predicate, which the check's `<` never is.
fn is_check_comparison(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    value: Operand,
    var: u32,
    limit: Option<Limit>,
) -> bool {
    let Some((left, op, right)) = binary_parts(engine.body, value) else {
        return false;
    };
    let reads_var = |op| operand_local(engine.body, op) == Some(var);
    let relational = matches!(
        op,
        NirBinaryOp::Lt | NirBinaryOp::LtEq | NirBinaryOp::Gt | NirBinaryOp::GtEq
    );
    let is_limit = limit.is_some_and(|limit| {
        op == NirBinaryOp::Lt
            && parse_limit(engine, binds, loop_body, left, right, var) == Some(limit)
    });
    (relational && (reads_var(left) || reads_var(right))) || is_limit
}

/// Whether the subtree under `block` re-binds any of `locals` via `let`, or
/// contains any `LetDestructure` (whose pattern could bind one). A per-
/// iteration re-binding would invalidate the loop-invariance the residual
/// relies on; `node_modifies` only tracks `Assign` / `&mut`, so `let`
/// re-definitions need this separate scan. (Fresh NIR mints a new local per
/// shadowing `let`, so this is a defensive guard against synthesized IR.)
fn subtree_redefines(engine: &Engine, block: BlockId, locals: &[u32]) -> bool {
    engine
        .body
        .find_in_nodes_under(NodeRef::Block(block), |n| {
            let NodeRef::Stmt(s) = n else { return None };
            match &engine.body.stmts[s].kind {
                StmtKind::Let { local_index, .. } => locals.contains(local_index).then_some(()),
                StmtKind::LetDestructure { .. } => Some(()),
                StmtKind::Expr(_)
                | StmtKind::Return { .. }
                | StmtKind::If { .. }
                | StmtKind::Loop { .. }
                | StmtKind::Break { .. }
                | StmtKind::Continue
                | StmtKind::LabeledBlock { .. } => None,
            }
        })
        .is_some()
}

/// Collapse a cleaned loop — `loop { if !(i CMP H) break; [local writes];
/// array_set(A, i, CONST); i += 1 }` — into one `array_fill` followed by those
/// writes replayed once at the last iterated `i`. The count is `H + 1 - i` for
/// `<=` and `H - i` for `<`; the wrapping `if` preserves the zero-iteration
/// case exactly. Where a store would fall out of bounds, the loop traps at it
/// and the fill traps whole, a wrapped `H + 1` included, so the two agree on
/// every input.
fn try_fill_idiom(
    engine: &mut Engine,
    binds: &Binds,
    descriptors: &[FunctionRef],
    fill_id: FuncId,
    fill: &FillLoop,
) -> bool {
    let (var, h, guard_le) = (fill.var, fill.bound, fill.guard_le);
    let loop_stmt = fill.loop_stmt;
    // The cleanup session since `fill` was taken may have moved or rewritten
    // the loop.
    let in_place = engine.body.blocks[fill.block].stmts.contains(&loop_stmt)
        && matches!(engine.body.stmts[loop_stmt].kind, StmtKind::Loop { body } if body == fill.loop_body);
    if !in_place {
        return false;
    }
    let stmts = engine.body.blocks[fill.loop_body].stmts.clone();
    // Shape: guard first, then pure lets, one array_set, and `i += 1` last.
    let n = stmts.len();
    if n < 3 {
        return false;
    }
    // Increment: `i = i + 1` as the last statement.
    let StmtKind::Expr(incr_op) = &engine.body.stmts[stmts[n - 1]].kind else {
        return false;
    };
    let Some(incr_e) = incr_op.as_expr() else {
        return false;
    };
    let ExprKind::Assign { target, value } = &engine.body.exprs[incr_e].kind else {
        return false;
    };
    if !matches!(&engine.body.exprs[*target].kind, ExprKind::Local { index, .. } if *index == var) {
        return false;
    }
    if parse_var_offset(engine, binds, *value) != Some((var, 1)) {
        return false;
    }
    // The array_set call just before the increment.
    let StmtKind::Expr(call_op) = &engine.body.stmts[stmts[n - 2]].kind else {
        return false;
    };
    let Some(call_e) = call_op.as_expr() else {
        return false;
    };
    let ExprKind::Call { func_id, args, .. } = &engine.body.exprs[call_e].kind else {
        return false;
    };
    if !callee_descriptor(descriptors, *func_id).is_builtin_named("array_set") || args.len() != 3 {
        return false;
    }
    let (arr_op, arr_is_mut) = (args[0].expr, args[0].is_mut);
    let idx_op = args[1].expr;
    let val_op = args[2].expr;
    // Index must be exactly `i` (offset 0).
    if parse_var_offset(engine, binds, idx_op) != Some((var, 0)) {
        return false;
    }
    // Value must be a constant (loop-invariant by construction, and safe to
    // re-emit once).
    let Operand::Value(val_v) = val_op else {
        return false;
    };
    if !matches!(
        engine.body.values.kind(val_v),
        ValueKind::Int(..) | ValueKind::Float(..) | ValueKind::Bool(_) | ValueKind::Char(_)
    ) {
        return false;
    }
    // Array operand: a (`&mut`) read of a local defined outside the loop —
    // pure, so evaluating it once instead of per iteration is exact.
    let arr_local = match arr_op {
        Operand::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr,
            } => match expr.as_expr().map(|ie| &engine.body.exprs[ie].kind) {
                Some(ExprKind::Local { index, .. }) => *index,
                _ => return false,
            },
            ExprKind::Local { index, .. } => *index,
            _ => return false,
        },
        Operand::Value(_) => return false,
    };
    // Middle statements are replayed verbatim at the last iterated `i`, so a
    // read of a local the sequence writes at or after it would see the wrong
    // iteration's value.
    let middle: Vec<StmtId> = stmts[1..n - 2].to_vec();
    let mut reserved = vec![var, arr_local];
    if let BoundKey::Local(h) = h {
        reserved.push(h);
    }
    let mut effects: Vec<Effects> = Vec::new();
    for &s in &middle {
        let Some(e) = replayable_effects(engine, s, &reserved) else {
            return false;
        };
        effects.push(e);
    }
    for (i, e) in effects.iter().enumerate() {
        let carried = |r: &u32| effects[i..].iter().any(|w| w.writes.contains(r));
        if e.reads.iter().any(carried) {
            return false;
        }
    }
    // A branch-guarded write is not the last iteration's to make, so it
    // survives only where nothing can tell which iteration made it last: the
    // slow arm alone names the local, and the version `if` runs once.
    let mut conditional = effects.iter().flat_map(|e| &e.conditional).peekable();
    if conditional.peek().is_some()
        && (block_repeats(engine.body, fill.parent)
            || conditional.any(|&l| !confined_to(engine, l, fill.scope)))
    {
        return false;
    }
    let span = engine.body.stmts[loop_stmt].span;
    let ty = engine.locals()[var as usize].type_id;
    let one = engine.body.values.int_typed(1, ty);

    // `H + 1` (for `<=`) / `H` (for `<`) — the exclusive upper end.
    let upper = |engine: &mut Engine| -> Operand {
        let h_read = bound_read(engine, var, h, span);
        if guard_le {
            alloc_binary(
                engine,
                h_read,
                NirBinaryOp::Add,
                Operand::Value(one),
                ty,
                span,
            )
        } else {
            h_read
        }
    };

    // What `i` holds where the fill replaces the loop: the constant it enters
    // at, written out so the guard and the fill fold, or else a read of it.
    let entry = induction_entry(engine, binds, fill.block, loop_stmt, fill.loop_body, var);
    let entry_read = |engine: &mut Engine| match entry {
        Some(c) => engine.const_operand(ValueKind::Int(c as u64, ty), ty),
        None => local_read(engine, var, span),
    };
    let upper_for_len = upper(engine);
    let i_read = entry_read(engine);
    let count = alloc_binary(engine, upper_for_len, NirBinaryOp::Sub, i_read, ty, span);
    let offset = entry_read(engine);
    let fill_call = engine.alloc_expr(
        ExprKind::call(
            fill_id,
            Vec::new(),
            CallArgs::free(vec![
                ArenaCallArg {
                    expr: arr_op,
                    is_mut: arr_is_mut,
                },
                ArenaCallArg {
                    expr: offset,
                    is_mut: false,
                },
                ArenaCallArg {
                    expr: val_op,
                    is_mut: false,
                },
                ArenaCallArg {
                    expr: count,
                    is_mut: false,
                },
            ]),
        ),
        TypeTable::UNIT,
        span,
    );
    let fill_stmt = engine.alloc_stmt(StmtKind::Expr(Operand::Expr(fill_call)), span);

    let mut body_stmts = vec![fill_stmt];
    // The fill consumed every iteration's store; what the middle statements
    // leave behind is the last iteration's, so set `i` to the value that
    // iteration saw (`H` for `<=`, `H - 1` for `<`) and run them once.
    if !middle.is_empty() {
        let last_iterated = if guard_le {
            bound_read(engine, var, h, span)
        } else {
            let h_read = bound_read(engine, var, h, span);
            alloc_binary(
                engine,
                h_read,
                NirBinaryOp::Sub,
                Operand::Value(one),
                ty,
                span,
            )
        };
        body_stmts.push(alloc_local_set(engine, var, last_iterated, span));
        body_stmts.extend(middle);
    }
    // `i`'s final value: `H + 1` for `<=`, `H` for `<`.
    let i_final = upper(engine);
    body_stmts.push(alloc_local_set(engine, var, i_final, span));

    // `if i CMP H { ... }` preserves the zero-iteration case.
    let i_read2 = entry_read(engine);
    let h_read2 = bound_read(engine, var, h, span);
    let op = if guard_le {
        NirBinaryOp::LtEq
    } else {
        NirBinaryOp::Lt
    };
    let enter = alloc_binary(engine, i_read2, op, h_read2, TypeTable::BOOL, span);
    let body_block = engine.alloc_block(body_stmts, span);
    let fill_if = engine.alloc_stmt(
        StmtKind::If {
            condition: enter,
            then_block: body_block,
            else_block: None,
        },
        span,
    );
    let mut stmts = engine.body.blocks[fill.block].stmts.clone();
    let at = stmts
        .iter()
        .position(|&s| s == loop_stmt)
        .expect("checked in place above");
    stmts[at] = fill_if;
    engine.set_block_stmts(fill.block, stmts);
    true
}

/// The locals one middle statement reads and writes.
struct Effects {
    reads: Vec<u32>,
    writes: Vec<u32>,
    /// The writes a branch guards, which the last iteration need not have made.
    conditional: Vec<u32>,
}

/// What `stmt` reads and writes, or `None` when running it once cannot stand
/// for the loop's last iteration. A trap is the effect of the iteration that
/// raises it, so a statement that may trap is not replayable either.
fn replayable_effects(engine: &Engine, stmt: StmtId, reserved: &[u32]) -> Option<Effects> {
    let body = &engine.body;
    let types = Some(engine.type_table());
    let mut eff = Effects {
        reads: Vec::new(),
        writes: Vec::new(),
        conditional: Vec::new(),
    };
    // A block that binds a local and yields it reads that local only to yield
    // it, so the read is its own write and not a value carried from before.
    let mut captured: Vec<u32> = Vec::new();
    let mut roots = vec![NodeRef::Stmt(stmt)];
    while let Some(root) = roots.pop() {
        let rejected = body.walk_nodes_under::<()>(root, |n| {
            if !pooled_operands_are_literal(body, n) {
                return ControlFlow::Break(());
            }
            match n {
                NodeRef::Block(_) => {}
                // A pattern binds locals of its own, which no walk over
                // expressions accounts for.
                NodeRef::Pat(_) => return ControlFlow::Break(()),
                NodeRef::Stmt(s) => match &body.stmts[s].kind {
                    StmtKind::Let { local_index, .. } => eff.writes.push(*local_index),
                    StmtKind::If { .. } => collect_writes(body, n, &mut eff.conditional),
                    StmtKind::LabeledBlock { label, .. } if has_break_to(body, n, label) => {
                        collect_writes(body, n, &mut eff.conditional);
                    }
                    StmtKind::Expr(_) | StmtKind::LabeledBlock { .. } => {}
                    _ => return ControlFlow::Break(()),
                },
                NodeRef::Expr(e) => match &body.exprs[e].kind {
                    ExprKind::Local { index, .. } => eff.reads.push(*index),
                    ExprKind::Unary {
                        op: NirUnaryOp::MutRef,
                        expr,
                    } => {
                        let Some(ExprKind::Local { index, .. }) =
                            expr.as_expr().map(|ie| &body.exprs[ie].kind)
                        else {
                            return ControlFlow::Break(());
                        };
                        eff.writes.push(*index);
                        return ControlFlow::Continue(false);
                    }
                    ExprKind::Assign { target, value } => {
                        let ExprKind::Local { index, .. } = &body.exprs[*target].kind else {
                            return ControlFlow::Break(());
                        };
                        eff.writes.push(*index);
                        if let Some(ve) = value.as_expr() {
                            roots.push(NodeRef::Expr(ve));
                        }
                        return ControlFlow::Continue(false);
                    }
                    ExprKind::LabeledBlock { label, .. } => {
                        if let Some((l, _)) = capture_block_binding(engine, Operand::Expr(e))
                            && local_read_count(body, NodeRef::Stmt(stmt), l) == 1
                        {
                            captured.push(l);
                        }
                        // A block nothing breaks out of runs to its end, so its
                        // writes are as unconditional as the block is.
                        if has_break_to(body, n, label) {
                            collect_writes(body, n, &mut eff.conditional);
                        }
                    }
                    ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Switch { .. } => {
                        collect_writes(body, n, &mut eff.conditional);
                    }
                    // `&&` / `||` short-circuit, so the right side runs only on
                    // the iterations the left side let through.
                    ExprKind::Binary {
                        op: NirBinaryOp::And | NirBinaryOp::Or,
                        right,
                        ..
                    } => {
                        if let Some(re) = right.as_expr() {
                            collect_writes(body, NodeRef::Expr(re), &mut eff.conditional);
                        }
                    }
                    ExprKind::Dead
                    | ExprKind::GlobalVarSet { .. }
                    | ExprKind::Call { .. }
                    | ExprKind::CmRawCall { .. }
                    | ExprKind::IndirectCall { .. }
                    | ExprKind::ClosureToCanonical { .. } => return ControlFlow::Break(()),
                    _ if expr_node_may_trap_typed(body, e, types) => return ControlFlow::Break(()),
                    _ => {}
                },
            }
            ControlFlow::Continue(true)
        });
        if rejected.is_some() {
            return None;
        }
    }
    if eff.writes.iter().any(|w| reserved.contains(w)) {
        return None;
    }
    eff.reads.retain(|r| !captured.contains(r));
    Some(eff)
}

/// Whether every pooled operand of `node` is a literal. Anything else is a
/// promoted expression, which hides reads and writes from a skeleton walk.
fn pooled_operands_are_literal(body: &Body, node: NodeRef) -> bool {
    let mut literal = true;
    body.for_each_operand(node, |op| {
        if let Operand::Value(v) = op {
            literal &= matches!(
                body.values.kind(v),
                ValueKind::Int(..) | ValueKind::Float(..) | ValueKind::Bool(_) | ValueKind::Char(_)
            );
        }
    });
    literal
}

/// Every local written anywhere under `node`.
fn collect_writes(body: &Body, node: NodeRef, out: &mut Vec<u32>) {
    body.for_each_node_under(node, |n| {
        if let Some(l) = local_written_by(body, n) {
            out.push(l);
        }
        if let NodeRef::Stmt(s) = n
            && let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
        {
            out.push(*local_index);
        }
    });
}

/// Whether local `l` is named nowhere in the body but under `version_if`. The
/// slow arm is then its only other reader, and an arm the fast one replaced
/// does not run.
fn confined_to(engine: &Engine, l: u32, version_if: StmtId) -> bool {
    let body = &engine.body;
    let root = NodeRef::Block(body.root());
    !mentions_local_except(body, root, Some(NodeRef::Stmt(version_if)), l)
}

/// Whether `block` sits inside a loop, and so may run more than once.
fn block_repeats(body: &Body, block: BlockId) -> bool {
    body.find_in_nodes_under(NodeRef::Block(body.root()), |n| {
        let NodeRef::Stmt(s) = n else { return None };
        let StmtKind::Loop { body: inner } = &body.stmts[s].kind else {
            return None;
        };
        block_under(body, *inner, block).then_some(())
    })
    .is_some()
}

/// Whether `block` is `root` or nested under it.
fn block_under(body: &Body, root: BlockId, block: BlockId) -> bool {
    root == block
        || body
            .find_in_nodes_under(NodeRef::Block(root), |n| {
                (n == NodeRef::Block(block)).then_some(())
            })
            .is_some()
}

/// How many times `root` reads local `l`. An assignment's target names a place
/// rather than reading one, so it does not count.
fn local_read_count(body: &Body, root: NodeRef, l: u32) -> usize {
    let mut count = 0;
    body.walk_nodes_under::<()>(root, |n| {
        if let NodeRef::Expr(e) = n {
            match &body.exprs[e].kind {
                ExprKind::Local { index, .. } if *index == l => count += 1,
                ExprKind::Assign { value, .. } => {
                    if let Some(ve) = value.as_expr() {
                        count += local_read_count(body, NodeRef::Expr(ve), l);
                    }
                    return ControlFlow::Continue(false);
                }
                _ => {}
            }
        }
        ControlFlow::Continue(true)
    });
    count
}

/// A `Let` statement re-binding local `l` to `value` (locals are
/// function-scoped slots, so a second `let` is a plain re-definition).
fn alloc_local_set(engine: &mut Engine, l: u32, value: Operand, span: Span) -> StmtId {
    let name = engine.local_name(l);
    let ty = engine.locals()[l as usize].type_id;
    let is_mut = engine.locals()[l as usize].is_mut;
    engine.alloc_stmt(
        StmtKind::Let {
            name,
            local_index: l,
            is_mut,
            type_id: ty,
            value: Some(value),
            skip_value_copy: true,
        },
        span,
    )
}
