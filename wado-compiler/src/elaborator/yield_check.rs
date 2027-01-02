//! Each path through a projection yields once, or diverges. A `yield` stands
//! only where control flows from statement to statement, never inside an
//! expression, whose operands already evaluated would have to outlive it.

use super::flow::{Body, Check, ExprFacts, Fact, past};
use crate::ast::{self, AstVisitor, Block, Expr, ReturnKeyword, Stmt};
use crate::token::Span;

/// Which paths reach a point.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Reached {
    /// One that has yet to `yield`.
    before: bool,
    /// One that has yielded.
    after: bool,
}

impl Fact for Reached {
    fn join(self, other: Self) -> Self {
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
pub(super) fn faults(types: &impl ExprFacts, body: &Block) -> Vec<YieldFault> {
    let mut found = walk_faults(body);
    let mut once = Once { faults: Vec::new() };
    let start = Reached {
        before: true,
        after: false,
    };
    let end = past(types, &mut once, start, Body::Block(body));
    found.append(&mut once.faults);
    if end.is_some_and(|reached| reached.before) {
        found.push(YieldFault::Missing);
    }
    found
}

/// What breaks the rule in `body`, a walk's, which yields any number of times.
pub(super) fn walk_faults(body: &Block) -> Vec<YieldFault> {
    let mut placed = Placed {
        inside: false,
        faults: Vec::new(),
    };
    placed.visit_block(body);
    placed.faults
}

struct Once {
    faults: Vec<YieldFault>,
}

impl Check<'_> for Once {
    type Fact = Reached;

    fn yields(&mut self, span: Span, at: &mut Reached) {
        let fault = YieldFault::Twice(span);
        // A loop's body is walked more than once, and each fault counts once.
        if at.after && !self.faults.contains(&fault) {
            self.faults.push(fault);
        }
        *at = Reached {
            before: false,
            after: true,
        };
    }
}

/// Finds each `yield` inside an expression. A closure's body and a local item
/// are other bodies.
struct Placed {
    /// Whether the walk is inside an expression whose value is read.
    inside: bool,
    faults: Vec<YieldFault>,
}

impl Placed {
    /// An expression whose value nothing reads, so its branches are statements.
    fn statement_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Match(m) => self.visit_match_expr(m),
            Expr::Block(_) | Expr::LabeledBlock(_) | Expr::If(_) => ast::walk_expr(self, expr),
            _ => self.visit_expr(expr),
        }
    }
}

impl<'a> AstVisitor<'a> for Placed {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Expr(e) if !self.inside => return self.statement_expr(&e.expr),
            Stmt::Return(ret) if self.inside && ret.keyword == ReturnKeyword::Yield => {
                self.faults.push(YieldFault::InExpression(ret.span));
            }
            _ => {}
        }
        ast::walk_stmt(self, stmt);
    }

    fn visit_match_expr(&mut self, m: &'a ast::MatchExpr) {
        if self.inside {
            return ast::walk_match_expr(self, m);
        }
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            if let Some(guard) = &arm.guard {
                self.visit_expr(guard);
            }
            self.statement_expr(&arm.body);
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if matches!(expr, Expr::Closure(_)) {
            return;
        }
        let outer = std::mem::replace(&mut self.inside, true);
        ast::walk_expr(self, expr);
        self.inside = outer;
    }

    fn visit_item(&mut self, _item: &'a ast::Item) {}
}
