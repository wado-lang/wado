//! Checks proved from linear relations between `i32` locals rather than from
//! one induction variable: `cmp < max_len`, `max_len <= len - pos` and
//! `chain <= pos - 1` put `chain + cmp` under `len`, whichever local the loop
//! steps.
//!
//! A walk over the body in evaluation order keeps the facts that hold at each
//! point: the conditions a branch or a short-circuit passed, the conditions an
//! early exit refuted, each `let x = a ± b` and `let x = select(a < b, a, b)`,
//! and `x >= 0` for a local the loop only raises. A fact is a linear form over
//! locals known `>= 0`, and an arithmetic one holds only where its sum does not
//! wrap, which is proved from the facts before it. A check is proved by
//! Fourier–Motzkin elimination over the facts and its own negation, all over
//! the rationals, which a contradiction there makes true over the integers.
//!
//! What no fact proves may follow from a relation between locals a loop never
//! writes, which the loop then tests once, at its entry, in `i64`: the loop
//! becomes `if <relation> { <clone, checks deleted> } else { <original> }`.

use std::rc::Rc;

use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FunctionRef, NirBinaryOp};
use crate::nir_arena::{BlockId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::Engine;
use crate::nir_value_graph::ValueKind;
use crate::optimize::arena_query::{
    binary_parts, is_pure_operand, local_read, local_written_by, operand_local,
};
use crate::optimize::condition_implication::{
    Binds, Conjunct, LeConjunct, build_copy_bindings, check_conjuncts_with_le, choice_arms,
    eliminate_condition, negated_operand, panic_guard_check, parse_const_i64, resolve,
};
use crate::optimize::dce::callee_descriptor;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::{alloc_binary, alloc_pred};

const MIN: i128 = i32::MIN as i128;
const MAX: i128 = i32::MAX as i128;

/// The rows an elimination may hold before it gives up, and the coefficient a
/// row may reach: past either, the proof is not worth its compile time.
const ROW_CAP: usize = 256;
const COEFF_CAP: i128 = 1 << 40;
/// The facts one proof reads, the latest learned.
const FACT_CAP: usize = 32;
/// How deep an arithmetic operand nests before it reads as no form.
const LIN_DEPTH: u32 = 8;
/// What a residual row may hold and still be evaluated in `i64` unwrapped.
const RESIDUAL_TERMS: usize = 6;
const RESIDUAL_COEFF: i128 = 1 << 20;
const RESIDUAL_KONST: i128 = 1 << 40;
/// The relations one versioned loop tests at entry.
const RESIDUAL_ROWS: usize = 6;

/// `Σ c·x + k`, its terms sorted by local and none zero.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Lin {
    terms: Vec<(u32, i128)>,
    k: i128,
}

impl Lin {
    fn konst(k: i128) -> Lin {
        Lin {
            terms: Vec::new(),
            k,
        }
    }

    fn var(v: u32) -> Lin {
        Lin {
            terms: vec![(v, 1)],
            k: 0,
        }
    }

    /// `self + scale · other`.
    fn plus(&self, other: &Lin, scale: i128) -> Lin {
        assert!(
            scale.abs() <= COEFF_CAP,
            "a scale past the coefficient cap overflows the product"
        );
        let mut terms = Vec::with_capacity(self.terms.len() + other.terms.len());
        let (mut i, mut j) = (0, 0);
        while i < self.terms.len() || j < other.terms.len() {
            let a = self.terms.get(i);
            let b = other.terms.get(j);
            let (v, c) = match (a, b) {
                (Some(&(va, ca)), Some(&(vb, cb))) if va == vb => {
                    i += 1;
                    j += 1;
                    (va, ca + scale * cb)
                }
                (Some(&(va, ca)), Some(&(vb, _))) if va < vb => {
                    i += 1;
                    (va, ca)
                }
                (Some(&(va, ca)), None) => {
                    i += 1;
                    (va, ca)
                }
                (_, Some(&(vb, cb))) => {
                    j += 1;
                    (vb, scale * cb)
                }
                (None, None) => unreachable!("the loop runs while either side has terms"),
            };
            if c != 0 {
                terms.push((v, c));
            }
        }
        Lin {
            terms,
            k: self.k + scale * other.k,
        }
    }

    fn scaled(&self, s: i128) -> Lin {
        Lin::konst(0).plus(self, s)
    }

    fn coeff(&self, v: u32) -> i128 {
        self.terms
            .iter()
            .find(|&&(t, _)| t == v)
            .map_or(0, |&(_, c)| c)
    }

    fn mentions(&self, v: u32) -> bool {
        self.terms.iter().any(|&(t, _)| t == v)
    }

    /// The negation of `self >= 0` over the integers: `-self - 1 >= 0`.
    fn negated(&self) -> Lin {
        let mut n = self.scaled(-1);
        n.k -= 1;
        n
    }

    /// Divide through by the coefficients' gcd, flooring the constant, which
    /// keeps every integer solution. `None` past the caps.
    fn normalized(mut self) -> Option<Lin> {
        let g = self.terms.iter().fold(0, |g, &(_, c)| gcd(g, c.abs()));
        if g > 1 {
            for t in &mut self.terms {
                t.1 /= g;
            }
            self.k = self.k.div_euclid(g);
        }
        self.within_caps().then_some(self)
    }

    /// Whether the product of two such forms, and the sum of two products,
    /// fits an `i128`.
    fn within_caps(&self) -> bool {
        self.terms.iter().all(|&(_, c)| c.abs() <= COEFF_CAP)
            && self.k.abs() <= COEFF_CAP * COEFF_CAP
    }
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// `row >= 0`, holding wherever each of `needs` lies in `i32`'s range.
struct Fact {
    row: Lin,
    needs: Vec<Lin>,
}

impl Fact {
    fn mentions(&self, v: u32) -> bool {
        self.row.mentions(v) || self.needs.iter().any(|n| n.mentions(v))
    }

    fn vars(&self) -> impl Iterator<Item = u32> + '_ {
        self.row
            .terms
            .iter()
            .chain(self.needs.iter().flat_map(|n| &n.terms))
            .map(|&(v, _)| v)
    }
}

type Facts = Vec<Rc<Fact>>;

/// The locals a subtree may write: every one, where a pattern binds some.
#[derive(Clone)]
enum Writes {
    All,
    Locals(IndexSet<u32>),
}

impl Writes {
    fn contains(&self, l: u32) -> bool {
        match self {
            Writes::All => true,
            Writes::Locals(set) => set.contains(&l),
        }
    }

    fn of(engine: &Engine, node: NodeRef) -> Writes {
        let mut set = IndexSet::default();
        let all = engine
            .body
            .find_in_nodes_under(node, |n| {
                match n {
                    NodeRef::Stmt(s) => match &engine.body.stmts[s].kind {
                        StmtKind::Let {
                            local_index,
                            value: Some(_),
                            ..
                        } => {
                            set.insert(*local_index);
                        }
                        StmtKind::LetDestructure { .. } => return Some(()),
                        _ => {}
                    },
                    NodeRef::Expr(e) => {
                        if matches!(engine.body.exprs[e].kind, ExprKind::Match { .. }) {
                            return Some(());
                        }
                        if let Some(l) = local_written_by(engine.body, n) {
                            set.insert(l);
                        }
                    }
                    NodeRef::Block(_) | NodeRef::Pat(_) => {}
                }
                None
            })
            .is_some();
        if all {
            Writes::All
        } else {
            Writes::Locals(set)
        }
    }
}

fn invalidate(facts: &mut Facts, writes: &Writes) {
    match writes {
        Writes::All => facts.clear(),
        Writes::Locals(set) => facts.retain(|f| !f.vars().any(|v| set.contains(&v))),
    }
}

fn invalidate_one(facts: &mut Facts, l: u32) {
    facts.retain(|f| !f.mentions(l));
}

/// One row of an elimination: whether it descends from the negated goal, and
/// how many `i32` range rows it took in.
#[derive(Clone)]
struct Row {
    lin: Lin,
    from_goal: bool,
    ranges: u32,
}

impl Row {
    fn fact(lin: Lin) -> Row {
        Row {
            lin,
            from_goal: false,
            ranges: 0,
        }
    }

    fn range(lin: Lin) -> Row {
        Row {
            lin,
            from_goal: false,
            ranges: 1,
        }
    }
}

enum Projection {
    Contradiction,
    Rows(Vec<Row>),
    TooLarge,
}

/// Eliminate `vars` from `rows`.
fn project(rows: Vec<Row>, vars: &[u32]) -> Projection {
    let mut rows: Vec<Row> = rows
        .into_iter()
        .filter_map(|r| {
            Some(Row {
                lin: r.lin.normalized()?,
                ..r
            })
        })
        .collect();
    let mut left: Vec<u32> = vars.to_vec();
    while !left.is_empty() {
        // The variable whose elimination makes the fewest rows.
        let (at, _) = left
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let pos = rows.iter().filter(|r| r.lin.coeff(v) > 0).count();
                let neg = rows.iter().filter(|r| r.lin.coeff(v) < 0).count();
                (i, pos * neg)
            })
            .min_by_key(|&(_, n)| n)
            .expect("`left` is not empty");
        let v = left.swap_remove(at);
        let (with, mut next): (Vec<Row>, Vec<Row>) =
            rows.into_iter().partition(|r| r.lin.mentions(v));
        for p in with.iter().filter(|r| r.lin.coeff(v) > 0) {
            for n in with.iter().filter(|r| r.lin.coeff(v) < 0) {
                let a = p.lin.coeff(v);
                let b = -n.lin.coeff(v);
                let Some(lin) = p.lin.scaled(b).plus(&n.lin, a).normalized() else {
                    continue;
                };
                let row = Row {
                    lin,
                    from_goal: p.from_goal || n.from_goal,
                    ranges: p.ranges + n.ranges,
                };
                if row.lin.terms.is_empty() {
                    if row.lin.k < 0 {
                        return Projection::Contradiction;
                    }
                    continue;
                }
                add_row(&mut next, row);
                if next.len() > ROW_CAP {
                    return Projection::TooLarge;
                }
            }
        }
        rows = next;
    }
    Projection::Rows(rows)
}

/// Add `row`, keeping one row per set of terms: the strongest, and of two
/// equally strong, the one that does not descend from the goal.
fn add_row(rows: &mut Vec<Row>, row: Row) {
    if let Some(old) = rows.iter_mut().find(|r| r.lin.terms == row.lin.terms) {
        if row.lin.k < old.lin.k || (row.lin.k == old.lin.k && !row.from_goal) {
            *old = row;
        }
        return;
    }
    rows.push(row);
}

/// What a proof may assume beyond its facts: nothing, or one relation per goal
/// over the locals `writes` leaves alone.
#[derive(Clone, Copy)]
enum Allow<'a> {
    Nothing,
    Invariant(&'a Writes),
}

/// One proof's facts and the relations it has assumed so far.
struct Proof<'a> {
    base: Vec<Row>,
    residual: Vec<Lin>,
    allow: Allow<'a>,
}

impl<'a> Proof<'a> {
    fn new(allow: Allow<'a>) -> Self {
        Proof {
            base: Vec::new(),
            residual: Vec::new(),
            allow,
        }
    }

    /// Whether `goal >= 0` follows, assuming a relation where `allow` lets it.
    fn holds(&mut self, goal: &Lin) -> bool {
        let mut rows: Vec<Row> = self.base.clone();
        rows.extend(self.residual.iter().cloned().map(Row::fact));
        rows.push(Row {
            lin: goal.negated(),
            from_goal: true,
            ranges: 0,
        });
        let mut vars: Vec<u32> = Vec::new();
        for r in &rows {
            for &(v, _) in &r.lin.terms {
                if !vars.contains(&v) {
                    vars.push(v);
                }
            }
        }
        for &v in &vars {
            rows.push(Row::range(Lin::var(v).plus(&Lin::konst(-MIN), 1)));
            rows.push(Row::range(Lin::konst(MAX).plus(&Lin::var(v), -1)));
        }
        let writes = match self.allow {
            Allow::Nothing => return matches!(project(rows, &vars), Projection::Contradiction),
            Allow::Invariant(writes) => writes,
        };
        let (varying, fixed): (Vec<u32>, Vec<u32>) =
            vars.iter().partition(|&&v| writes.contains(v));
        let rows = match project(rows, &varying) {
            Projection::Contradiction => return true,
            Projection::TooLarge => return false,
            Projection::Rows(rows) => rows,
        };
        if let Projection::Contradiction = project(rows.clone(), &fixed) {
            return true;
        }
        let Some(pick) = rows
            .iter()
            .filter(|r| r.from_goal && fits_residual(&r.lin))
            // A row the range rows went into is one a cancelled `i32::MAX`
            // weakened, whose refutation the locals seldom meet.
            .min_by_key(|r| {
                let coeffs: i128 = r.lin.terms.iter().map(|&(_, c)| c.abs()).sum();
                (r.ranges, r.lin.terms.len(), coeffs, r.lin.k.abs())
            })
        else {
            return false;
        };
        // The relation that refutes the row: the rows left are then infeasible
        // for every value of the locals the loop leaves alone.
        self.residual.push(pick.lin.negated());
        true
    }

    fn in_range(&mut self, e: &Lin) -> bool {
        let floor = e.plus(&Lin::konst(-MIN), 1);
        let ceiling = Lin::konst(MAX).plus(e, -1);
        self.holds(&floor) && self.holds(&ceiling)
    }
}

fn fits_residual(lin: &Lin) -> bool {
    !lin.terms.is_empty()
        && lin.terms.len() <= RESIDUAL_TERMS
        && lin.terms.iter().all(|&(_, c)| c.abs() <= RESIDUAL_COEFF)
        && lin.k.abs() < RESIDUAL_KONST
}

/// Drop each relation the others imply with the range rows alone. The facts
/// stay out of it: one may hold only through the relation being dropped.
fn minimize(residual: &mut Vec<Lin>) {
    let mut i = residual.len();
    while i > 0 {
        i -= 1;
        let mut proof = Proof::new(Allow::Nothing);
        proof.residual.clone_from(residual);
        let r = proof.residual.remove(i);
        if proof.holds(&r) {
            residual.remove(i);
        }
    }
}

/// A goal of a check: `row >= 0`, where each of `needs` lies in range.
struct Goal {
    row: Lin,
    needs: Vec<Lin>,
}

/// A check the walk proved, outright or under a relation its loop tests.
struct Found {
    holder: NodeRef,
    cond: Operand,
    under: Option<(StmtId, BlockId, Vec<Lin>)>,
}

struct LoopCtx {
    stmt: StmtId,
    parent: BlockId,
    writes: Writes,
}

struct Walk<'w, 'e> {
    engine: &'w Engine<'e>,
    binds: &'w Binds,
    descriptors: &'w [FunctionRef],
    address_taken: &'w IndexSet<u32>,
    /// The relations each fast clone's entry tested.
    assumed: &'w IndexMap<BlockId, Vec<Lin>>,
    /// Whether a check may be proved under a relation its loop tests.
    versioning: bool,
    loops: Vec<LoopCtx>,
    /// The locals the enclosing loops only raise, and whether a raise was
    /// found that may wrap.
    inductions: IndexMap<u32, bool>,
    found: Vec<Found>,
}

impl Walk<'_, '_> {
    fn ty(&self, op: Operand) -> Option<TypeId> {
        match op {
            Operand::Expr(e) => Some(self.engine.body.exprs[e].type_id),
            Operand::Value(v) => match self.engine.body.values.kind(v) {
                ValueKind::Int(_, ty) => Some(*ty),
                _ => self.engine.body.values.type_of(v),
            },
        }
    }

    fn atom(&self, l: u32) -> bool {
        self.engine.locals()[l as usize].type_id == TypeTable::I32
            && !self.address_taken.contains(&l)
    }

    /// `op` as a linear form, with the sums its arithmetic must keep in range.
    fn lin(&self, op: Operand, depth: u32) -> Option<(Lin, Vec<Lin>)> {
        if depth > LIN_DEPTH || self.ty(op) != Some(TypeTable::I32) {
            return None;
        }
        if let Some(l) = operand_local(self.engine.body, op) {
            return self.atom(l).then(|| (Lin::var(l), Vec::new()));
        }
        if let Some(c) = parse_const_i64(self.engine, self.binds, op) {
            return Some((Lin::konst(i128::from(c)), Vec::new()));
        }
        let (left, op, right) = binary_parts(self.engine.body, op)?;
        let (a, mut needs) = self.lin(left, depth + 1)?;
        let (b, b_needs) = self.lin(right, depth + 1)?;
        let sum = match op {
            NirBinaryOp::Add => a.plus(&b, 1),
            NirBinaryOp::Sub => a.plus(&b, -1),
            NirBinaryOp::Mul if a.terms.is_empty() && a.k.abs() <= COEFF_CAP => b.scaled(a.k),
            NirBinaryOp::Mul if b.terms.is_empty() && b.k.abs() <= COEFF_CAP => a.scaled(b.k),
            _ => return None,
        };
        if !sum.within_caps() {
            return None;
        }
        needs.extend(b_needs);
        needs.push(sum.clone());
        Some((sum, needs))
    }

    fn push(facts: &mut Facts, row: Lin, needs: Vec<Lin>) {
        if row.terms.is_empty() {
            return;
        }
        facts.push(Rc::new(Fact { row, needs }));
    }

    /// Add what `derive` tells of `source`, which has run. A fact tells of some
    /// point inside `source`, so it stands only where `source` writes none of
    /// what it names.
    fn after(&self, source: Operand, facts: &mut Facts, derive: impl FnOnce(&mut Facts)) {
        let mut derived = Facts::new();
        derive(&mut derived);
        if let Operand::Expr(e) = source {
            invalidate(&mut derived, &Writes::of(self.engine, NodeRef::Expr(e)));
        }
        facts.extend(derived);
    }

    /// Learn that `cond` evaluated to `polarity`.
    fn learn(&self, cond: Operand, polarity: bool, facts: &mut Facts) {
        let cond = resolve(self.engine, self.binds, cond);
        self.after(cond, facts, |facts| self.derive(cond, polarity, facts));
    }

    fn derive(&self, cond: Operand, polarity: bool, facts: &mut Facts) {
        if let Some(inner) = negated_operand(self.engine, self.binds, cond) {
            return self.learn(inner, !polarity, facts);
        }
        let Some((left, op, right)) = binary_parts(self.engine.body, cond) else {
            return;
        };
        let boolean = self.ty(left) == Some(TypeTable::BOOL);
        match op {
            NirBinaryOp::And if polarity => {
                self.learn(left, true, facts);
                self.learn(right, true, facts);
            }
            NirBinaryOp::BitAnd if polarity && boolean => {
                self.learn(left, true, facts);
                self.learn(right, true, facts);
            }
            NirBinaryOp::Or if !polarity => {
                self.learn(left, false, facts);
                self.learn(right, false, facts);
            }
            NirBinaryOp::BitOr if !polarity && boolean => {
                self.learn(left, false, facts);
                self.learn(right, false, facts);
            }
            NirBinaryOp::Lt
            | NirBinaryOp::LtEq
            | NirBinaryOp::Gt
            | NirBinaryOp::GtEq
            | NirBinaryOp::Eq
            | NirBinaryOp::NotEq => {
                let (Some((a, mut needs)), Some((b, b_needs))) =
                    (self.lin(left, 0), self.lin(right, 0))
                else {
                    return;
                };
                needs.extend(b_needs);
                let a_minus_b = a.plus(&b, -1);
                let b_minus_a = b.plus(&a, -1);
                let less = |d: &Lin| d.plus(&Lin::konst(-1), 1);
                let rows = match (op, polarity) {
                    (NirBinaryOp::Lt, true) | (NirBinaryOp::GtEq, false) => vec![less(&b_minus_a)],
                    (NirBinaryOp::LtEq, true) | (NirBinaryOp::Gt, false) => vec![b_minus_a],
                    (NirBinaryOp::Gt, true) | (NirBinaryOp::LtEq, false) => vec![less(&a_minus_b)],
                    (NirBinaryOp::GtEq, true) | (NirBinaryOp::Lt, false) => vec![a_minus_b],
                    (NirBinaryOp::Eq, true) | (NirBinaryOp::NotEq, false) => {
                        vec![a_minus_b, b_minus_a]
                    }
                    _ => Vec::new(),
                };
                for row in rows {
                    Self::push(facts, row, needs.clone());
                }
            }
            _ => {}
        }
    }

    /// The facts `x = value` gives, `x` freshly written.
    fn define(&self, x: u32, value: Operand, facts: &mut Facts) {
        invalidate_one(facts, x);
        if self.atom(x) {
            self.after(value, facts, |facts| self.derive_value(x, value, facts));
        }
    }

    fn derive_value(&self, x: u32, value: Operand, facts: &mut Facts) {
        if let Some((lin, needs)) = self.lin(value, 0) {
            if !lin.mentions(x) {
                let x_lin = Lin::var(x);
                Self::push(facts, x_lin.plus(&lin, -1), needs.clone());
                Self::push(facts, lin.plus(&x_lin, -1), needs);
            }
            return;
        }
        let Some((cond, then, else_)) = self.choice(value) else {
            return;
        };
        let (Some((p, mut needs)), Some((q, q_needs))) = (self.lin(then, 0), self.lin(else_, 0))
        else {
            return;
        };
        if p.mentions(x) || q.mentions(x) {
            return;
        }
        needs.extend(q_needs);
        let cond = resolve(self.engine, self.binds, cond);
        let Some((l, op, r)) = binary_parts(self.engine.body, cond) else {
            return;
        };
        let (Some((l, _)), Some((r, _))) = (self.lin(l, 0), self.lin(r, 0)) else {
            return;
        };
        // `select(p < q, p, q)` is the smaller, `select(p > q, p, q)` the
        // larger, and either turns round with its operands.
        let smaller = match op {
            NirBinaryOp::Lt | NirBinaryOp::LtEq => true,
            NirBinaryOp::Gt | NirBinaryOp::GtEq => false,
            _ => return,
        };
        let smaller = if l == p && r == q {
            smaller
        } else if l == q && r == p {
            !smaller
        } else {
            return;
        };
        let x_lin = Lin::var(x);
        for arm in [p, q] {
            let row = if smaller {
                arm.plus(&x_lin, -1)
            } else {
                x_lin.plus(&arm, -1)
            };
            Self::push(facts, row, needs.clone());
        }
    }

    /// `(cond, then, else)` of a `select` call or a two-armed choice.
    fn choice(&self, value: Operand) -> Option<(Operand, Operand, Operand)> {
        if let Some(e) = value.as_expr()
            && let ExprKind::Call { func_id, args, .. } = &self.engine.body.exprs[e].kind
            && callee_descriptor(self.descriptors, *func_id).is_builtin_named("select")
            && let [c, t, f] = &args[..]
        {
            return Some((c.expr, t.expr, f.expr));
        }
        choice_arms(self.engine, value)
    }

    fn block(&mut self, b: BlockId, facts: &mut Facts) {
        let engine = self.engine;
        for &s in &engine.body.blocks[b].stmts {
            self.stmt(b, s, facts);
        }
    }

    fn stmt(&mut self, parent: BlockId, s: StmtId, facts: &mut Facts) {
        let engine = self.engine;
        if let Some(cond) = panic_guard_check(engine, NodeRef::Stmt(s)) {
            self.check(NodeRef::Stmt(s), cond, facts);
        }
        match &engine.body.stmts[s].kind {
            StmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => {
                self.operand(*value, facts);
                self.define(*local_index, *value, facts);
            }
            StmtKind::Let { value: None, .. } | StmtKind::Continue => {}
            StmtKind::Expr(op) => self.operand(*op, facts),
            StmtKind::Return { value } | StmtKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.operand(*v, facts);
                }
            }
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branch(*condition, *then_block, *else_block, facts),
            StmtKind::Loop { body } => self.looped(parent, s, *body, facts),
            StmtKind::LabeledBlock { block, .. } => self.scoped(*block, facts),
            StmtKind::LetDestructure { value, .. } => {
                self.operand(*value, facts);
                facts.clear();
            }
        }
    }

    fn operand(&mut self, op: Operand, facts: &mut Facts) {
        if let Operand::Expr(e) = op {
            self.node(NodeRef::Expr(e), facts);
        }
    }

    fn node(&mut self, n: NodeRef, facts: &mut Facts) {
        let engine = self.engine;
        let e = match n {
            NodeRef::Expr(e) => e,
            NodeRef::Block(b) => return self.scoped(b, facts),
            // A pattern only reads, and only under a `Match`, which learns
            // nothing.
            NodeRef::Pat(_) => return,
            NodeRef::Stmt(_) => unreachable!("an expression's children hold no statement"),
        };
        if let Some(cond) = panic_guard_check(engine, n) {
            self.check(n, cond, facts);
        }
        match &engine.body.exprs[e].kind {
            ExprKind::Binary {
                left,
                op: op @ (NirBinaryOp::And | NirBinaryOp::Or),
                right,
            } => {
                self.operand(*left, facts);
                let mut inner = facts.clone();
                self.learn(*left, *op == NirBinaryOp::And, &mut inner);
                self.operand(*right, &mut inner);
                if let Operand::Expr(r) = right {
                    invalidate(facts, &Writes::of(engine, NodeRef::Expr(*r)));
                }
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branch(*condition, *then_branch, *else_branch, facts),
            ExprKind::LabeledBlock { block, .. } => self.scoped(*block, facts),
            ExprKind::Match { .. } => {
                let mut children = Vec::new();
                engine.body.for_each_child(n, |c| children.push(c));
                for c in children {
                    self.node(c, &mut Facts::new());
                }
                facts.clear();
            }
            ExprKind::Switch {
                scrutinee,
                arms,
                default,
                ..
            } => {
                self.operand(*scrutinee, facts);
                for &arm in arms.iter().chain([default]) {
                    self.block(arm, &mut facts.clone());
                }
                invalidate(facts, &Writes::of(engine, n));
            }
            ExprKind::Assign { target, value } => {
                self.node(NodeRef::Expr(*target), facts);
                self.operand(*value, facts);
                if let ExprKind::Local { index, .. } = engine.body.exprs[*target].kind {
                    self.raised(index, *value, facts);
                    self.define(index, *value, facts);
                    self.reraise(index, *value, facts);
                } else if let Some(l) = local_written_by(engine.body, n) {
                    invalidate_one(facts, l);
                }
            }
            _ => {
                let mut children = Vec::new();
                engine.body.for_each_child(n, |c| children.push(c));
                for c in children {
                    self.node(c, facts);
                }
                if let Some(l) = local_written_by(engine.body, n) {
                    invalidate_one(facts, l);
                }
            }
        }
    }

    /// The step `x + c` an induction takes, if `value` is one.
    fn raise_step(&self, x: u32, value: Operand) -> Option<i128> {
        let (lin, _) = self.lin(value, 0)?;
        (lin.terms == [(x, 1)] && lin.k >= 0).then_some(lin.k)
    }

    /// Before `x = value` overwrites an induction: record a raise that may
    /// carry `x` below zero.
    fn raised(&mut self, x: u32, value: Operand, facts: &Facts) {
        if !self.inductions.contains_key(&x) {
            return;
        }
        let keeps = self.raise_step(x, value).is_some_and(|c| {
            let mut proof = proof_of(facts, &[x]);
            proof.holds(&Lin::var(x)) && proof.holds(&Lin::konst(MAX - c).plus(&Lin::var(x), -1))
        });
        if !keeps {
            self.inductions.insert(x, true);
        }
    }

    /// After a raise [`Self::raised`] kept in range, `x >= 0` again.
    fn reraise(&self, x: u32, value: Operand, facts: &mut Facts) {
        if self.inductions.get(&x) == Some(&false) && self.raise_step(x, value).is_some() {
            Self::push(facts, Lin::var(x), Vec::new());
        }
    }

    fn branch(
        &mut self,
        cond: Operand,
        then_block: BlockId,
        else_block: Option<BlockId>,
        facts: &mut Facts,
    ) {
        let engine = self.engine;
        self.operand(cond, facts);
        let mut taken = facts.clone();
        self.learn(cond, true, &mut taken);
        self.block(then_block, &mut taken);
        let mut skipped = facts.clone();
        self.learn(cond, false, &mut skipped);
        if let Some(e) = else_block {
            self.block(e, &mut skipped);
        }
        let then_falls = engine.body.falls_through(then_block);
        let else_falls = else_block.is_none_or(|e| engine.body.falls_through(e));
        match (then_falls, else_falls) {
            (true, false) => *facts = taken,
            (false, true) => *facts = skipped,
            (true, true) | (false, false) => {
                invalidate(facts, &Writes::of(engine, NodeRef::Block(then_block)));
                if let Some(e) = else_block {
                    invalidate(facts, &Writes::of(engine, NodeRef::Block(e)));
                }
            }
        }
    }

    fn scoped(&mut self, block: BlockId, facts: &mut Facts) {
        self.block(block, &mut facts.clone());
        invalidate(facts, &Writes::of(self.engine, NodeRef::Block(block)));
    }

    fn looped(&mut self, parent: BlockId, s: StmtId, body: BlockId, facts: &mut Facts) {
        let writes = Writes::of(self.engine, NodeRef::Block(body));
        let mut entry = facts.clone();
        invalidate(&mut entry, &writes);
        if let Some(rows) = self.assumed.get(&body) {
            for row in rows {
                Self::push(&mut entry, row.clone(), Vec::new());
            }
        }
        let mut candidates = self.induction_candidates(body, facts);
        loop {
            let mark = self.found.len();
            let saved = self.inductions.clone();
            let mut inner = entry.clone();
            for &x in &candidates {
                self.inductions.insert(x, false);
                Self::push(&mut inner, Lin::var(x), Vec::new());
            }
            self.loops.push(LoopCtx {
                stmt: s,
                parent,
                writes: writes.clone(),
            });
            self.block(body, &mut inner);
            self.loops.pop();
            let wrapped: Vec<u32> = std::mem::replace(&mut self.inductions, saved)
                .into_iter()
                .filter_map(|(x, wraps)| wraps.then_some(x))
                .collect();
            let failed: Vec<u32> = candidates
                .iter()
                .copied()
                .filter(|x| wrapped.contains(x))
                .collect();
            // An enclosing loop's induction keeps what a raise in this body
            // found.
            for x in wrapped {
                if let Some(wraps) = self.inductions.get_mut(&x) {
                    *wraps = true;
                }
            }
            if failed.is_empty() {
                break;
            }
            self.found.truncate(mark);
            candidates.retain(|x| !failed.contains(x));
        }
        invalidate(facts, &writes);
    }

    /// The locals `body` writes only by `x = x + c`, `c >= 0`, that are `>= 0`
    /// on entry.
    fn induction_candidates(&self, body: BlockId, facts: &Facts) -> Vec<u32> {
        let engine = self.engine;
        let mut raised: IndexSet<u32> = IndexSet::default();
        let mut other: IndexSet<u32> = IndexSet::default();
        let all = engine
            .body
            .find_in_nodes_under(NodeRef::Block(body), |n| {
                match n {
                    NodeRef::Stmt(s) => match &engine.body.stmts[s].kind {
                        StmtKind::Let {
                            local_index,
                            value: Some(_),
                            ..
                        } => {
                            other.insert(*local_index);
                        }
                        StmtKind::LetDestructure { .. } => return Some(()),
                        _ => {}
                    },
                    NodeRef::Expr(e) => match &engine.body.exprs[e].kind {
                        ExprKind::Match { .. } => return Some(()),
                        ExprKind::Assign { target, value } => {
                            if let ExprKind::Local { index, .. } = engine.body.exprs[*target].kind
                                && self.raise_step(index, *value).is_some()
                            {
                                raised.insert(index);
                            } else if let Some(l) = local_written_by(engine.body, n) {
                                other.insert(l);
                            }
                        }
                        _ => {
                            if let Some(l) = local_written_by(engine.body, n) {
                                other.insert(l);
                            }
                        }
                    },
                    NodeRef::Block(_) | NodeRef::Pat(_) => {}
                }
                None
            })
            .is_some();
        if all {
            return Vec::new();
        }
        raised
            .into_iter()
            .filter(|x| !other.contains(x) && self.atom(*x))
            .filter(|&x| proof_of(facts, &[x]).holds(&Lin::var(x)))
            .collect()
    }

    fn check(&mut self, holder: NodeRef, cond: Operand, facts: &Facts) {
        if facts.is_empty() || !is_pure_operand(self.engine.body, cond) {
            return;
        }
        let Some(goals) = self.goals(cond) else {
            return;
        };
        let vars: Vec<u32> = goals
            .iter()
            .flat_map(|g| {
                g.row
                    .terms
                    .iter()
                    .chain(g.needs.iter().flat_map(|n| &n.terms))
            })
            .map(|&(v, _)| v)
            .collect();
        let facts = relevant(facts, &vars);
        if facts.is_empty() {
            return;
        }
        if prove(&facts, &goals, Allow::Nothing).is_some() {
            self.found.push(Found {
                holder,
                cond,
                under: None,
            });
            return;
        }
        if !self.versioning {
            return;
        }
        for lp in &self.loops {
            if matches!(lp.writes, Writes::All) {
                continue;
            }
            if let Some(residual) = prove(&facts, &goals, Allow::Invariant(&lp.writes)) {
                self.found.push(Found {
                    holder,
                    cond,
                    under: Some((lp.stmt, lp.parent, residual)),
                });
                return;
            }
        }
    }

    /// The conjuncts of the predicate the check refutes, as goals.
    fn goals(&self, cond: Operand) -> Option<Vec<Goal>> {
        check_conjuncts_with_le(self.engine, self.binds, cond)?
            .into_iter()
            .map(|part| {
                let (left, right, strict) = match part {
                    LeConjunct::Part(Conjunct::AtLeast(var, off, floor)) => {
                        if !self.atom(var) {
                            return None;
                        }
                        let sum = Lin::var(var).plus(&Lin::konst(i128::from(off)), 1);
                        let needs = if off == 0 {
                            Vec::new()
                        } else {
                            vec![sum.clone()]
                        };
                        return Some(Goal {
                            row: sum.plus(&Lin::konst(i128::from(floor)), -1),
                            needs,
                        });
                    }
                    LeConjunct::Part(Conjunct::Lt(left, right)) => (left, right, true),
                    LeConjunct::Le(left, right) => (left, right, false),
                };
                let (l, mut needs) = self.lin(left, 0)?;
                let (r, r_needs) = self.lin(right, 0)?;
                needs.extend(r_needs);
                let mut row = r.plus(&l, -1);
                if strict {
                    row.k -= 1;
                }
                Some(Goal { row, needs })
            })
            .collect()
    }
}

/// The facts that share a local with `vars`, or with a fact that does, in the
/// order they were learned, the latest [`FACT_CAP`] of them.
fn relevant(facts: &Facts, vars: &[u32]) -> Vec<Rc<Fact>> {
    let mut reach: IndexSet<u32> = vars.iter().copied().collect();
    let mut taken = vec![false; facts.len()];
    loop {
        let mut grew = false;
        for (i, f) in facts.iter().enumerate() {
            if !taken[i] && f.vars().any(|v| reach.contains(&v)) {
                taken[i] = true;
                grew = true;
                reach.extend(f.vars());
            }
        }
        if !grew {
            break;
        }
    }
    let mut out: Vec<Rc<Fact>> = facts
        .iter()
        .zip(&taken)
        .filter(|(_, t)| **t)
        .map(|(f, _)| Rc::clone(f))
        .collect();
    if out.len() > FACT_CAP {
        out.drain(..out.len() - FACT_CAP);
    }
    out
}

/// A proof that assumes nothing, over the facts about `vars`.
fn proof_of(facts: &Facts, vars: &[u32]) -> Proof<'static> {
    let mut proof = Proof::new(Allow::Nothing);
    admit(&mut proof, &relevant(facts, vars));
    proof
}

/// Take every fact that needs nothing, then each other one whose sums the facts
/// taken before it keep in range: a fact that needs nothing holds outright, so
/// one learned later proves an earlier sum as well as one learned before.
fn admit(proof: &mut Proof, facts: &[Rc<Fact>]) {
    let (outright, conditional): (Vec<&Rc<Fact>>, Vec<&Rc<Fact>>) =
        facts.iter().partition(|f| f.needs.is_empty());
    for f in outright.into_iter().chain(conditional) {
        if f.needs.iter().all(|n| proof.in_range(n)) {
            proof.base.push(Row::fact(f.row.clone()));
        }
    }
}

/// The relations under which every goal holds, empty where none is needed.
fn prove(facts: &[Rc<Fact>], goals: &[Goal], allow: Allow) -> Option<Vec<Lin>> {
    let mut proof = Proof::new(allow);
    admit(&mut proof, facts);
    for g in goals {
        if !g.needs.iter().all(|n| proof.in_range(n)) || !proof.holds(&g.row) {
            return None;
        }
    }
    minimize(&mut proof.residual);
    Some(proof.residual)
}

/// Delete the checks the facts prove, versioning a loop where they prove them
/// under a relation it can test at entry. Returns whether anything changed.
///
/// Both walks read the binds taken before any version: a clone binds each of
/// its loop's locals a second time, which [`build_copy_bindings`] takes for a
/// rebinding and drops, while each `let` in the clone binds what its original
/// does over the same writes.
pub(super) fn eliminate(engine: &mut Engine, descriptors: &[FunctionRef]) -> bool {
    let address_taken = engine.body_address_taken().clone();
    let binds = build_copy_bindings(engine);
    let none = IndexMap::default();
    let mut changed = false;
    let mut versions: IndexMap<StmtId, (BlockId, Vec<Lin>)> = IndexMap::default();
    for f in walk(engine, &binds, descriptors, &address_taken, &none, true) {
        match f.under {
            None => {
                eliminate_condition(engine, f.holder, f.cond);
                changed = true;
            }
            Some((stmt, parent, rows)) => {
                let entry = versions.entry(stmt).or_insert_with(|| (parent, Vec::new()));
                for row in rows {
                    if !entry.1.contains(&row) {
                        entry.1.push(row);
                    }
                }
            }
        }
    }
    let nested: Vec<StmtId> = versions
        .keys()
        .copied()
        .filter(|&s| {
            versions.keys().any(|&o| {
                o != s && {
                    let StmtKind::Loop { body } = engine.body.stmts[o].kind else {
                        unreachable!("a version point is a loop")
                    };
                    engine
                        .body
                        .find_in_nodes_under(NodeRef::Block(body), |n| {
                            (n == NodeRef::Stmt(s)).then_some(())
                        })
                        .is_some()
                }
            })
        })
        .collect();
    let mut assumed: IndexMap<BlockId, Vec<Lin>> = IndexMap::default();
    for (stmt, (parent, mut rows)) in versions {
        minimize(&mut rows);
        if nested.contains(&stmt) || rows.len() > RESIDUAL_ROWS || engine.body.loops_forever(stmt) {
            continue;
        }
        let fast = version(engine, stmt, parent, &rows);
        assumed.insert(fast, rows);
    }
    if assumed.is_empty() {
        return changed;
    }
    for f in walk(engine, &binds, descriptors, &address_taken, &assumed, false) {
        eliminate_condition(engine, f.holder, f.cond);
    }
    true
}

fn walk(
    engine: &Engine,
    binds: &Binds,
    descriptors: &[FunctionRef],
    address_taken: &IndexSet<u32>,
    assumed: &IndexMap<BlockId, Vec<Lin>>,
    versioning: bool,
) -> Vec<Found> {
    let mut walk = Walk {
        engine,
        binds,
        descriptors,
        address_taken,
        assumed,
        versioning,
        loops: Vec::new(),
        inductions: IndexMap::default(),
        found: Vec::new(),
    };
    walk.block(engine.body.root(), &mut Facts::new());
    walk.found
}

/// Replace the loop `stmt` in `parent` with `if <rows> { <clone> } else {
/// <loop> }`, returning the clone's body.
fn version(engine: &mut Engine, stmt: StmtId, parent: BlockId, rows: &[Lin]) -> BlockId {
    let StmtKind::Loop { body } = engine.body.stmts[stmt].kind else {
        unreachable!("a version point is a loop")
    };
    let span = engine.body.stmts[stmt].span;
    let fast_body = engine.clone_block(body);
    let fast = engine.alloc_stmt(StmtKind::Loop { body: fast_body }, span);
    let slow = engine.alloc_stmt(StmtKind::Loop { body }, span);
    let mut cond: Option<Operand> = None;
    for row in rows {
        let term = row_holds(engine, row, span);
        cond = Some(match cond {
            Some(rest) => alloc_pred(engine, rest, NirBinaryOp::And, term, span),
            None => term,
        });
    }
    let then_block = engine.alloc_block(vec![fast], span);
    let else_block = engine.alloc_block(vec![slow], span);
    let if_stmt = engine.alloc_stmt(
        StmtKind::If {
            condition: cond.expect("a versioned loop tests a relation"),
            then_block,
            else_block: Some(else_block),
        },
        span,
    );
    let mut stmts = engine.body.blocks[parent].stmts.clone();
    let at = stmts
        .iter()
        .position(|&s| s == stmt)
        .expect("a loop is a statement of its parent");
    stmts[at] = if_stmt;
    engine.set_block_stmts(parent, stmts);
    fast_body
}

/// `row >= 0` as a condition: in `i32` for `±x + k`, else in `i64`, where
/// [`fits_residual`] keeps the sums from wrapping.
fn row_holds(engine: &mut Engine, row: &Lin, span: Span) -> Operand {
    let int = |e: &mut Engine, c: i128, ty: TypeId| {
        e.const_operand(
            ValueKind::Int(i64::try_from(c).expect("in range") as u64, ty),
            ty,
        )
    };
    // `x >= -k` or `x <= k`, the bound in `i32` too.
    if let [(x, c @ (1 | -1))] = row.terms[..]
        && (MIN..=MAX).contains(&(-row.k * c))
    {
        let read = local_read(engine, x, span);
        let k = int(engine, -row.k * c, TypeTable::I32);
        let op = if c == 1 {
            NirBinaryOp::GtEq
        } else {
            NirBinaryOp::LtEq
        };
        return alloc_pred(engine, read, op, k, span);
    }
    // `x >= y`, which `i32` compares as it is.
    if let [(a, ca), (b, cb)] = row.terms[..]
        && row.k == 0
        && ca == -cb
        && ca.abs() == 1
    {
        let (x, y) = if ca == 1 { (a, b) } else { (b, a) };
        let x = local_read(engine, x, span);
        let y = local_read(engine, y, span);
        return alloc_pred(engine, x, NirBinaryOp::GtEq, y, span);
    }
    let mut sides: [Option<Operand>; 2] = [None, None];
    for &(x, c) in &row.terms {
        let read = local_read(engine, x, span);
        let wide = Operand::Expr(engine.alloc_expr(
            ExprKind::Cast {
                expr: read,
                target_type: TypeTable::I64,
            },
            TypeTable::I64,
            span,
        ));
        let term = if c.abs() == 1 {
            wide
        } else {
            let scale = int(engine, c.abs(), TypeTable::I64);
            alloc_binary(engine, wide, NirBinaryOp::Mul, scale, TypeTable::I64, span)
        };
        let side = &mut sides[usize::from(c < 0)];
        *side = Some(match side.take() {
            Some(rest) => alloc_binary(engine, rest, NirBinaryOp::Add, term, TypeTable::I64, span),
            None => term,
        });
    }
    let [plus, minus] = sides;
    let left = plus.unwrap_or_else(|| int(engine, 0, TypeTable::I64));
    let k = int(engine, -row.k, TypeTable::I64);
    let right = match minus {
        Some(m) => alloc_binary(engine, m, NirBinaryOp::Add, k, TypeTable::I64, span),
        None => k,
    };
    alloc_pred(engine, left, NirBinaryOp::GtEq, right, span)
}
