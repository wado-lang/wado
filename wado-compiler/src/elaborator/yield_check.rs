//! Each path through a projection yields once, or diverges.
//!
//! The walk carries the set of states a point can be reached in, before the
//! `yield` or after it, over the statements control flows through. A `yield`
//! stands only in one of those, never inside an expression, whose operands
//! already evaluated would have to outlive it.

use crate::ast::{self, AstVisitor, Block, Expr, ReturnKeyword, Stmt};
use crate::divergence::{ExprTypes, expr_always_exits, stmt_head_always_exits};
use crate::token::Span;

/// The states a point can be reached in; none, where nothing reaches it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Reached {
    before: bool,
    after: bool,
}

impl Reached {
    const NEVER: Self = Self {
        before: false,
        after: false,
    };
    const START: Self = Self {
        before: true,
        after: false,
    };

    /// The states past a `yield` reached in these.
    fn yielded(self) -> Self {
        Self {
            before: false,
            after: self != Self::NEVER,
        }
    }

    fn or(self, other: Self) -> Self {
        Self {
            before: self.before || other.before,
            after: self.after || other.after,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YieldFault {
    /// A path that has yielded reaches this `yield`.
    Twice(Span),
    /// This `yield` stands inside an expression.
    InExpression(Span),
    /// A path reaches the end of the body without a `yield`.
    Missing,
}

/// What breaks the rule in `body`, a projection's.
pub(super) fn faults(types: &impl ExprTypes, body: &Block) -> Vec<YieldFault> {
    let mut walk = Walk {
        types,
        targets: Vec::new(),
        faults: Vec::new(),
    };
    if walk.block(body, Reached::START).before {
        walk.faults.push(YieldFault::Missing);
    }
    walk.faults
}

/// What breaks the rule in `body`, a walk's, which yields any number of times.
pub(super) fn walk_faults(types: &impl ExprTypes, body: &Block) -> Vec<YieldFault> {
    let mut found = faults(types, body);
    found.retain(|fault| match fault {
        YieldFault::InExpression(_) => true,
        YieldFault::Twice(_) | YieldFault::Missing => false,
    });
    found
}

/// A construct a `break` or `continue` lands at.
struct Target<'a> {
    /// `None` for a loop.
    label: Option<&'a str>,
    broken: Reached,
    continued: Reached,
}

struct Walk<'a, T> {
    types: &'a T,
    targets: Vec<Target<'a>>,
    faults: Vec<YieldFault>,
}

impl<'a, T: ExprTypes> Walk<'a, T> {
    fn block(&mut self, block: &'a Block, at: Reached) -> Reached {
        block.stmts.iter().fold(at, |at, stmt| self.stmt(stmt, at))
    }

    /// The states past `stmt`, entered at `at`. A statement nothing reaches is
    /// walked too: a `yield` inside an expression is a fault wherever it is.
    fn stmt(&mut self, stmt: &'a Stmt, at: Reached) -> Reached {
        let past = match stmt {
            Stmt::Return(ret) => {
                self.values(ret.value.iter(), at);
                match ret.keyword {
                    ReturnKeyword::Yield => {
                        if at.after {
                            self.report(YieldFault::Twice(ret.span));
                        }
                        at.yielded()
                    }
                    ReturnKeyword::Return | ReturnKeyword::Resume => Reached::NEVER,
                }
            }
            Stmt::Break(brk) => {
                self.values(brk.value.as_deref(), at);
                self.jump(brk.label_name(), at, Jump::Break);
                Reached::NEVER
            }
            Stmt::Continue(_) => {
                self.jump(None, at, Jump::Continue);
                Reached::NEVER
            }
            Stmt::Expr(e) => self.statement_expr(&e.expr, at),
            Stmt::If(branch) => self.branches(branch, at),
            Stmt::Match(m) => self.arms(m, at),
            Stmt::LabeledBlock(lb) => self.labeled(&lb.label.name, &lb.block, at),
            Stmt::Let(l) => {
                self.values(l.value.iter(), at);
                if let Some(else_block) = &l.else_block {
                    self.block(else_block, at);
                }
                at
            }
            Stmt::Loop(l) => self.repeat(None, &l.body, None, Leaves::ByBreak, at),
            Stmt::While(w) => {
                let leaves = Leaves::of(w.condition.is_always_true());
                self.repeat(Some(&w.condition), &w.body, None, leaves, at)
            }
            Stmt::For(f) => {
                let at = match &f.init {
                    Some(init) => self.stmt(init, at),
                    None => at,
                };
                let condition = f.condition.as_ref();
                let leaves = Leaves::of(condition.is_none_or(ast::Condition::is_always_true));
                self.repeat(condition, &f.body, f.update.as_ref(), leaves, at)
            }
            Stmt::ForOf(f) => {
                self.values([&f.iterable], at);
                self.repeat(None, &f.body, None, Leaves::AtHead, at)
            }
            Stmt::Assert(a) => {
                self.values([&a.condition].into_iter().chain(&a.message), at);
                at
            }
            Stmt::TaskReturn(t) => {
                self.values([&t.value], at);
                at
            }
            Stmt::Item(_) | Stmt::Error(_) => at,
        };
        if stmt_head_always_exits(self.types, stmt) {
            return Reached::NEVER;
        }
        past
    }

    /// An expression whose value nothing reads, so its branches are statements.
    fn statement_expr(&mut self, expr: &'a Expr, at: Reached) -> Reached {
        match expr {
            Expr::Block(block) => self.block(block, at),
            Expr::LabeledBlock(lb) => self.labeled(&lb.label.name, &lb.block, at),
            Expr::If(branch) => self.branches(branch, at),
            Expr::Match(m) => self.arms(m, at),
            _ => {
                self.values([expr], at);
                if expr_always_exits(self.types, expr) {
                    Reached::NEVER
                } else {
                    at
                }
            }
        }
    }

    fn branches(&mut self, branch: &'a ast::IfExpr, at: Reached) -> Reached {
        self.condition(&branch.condition, at);
        let then = self.block(&branch.then_block, at);
        let otherwise = match &branch.else_block {
            Some(block) => self.block(block, at),
            None => at,
        };
        then.or(otherwise)
    }

    fn arms(&mut self, m: &'a ast::MatchExpr, at: Reached) -> Reached {
        self.values([&m.expr], at);
        m.arms.iter().fold(Reached::NEVER, |past, arm| {
            self.values(&arm.guard, at);
            past.or(self.statement_expr(&arm.body, at))
        })
    }

    fn labeled(&mut self, label: &'a str, block: &'a Block, at: Reached) -> Reached {
        self.targets.push(Target {
            label: Some(label),
            broken: Reached::NEVER,
            continued: Reached::NEVER,
        });
        let past = self.block(block, at);
        past.or(self.pop().broken)
    }

    /// A loop of `body` entered at `at`. A turn starts where the loop is
    /// entered or where an earlier turn ends, so a turn that yields and goes
    /// round is walked again from there. A jump in `condition` or `update` is the
    /// loop's, as one in `body` is.
    fn repeat(
        &mut self,
        condition: Option<&'a ast::Condition>,
        body: &'a Block,
        update: Option<&'a Expr>,
        leaves: Leaves,
        at: Reached,
    ) -> Reached {
        let mut head = at;
        loop {
            self.targets.push(Target {
                label: None,
                broken: Reached::NEVER,
                continued: Reached::NEVER,
            });
            if let Some(condition) = condition {
                self.condition(condition, head);
            }
            let end = self.block(body, head);
            let continued = self.targets.last().expect("the loop's own").continued;
            let end = end.or(continued);
            self.values(update, end);
            let target = self.pop();
            let next = head.or(end);
            if next == head {
                return match leaves {
                    Leaves::AtHead => target.broken.or(head),
                    Leaves::ByBreak => target.broken,
                };
            }
            head = next;
        }
    }

    fn pop(&mut self) -> Target<'a> {
        self.targets.pop().expect("each construct pops its own")
    }

    fn jump(&mut self, label: Option<&str>, at: Reached, jump: Jump) {
        // A `break` naming no target is reported where it is resolved.
        if let Some(target) = self.targets.iter_mut().rev().find(|t| t.label == label) {
            let reached = match jump {
                Jump::Break => &mut target.broken,
                Jump::Continue => &mut target.continued,
            };
            *reached = reached.or(at);
        }
    }

    fn condition(&mut self, condition: &'a ast::Condition, at: Reached) {
        match condition {
            ast::Condition::Expr(e) => self.values([e], at),
            ast::Condition::LetChain { elements, .. } => {
                self.values(elements.iter().map(ast::ConditionElement::expr), at);
            }
        }
    }

    /// Expressions evaluated at `at`: a `yield` in one is a fault, and a jump
    /// in one lands at its target.
    fn values(&mut self, exprs: impl IntoIterator<Item = &'a Expr>, at: Reached) {
        let mut found = Inside {
            loops: 0,
            yields: Vec::new(),
            jumps: Vec::new(),
        };
        for expr in exprs {
            found.visit_expr(expr);
        }
        for span in found.yields {
            self.report(YieldFault::InExpression(span));
        }
        for (label, jump) in found.jumps {
            self.jump(label, at, jump);
        }
    }

    /// A loop's body is walked more than once, and each fault counts once.
    fn report(&mut self, fault: YieldFault) {
        if !self.faults.contains(&fault) {
            self.faults.push(fault);
        }
    }
}

/// How control gets past a loop.
#[derive(Clone, Copy)]
enum Leaves {
    /// Where a turn would start, as well as by a `break`.
    AtHead,
    ByBreak,
}

impl Leaves {
    fn of(endless: bool) -> Self {
        if endless { Self::ByBreak } else { Self::AtHead }
    }
}

#[derive(Clone, Copy)]
enum Jump {
    Break,
    Continue,
}

/// The `yield`s an expression holds, and the jumps out of it. A closure's body
/// and a local item are other bodies.
struct Inside<'a> {
    loops: usize,
    yields: Vec<Span>,
    jumps: Vec<(Option<&'a str>, Jump)>,
}

impl<'a> AstVisitor<'a> for Inside<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Return(ret) if ret.keyword == ReturnKeyword::Yield => self.yields.push(ret.span),
            Stmt::Break(brk) if brk.label.is_some() || self.loops == 0 => {
                self.jumps.push((brk.label_name(), Jump::Break));
            }
            Stmt::Continue(_) if self.loops == 0 => self.jumps.push((None, Jump::Continue)),
            Stmt::Loop(_) | Stmt::While(_) | Stmt::For(_) | Stmt::ForOf(_) => {
                ast::walk_loop_entry(self, stmt);
                self.loops += 1;
                ast::walk_loop_turns(self, stmt);
                self.loops -= 1;
                return;
            }
            _ => {}
        }
        ast::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if !matches!(expr, Expr::Closure(_)) {
            ast::walk_expr(self, expr);
        }
    }

    fn visit_item(&mut self, _item: &'a ast::Item) {}
}
