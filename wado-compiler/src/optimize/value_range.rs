//! The range an integer value is in where a body reads it, from what the body
//! itself shows: constants, the value a local is bound to, a loop counting a
//! local up to a constant, the guards that dominate the read, and the
//! arithmetic and casts between them. A value none of them bounds is in its
//! type's range.
//!
//! [`bounds`](super::bounds) asks over a bare body, to clear a builtin's trap,
//! and [`guarded_narrowing`](super::guarded_narrowing) through the engine, to
//! drop a narrowing's mask. Each says how its locals are bound through
//! [`RangeEnv`].

use crate::const_eval::{self, Value};
use crate::nir::{FuncId, NirBinaryOp};
use crate::nir_arena::{ArenaCallArg, BlockId, Body, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::Engine;
use crate::nir_value_graph::ValueKind;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;
use crate::type_table::TypeTable;

use super::arena_query::{BodyView, binary_parts, operand_local, stmt_diverges};
use super::condition_implication::{Binds, collect_operands_as, if_parts, negated_operand};

/// Inclusive range.
pub(super) type Range = (i128, i128);

/// Bind-chain and arithmetic depth cap: past it a value is in its type's range.
const MAX_DEPTH: u32 = 16;

pub(super) trait RangeEnv: BodyView {
    fn parent(&self, node: NodeRef) -> Option<NodeRef>;
    fn binding(&mut self, local: u32) -> Binding;
    /// The `builtin::select` that `select_lowering` turned a guarding `if` into.
    fn select(&self) -> Option<FuncId>;
}

/// How a local is bound and written.
pub(super) enum Binding {
    /// Bound once and written nowhere else, so every read sees one value: by
    /// `def`, or as a parameter where `None`, to `value`, where a `let` gives
    /// one.
    Fixed {
        def: Option<StmtId>,
        value: Option<Operand>,
    },
    /// Bound once by a `let` to `entry`, and assigned once more: maybe a loop's
    /// counter.
    SteppedOnce {
        def: StmtId,
        entry: Operand,
    },
    Other,
}

/// A session's locals, as its engine tracks them.
pub(super) struct EngineRanges<'e, 'a> {
    engine: &'e mut Engine<'a>,
    select: Option<FuncId>,
}

impl<'e, 'a> EngineRanges<'e, 'a> {
    pub fn new(engine: &'e mut Engine<'a>, select: Option<FuncId>) -> Self {
        Self { engine, select }
    }
}

impl BodyView for EngineRanges<'_, '_> {
    fn body(&self) -> &Body {
        self.engine.body
    }

    fn types(&self) -> &TypeTable {
        self.engine.type_table()
    }
}

impl RangeEnv for EngineRanges<'_, '_> {
    fn parent(&self, node: NodeRef) -> Option<NodeRef> {
        self.engine.parent_of(node)
    }

    fn binding(&mut self, local: u32) -> Binding {
        let e = &mut *self.engine;
        let def = e.local_def(local);
        let value = def.and_then(|d| match e.body.stmts[d].kind {
            StmtKind::Let { value, .. } => value,
            _ => None,
        });
        if e.local_has_one_version(local) {
            // A pattern binding has no statement to stop the walk for guards
            // at, so a guard ahead of it may read an earlier iteration's value.
            return match def {
                Some(_) => Binding::Fixed { def, value },
                None if e.local_bindings(local) == 0 => Binding::Fixed { def, value },
                None => Binding::Other,
            };
        }
        match (def, value) {
            (Some(def), Some(entry))
                if e.local_bindings(local) == 1
                    && e.local_assigned_values(local)
                        .is_some_and(|v| v.count() == 1) =>
            {
                Binding::SteppedOnce { def, entry }
            }
            _ => Binding::Other,
        }
    }

    fn select(&self) -> Option<FuncId> {
        self.select
    }
}

/// The range of `op` where `at` reads it, or `None` when it is not an integer,
/// a `char` or a `bool`.
pub(super) fn range_at(env: &mut impl RangeEnv, op: Operand, at: NodeRef) -> Option<Range> {
    range(env, op, at, 0)
}

/// The range of `prim`'s values.
pub(super) fn prim_range(prim: PrimitiveType) -> Option<Range> {
    match prim {
        PrimitiveType::Bool => Some((0, 1)),
        PrimitiveType::Char => Some((0, i128::from(u32::from(char::MAX)))),
        _ => prim.int_range(),
    }
}

/// A loop that counts a local up to a constant:
/// `let x = e; loop { if !(x < N) { break; } ..; x = x + 1; .. }`, the step
/// a statement of the loop's own, its operand `x` or a copy of it bound there.
pub(super) struct CountedLoop {
    pub counter: u32,
    /// The counter's range from the guard to the step, which reads it.
    pub interior: Range,
    /// The step's position among the loop's statements.
    step: usize,
    /// No `continue` skips the step, so the loop ends.
    pub ends: bool,
    /// The counter enters at one value, so the loop's count is a constant.
    pub fixed_entry: bool,
}

impl CountedLoop {
    /// The counter's range at the loop's statement `i`, past the guard.
    fn at(&self, i: usize) -> Range {
        assert!(i > 0, "the guard reads the counter before it is checked");
        if i <= self.step {
            self.interior
        } else {
            (self.interior.0 + 1, self.interior.1 + 1)
        }
    }
}

pub(super) fn counted_loop(env: &mut impl RangeEnv, loop_stmt: StmtId) -> Option<CountedLoop> {
    counted_loop_at(env, loop_stmt, 0)
}

fn range(env: &mut impl RangeEnv, op: Operand, at: NodeRef, depth: u32) -> Option<Range> {
    let own = type_range(env, env.body().operand_type(op))?;
    if depth > MAX_DEPTH {
        return Some(own);
    }
    let found = if let Some(c) = int_const(env, op) {
        Some((c, c))
    } else if let Some(local) = operand_local(env.body(), op) {
        // A guard bounds one side, and the type the other.
        let (lo, hi) = local_range(env, local, at, depth).unwrap_or(own);
        return Some((lo.max(own.0), hi.min(own.1)));
    } else if let Some((l, bin, r)) = binary_parts(env.body(), op) {
        let (a, b) = (range(env, l, at, depth + 1), range(env, r, at, depth + 1));
        let width = const_eval::prim_of(env.body().operand_type(op), env.types())
            .map(const_eval::int_bit_width)
            .expect("an operand with a range is a primitive");
        a.zip(b).and_then(|(a, b)| binary_range(bin, a, b, width))
    } else if let Some(x) = cast_operand(env, op) {
        range(env, x, at, depth + 1)
    } else {
        None
    };
    // A value outside its type's range wrapped, or was cast with a wrap.
    Some(
        found
            .filter(|r| own.0 <= r.0 && r.1 <= own.1)
            .unwrap_or(own),
    )
}

fn type_range(env: &impl RangeEnv, ty: TypeId) -> Option<Range> {
    prim_range(const_eval::prim_of(ty, env.types())?)
}

fn int_const(env: &impl RangeEnv, op: Operand) -> Option<i128> {
    let Operand::Value(v) = op else {
        return None;
    };
    match env.body().values.const_of(v, env.types())? {
        Value::Int { value, prim } => Some(if prim_range(prim)?.0 < 0 {
            i128::from(value.cast_signed())
        } else {
            i128::from(value)
        }),
        Value::Char(c) => Some(i128::from(u32::from(c))),
        Value::Bool(b) => Some(i128::from(b)),
        _ => None,
    }
}

fn local_range(env: &mut impl RangeEnv, local: u32, at: NodeRef, depth: u32) -> Option<Range> {
    match env.binding(local) {
        Binding::Fixed { def, value } => {
            let guarded = guards(env, local, at, def);
            let bound = match (def, value) {
                (Some(def), Some(value)) => range(env, value, NodeRef::Stmt(def), depth + 1),
                _ => None,
            };
            Some(bound.map_or(guarded, |b| (b.0.max(guarded.0), b.1.min(guarded.1))))
        }
        Binding::SteppedOnce { .. } => counter_range(env, local, at, depth),
        Binding::Other => None,
    }
}

/// The range the guards dominating `at` hold `local` in. Walked up to the
/// binding `def`: a guard ahead of it read no value of `local`, or an earlier
/// iteration's.
fn guards(env: &impl RangeEnv, local: u32, at: NodeRef, def: Option<StmtId>) -> Range {
    let body = env.body();
    let mut range = (i128::MIN, i128::MAX);
    let mut holds = |cond: Operand, held: bool| learn(env, local, cond, held, &mut range);
    let mut child = at;
    while let Some(parent) = env.parent(child) {
        if let NodeRef::Block(b) = parent {
            let stmts = &body.blocks[b].stmts;
            let before = &stmts[..position(stmts, child)];
            let def_at = def.and_then(|d| before.iter().position(|&s| s == d));
            for &s in &before[def_at.map_or(0, |i| i + 1)..] {
                if let Some(cond) = exit_guard(env, s) {
                    holds(cond, false);
                }
            }
            if def_at.is_some() {
                break;
            }
        } else if let Some((condition, then_block, else_block)) = if_parts(env, parent) {
            if child == NodeRef::Block(then_block) {
                holds(condition, true);
            } else if else_block.is_some_and(|b| child == NodeRef::Block(b)) {
                holds(condition, false);
            }
        } else if let NodeRef::Expr(call) = parent
            // Both arms run, and only the chosen one's value is read, so the
            // guard holds for a read that is the arm itself. One nested deeper
            // feeds a consumer that runs either way and may trap on it.
            && child == at
            && let ExprKind::Call { func_id, args, .. } = &body.exprs[call].kind
            && Some(*func_id) == env.select()
            && let [condition, then_arm, else_arm] = &args[..]
        {
            let arm = |a: &ArenaCallArg| a.expr.as_expr().map(NodeRef::Expr) == Some(child);
            if arm(then_arm) {
                holds(condition.expr, true);
            } else if arm(else_arm) {
                holds(condition.expr, false);
            }
        }
        child = parent;
    }
    range
}

/// Where `child`, a child of the block holding `stmts`, sits in it.
fn position(stmts: &[StmtId], child: NodeRef) -> usize {
    let NodeRef::Stmt(child) = child else {
        panic!("a block's children are its statements");
    };
    stmts
        .iter()
        .position(|&s| s == child)
        .expect("a child of a block is one of its statements")
}

/// The condition of `if cond { … }` with no `else` and a `then` that never
/// falls through, so `cond` is false past it: a `return`, a `break`, a panic.
fn exit_guard(env: &impl RangeEnv, s: StmtId) -> Option<Operand> {
    let (cond, then_block, None) = stmt_if(env, s)? else {
        return None;
    };
    env.body().blocks[then_block]
        .stmts
        .iter()
        .any(|&t| stmt_diverges(env.body(), t, env.types()))
        .then_some(cond)
}

/// The parts of the `if` the statement `s` is: an `if` statement, or an `if`
/// expression whose value is discarded.
fn stmt_if(env: &impl RangeEnv, s: StmtId) -> Option<(Operand, BlockId, Option<BlockId>)> {
    match env.body().stmts[s].kind {
        StmtKind::Expr(Operand::Expr(e)) => if_parts(env, NodeRef::Expr(e)),
        _ => if_parts(env, NodeRef::Stmt(s)),
    }
}

/// Narrow `range` to where `cond` evaluates to `held`: through `!`, and into
/// each operand of a conjunction that held or a disjunction that failed.
fn learn(env: &impl RangeEnv, local: u32, cond: Operand, held: bool, range: &mut Range) {
    if let Some(inner) = negated_operand(env, &Binds::default(), cond) {
        return learn(env, local, inner, !held, range);
    }
    let mut parts = Vec::new();
    collect_operands_as(env, &Binds::default(), cond, held, &mut parts);
    if let [part] = parts[..] {
        if let Some((lo, hi)) = comparison_range(env, part, local, held) {
            *range = (range.0.max(lo), range.1.min(hi));
        }
        return;
    }
    for part in parts {
        learn(env, local, part, held, range);
    }
}

/// The range, unbounded on one side, `local` is in where the comparison `op`
/// evaluates to `holds`: `local`, or a widening of it, against a constant,
/// either side.
fn comparison_range(env: &impl RangeEnv, op: Operand, local: u32, holds: bool) -> Option<Range> {
    let (left, cmp, right) = binary_parts(env.body(), op)?;
    let (cmp, (own, seen), c) = if let Some(seen) = seen_as(env, left, local) {
        (cmp, seen, int_const(env, right)?)
    } else {
        let seen = seen_as(env, right, local)?;
        (cmp.converse()?, seen, int_const(env, left)?)
    };
    let cmp = if holds { cmp } else { cmp.opposite()? };
    let (lo, hi) = match cmp {
        NirBinaryOp::Lt => (i128::MIN, c - 1),
        NirBinaryOp::LtEq => (i128::MIN, c),
        NirBinaryOp::Gt => (c + 1, i128::MAX),
        NirBinaryOp::GtEq => (c, i128::MAX),
        NirBinaryOp::Eq => (c, c),
        _ => return None,
    };
    if seen.0 <= own.0 {
        // A widening that keeps every value.
        return Some((lo, hi));
    }
    // A signed `local` read as a wider-or-equal unsigned type: a negative value
    // reads above every non-negative one, so only a bound below the signed
    // maximum keeps it out.
    (hi <= own.1).then_some((lo.max(0), hi))
}

/// The range of `local`'s type, and of the type `op` reads it as: its own, or
/// one at least as wide that a cast reinterprets it to, as
/// `unsigned_range_check` writes `x as u32`.
fn seen_as(env: &impl RangeEnv, op: Operand, local: u32) -> Option<(Range, Range)> {
    let body = env.body();
    let seen = type_range(env, body.operand_type(op))?;
    if operand_local(body, op) == Some(local) {
        return Some((seen, seen));
    }
    let x = cast_operand(env, op)?;
    let own = type_range(env, body.operand_type(x))?;
    (operand_local(body, x) == Some(local) && seen.1 >= own.1).then_some((own, seen))
}

/// The operand of the cast `op`, skeleton or promoted.
fn cast_operand(env: &impl RangeEnv, op: Operand) -> Option<Operand> {
    match op {
        Operand::Expr(e) => match env.body().exprs[e].kind {
            ExprKind::Cast { expr, .. } => Some(expr),
            _ => None,
        },
        Operand::Value(v) => match *env.body().values.kind(v) {
            ValueKind::Cast { operand, .. } => Some(Operand::Value(operand)),
            _ => None,
        },
    }
}

/// The range of a counter where `at`, in the loop counting it and past its
/// guard, reads it.
fn counter_range(env: &mut impl RangeEnv, local: u32, at: NodeRef, depth: u32) -> Option<Range> {
    let mut child = at;
    while let Some(parent) = env.parent(child) {
        if let NodeRef::Block(b) = parent
            && let Some(NodeRef::Stmt(loop_stmt)) = env.parent(parent)
            && matches!(env.body().stmts[loop_stmt].kind, StmtKind::Loop { body } if body == b)
        {
            let i = position(&env.body().blocks[b].stmts, child);
            if i > 0
                && let Some(counted) = counted_loop_at(env, loop_stmt, depth + 1)
                && counted.counter == local
            {
                return Some(counted.at(i));
            }
        }
        child = parent;
    }
    None
}

fn counted_loop_at(env: &mut impl RangeEnv, loop_stmt: StmtId, depth: u32) -> Option<CountedLoop> {
    let StmtKind::Loop { body: loop_body } = env.body().stmts[loop_stmt].kind else {
        return None;
    };
    let stmts = env.body().blocks[loop_body].stmts.clone();
    let (&guard, _) = stmts.split_first()?;
    let (counter, last) = counter_exit(env, guard, depth)?;
    let Binding::SteppedOnce { def, entry } = env.binding(counter) else {
        return None;
    };
    let step = (1..stmts.len()).find(|&i| assigns(env, stmts[i], counter))?;
    if !increments(env, &stmts[..step], stmts[step], counter, depth) {
        return None;
    }
    let Some(NodeRef::Block(outer)) = env.parent(NodeRef::Stmt(loop_stmt)) else {
        return None;
    };
    let outer = &env.body().blocks[outer].stmts;
    if !outer[..position(outer, NodeRef::Stmt(loop_stmt))].contains(&def) {
        return None;
    }
    let (lo, hi) = range(env, entry, NodeRef::Stmt(def), depth + 1)?;
    let ends = !stmts[1..=step]
        .iter()
        .any(|&s| continues_this_loop(env.body(), NodeRef::Stmt(s)));
    Some(CountedLoop {
        counter,
        interior: (lo, last.max(lo)),
        step,
        ends,
        fixed_entry: lo == hi,
    })
}

/// Whether `stmt` is an assignment to `local`.
fn assigns(env: &impl RangeEnv, stmt: StmtId, local: u32) -> bool {
    let body = env.body();
    matches!(body.stmts[stmt].kind, StmtKind::Expr(Operand::Expr(e))
        if matches!(body.exprs[e].kind, ExprKind::Assign { target, .. }
            if matches!(body.exprs[target].kind, ExprKind::Local { index, .. } if index == local)))
}

/// `if !(x < N) { break; }` (or `<=`, or `x >= N` / `x > N`): the counter and
/// the last value the interior sees. Refused where the step could wrap.
fn counter_exit(env: &mut impl RangeEnv, guard: StmtId, depth: u32) -> Option<(u32, i128)> {
    let (cond, then_block, None) = stmt_if(env, guard)? else {
        return None;
    };
    let is_bare_break = matches!(
        env.body().blocks[then_block].stmts.as_slice(),
        &[s] if matches!(
            env.body().stmts[s].kind,
            StmtKind::Break { label: None, value: None }
        )
    );
    if !is_bare_break {
        return None;
    }
    let (exit, negated) = match negated_operand(env, &Binds::default(), cond) {
        Some(inner) => (inner, true),
        None => (cond, false),
    };
    let (l, op, r) = binary_parts(env.body(), exit)?;
    let counter = operand_local(env.body(), l)?;
    let (n, n_hi) = range(env, r, NodeRef::Stmt(guard), depth + 1)?;
    if n != n_hi {
        return None;
    }
    // The last value the interior sees; the step must reach one past it.
    let last = match (negated, op) {
        (true, NirBinaryOp::Lt) | (false, NirBinaryOp::GtEq) => n - 1,
        (true, NirBinaryOp::LtEq) | (false, NirBinaryOp::Gt) => n,
        _ => return None,
    };
    let (_, max) = type_range(env, env.body().operand_type(l))?;
    (last < max).then_some((counter, last))
}

/// Whether the assignment `step` is `counter = counter + 1`, where `counter` on
/// the right may be a copy of it one of the statements `before` binds.
fn increments(
    env: &mut impl RangeEnv,
    before: &[StmtId],
    step: StmtId,
    counter: u32,
    depth: u32,
) -> bool {
    let StmtKind::Expr(Operand::Expr(e)) = env.body().stmts[step].kind else {
        unreachable!("`assigns` found the step");
    };
    let ExprKind::Assign { value, .. } = env.body().exprs[e].kind else {
        unreachable!("`assigns` found the step");
    };
    let Some((l, NirBinaryOp::Add, r)) = binary_parts(env.body(), value) else {
        return false;
    };
    let mut reads_counter = |op: Operand| {
        let Some(local) = operand_local(env.body(), op) else {
            return false;
        };
        if local == counter {
            return true;
        }
        let Binding::Fixed {
            def: Some(def),
            value: Some(value),
        } = env.binding(local)
        else {
            return false;
        };
        before.contains(&def) && operand_local(env.body(), value) == Some(counter)
    };
    let other = if reads_counter(l) {
        r
    } else if reads_counter(r) {
        l
    } else {
        return false;
    };
    range(env, other, NodeRef::Stmt(step), depth + 1) == Some((1, 1))
}

/// The range of `a op b`, where the result is `width` bits wide.
fn binary_range(op: NirBinaryOp, a: Range, b: Range, width: u32) -> Option<Range> {
    match op {
        NirBinaryOp::Add => Some((a.0.checked_add(b.0)?, a.1.checked_add(b.1)?)),
        NirBinaryOp::Sub => Some((a.0.checked_sub(b.1)?, a.1.checked_sub(b.0)?)),
        NirBinaryOp::Mul => {
            let products = [
                a.0.checked_mul(b.0)?,
                a.0.checked_mul(b.1)?,
                a.1.checked_mul(b.0)?,
                a.1.checked_mul(b.1)?,
            ];
            Some((*products.iter().min()?, *products.iter().max()?))
        }
        // A non-negative side masks the other into `0..=` its own maximum.
        NirBinaryOp::BitAnd => match (a.0 >= 0, b.0 >= 0) {
            (true, true) => Some((0, a.1.min(b.1))),
            (true, false) => Some((0, a.1)),
            (false, true) => Some((0, b.1)),
            (false, false) => None,
        },
        // A shift takes its amount modulo the width, so only one below it is
        // the amount written.
        NirBinaryOp::Shr if a.0 >= 0 && b.0 == b.1 && (0..i128::from(width)).contains(&b.0) => {
            Some((a.0 >> b.0, a.1 >> b.0))
        }
        _ => None,
    }
}

/// Whether `node` holds a `continue` that restarts the loop whose body it sits
/// in, rather than one of a loop nested inside it.
pub(super) fn continues_this_loop(body: &Body, node: NodeRef) -> bool {
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::Continue => return true,
            StmtKind::Loop { .. } => return false,
            _ => {}
        },
        NodeRef::Expr(_) | NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    let mut found = false;
    body.for_each_child(node, |c| found |= continues_this_loop(body, c));
    found
}
