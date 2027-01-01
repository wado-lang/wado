//! Whether an expression mentions a name, as the variable outside it means it.
//! It decides whether `let x = <expr>` derives from the `x` it shadows.

use crate::ast::{
    Block, Condition, ConditionElement, Expr, ForStmt, MatchArm, Pattern, Stmt,
    for_each_pattern_name,
};

/// Check whether an expression contains a variable reference to `name`.
///
/// This is used to decide whether `let x = <expr>` is a self-referential
/// shadowing (e.g., `let x = x + 1`). The walk skips closure bodies when
/// a parameter shadows `name`, since that `name` refers to the parameter
/// rather than the outer variable.
pub(crate) fn expr_references_var(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Ident(ident) => ident.name == name,

        // Closure: skip body if a parameter shadows the name
        Expr::Closure(closure) => {
            let param_shadows = closure.params.iter().any(|p| p.name == name);
            if param_shadows {
                false
            } else {
                expr_references_var(&closure.body, name)
            }
        }

        // Field access / method call: the *receiver* can reference `name`,
        // but the field/method name itself is not a variable reference.
        Expr::FieldAccess(fa) => expr_references_var(&fa.expr, name),
        Expr::MethodCall(mc) => {
            expr_references_var(&mc.receiver, name)
                || mc.args.iter().any(|a| expr_references_var(a, name))
        }

        // Recurse into sub-expressions
        Expr::Binary(b) => {
            expr_references_var(&b.left, name) || expr_references_var(&b.right, name)
        }
        Expr::Unary(u) => expr_references_var(&u.expr, name),
        Expr::Call(c) => {
            expr_references_var(&c.callee, name)
                || c.args.iter().any(|a| expr_references_var(a, name))
        }
        Expr::StaticMethodCall(sc) => sc.args.iter().any(|a| expr_references_var(a, name)),
        Expr::Index(idx) => {
            expr_references_var(&idx.expr, name) || expr_references_var(&idx.index, name)
        }
        Expr::Cast(c) => expr_references_var(&c.expr, name),
        Expr::TryOp(t) => expr_references_var(&t.expr, name),
        Expr::Spread(inner, _) => expr_references_var(inner, name),
        Expr::Range(range) => {
            expr_references_var(&range.start, name) || expr_references_var(&range.end, name)
        }

        Expr::If(if_expr) => if_references_var(
            &if_expr.condition,
            &if_expr.then_block,
            if_expr.else_block.as_ref(),
            name,
        ),
        Expr::Match(m) => {
            expr_references_var(&m.expr, name) || match_arms_reference_var(&m.arms, name)
        }
        Expr::Matches(m) => {
            expr_references_var(&m.expr, name)
                || (!pattern_binds_name(&m.pattern, name)
                    && m.guard
                        .as_ref()
                        .is_some_and(|g| expr_references_var(g, name)))
        }

        Expr::Block(block) => block_references_var(block, name),
        Expr::LabeledBlock(lb) => block_references_var(&lb.block, name),

        Expr::TemplateString(ts) => ts
            .interpolations()
            .any(|expr| expr_references_var(expr, name)),
        Expr::TaggedTemplate(t) => {
            expr_references_var(&t.tag, name)
                || t.template
                    .interpolations()
                    .any(|expr| expr_references_var(expr, name))
        }
        Expr::TupleLiteral(t) => t.elements.iter().any(|e| expr_references_var(e, name)),
        Expr::TupleComprehension(c) => {
            expr_references_var(&c.iterable, name)
                || (!pattern_binds_name(&c.binding, name) && expr_references_var(&c.body, name))
        }
        Expr::StructLiteral(s) => {
            s.fields.iter().any(|f| expr_references_var(&f.value, name))
                || s.spreads
                    .iter()
                    .any(|sp| expr_references_var(&sp.expr, name))
        }
        Expr::ComparisonChain(cc) => {
            expr_references_var(&cc.first, name)
                || cc
                    .comparisons
                    .iter()
                    .any(|c| expr_references_var(&c.right, name))
        }
        Expr::Assign(a) => {
            a.places()
                .iter()
                .any(|place| expr_references_var(place, name))
                || expr_references_var(&a.value, name)
        }
        Expr::CompoundAssign(ca) => {
            expr_references_var(&ca.target, name) || expr_references_var(&ca.value, name)
        }
        Expr::WithHandler(w) => {
            w.handlers
                .iter()
                .any(|b| expr_references_var(&b.handler, name))
                || block_references_var(&w.body, name)
        }

        Expr::Literal(_) | Expr::Error(_) => false,
    }
}

fn stmt_references_var(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Let(let_stmt) => let_stmt
            .value
            .as_ref()
            .is_some_and(|v| expr_references_var(v, name)),
        Stmt::Expr(expr_stmt) => expr_references_var(&expr_stmt.expr, name),
        Stmt::Return(ret) => ret
            .value
            .as_ref()
            .is_some_and(|v| expr_references_var(v, name)),
        Stmt::TaskReturn(tr) => expr_references_var(&tr.value, name),
        Stmt::Assert(a) => {
            expr_references_var(&a.condition, name)
                || a.message
                    .as_ref()
                    .is_some_and(|m| expr_references_var(m, name))
        }
        Stmt::If(if_stmt) => if_references_var(
            &if_stmt.condition,
            &if_stmt.then_block,
            if_stmt.else_block.as_ref(),
            name,
        ),
        Stmt::While(w) => {
            condition_references_var(&w.condition, name)
                || (!condition_binds_name(&w.condition, name)
                    && block_references_var(&w.body, name))
        }
        Stmt::For(f) => for_references_var(f, name),
        Stmt::ForOf(fo) => {
            expr_references_var(&fo.iterable, name)
                || (!pattern_binds_name(&fo.binding, name) && block_references_var(&fo.body, name))
        }
        Stmt::Loop(l) => block_references_var(&l.body, name),
        Stmt::Match(m) => {
            expr_references_var(&m.expr, name) || match_arms_reference_var(&m.arms, name)
        }
        Stmt::LabeledBlock(lb) => block_references_var(&lb.block, name),
        // A local type/impl declaration's methods aren't closures — they
        // can't capture `name` from the enclosing function — so it never
        // references an outer variable.
        Stmt::Item(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Error(_) => false,
    }
}

fn block_references_var(block: &Block, name: &str) -> bool {
    block.stmts.iter().any(|s| stmt_references_var(s, name))
}

/// A condition's bindings reach the `then` block and stop there, so the `else`
/// is read outside them.
fn if_references_var(
    condition: &Condition,
    then_block: &Block,
    else_block: Option<&Block>,
    name: &str,
) -> bool {
    condition_references_var(condition, name)
        || (!condition_binds_name(condition, name) && block_references_var(then_block, name))
        || else_block.is_some_and(|b| block_references_var(b, name))
}

/// An arm's pattern scopes its guard and body, so an arm taking the name reads
/// its own binding rather than the one outside.
fn match_arms_reference_var(arms: &[MatchArm], name: &str) -> bool {
    arms.iter().any(|arm| {
        !pattern_binds_name(&arm.pattern, name)
            && (arm
                .guard
                .as_ref()
                .is_some_and(|g| expr_references_var(g, name))
                || expr_references_var(&arm.body, name))
    })
}

/// The initializer binds for the condition, the update and the body, so the
/// walk stops there when it takes the name.
fn for_references_var(f: &ForStmt, name: &str) -> bool {
    let init = f.init.as_deref();
    if init.is_some_and(|i| stmt_references_var(i, name)) {
        return true;
    }
    if init.is_some_and(|i| stmt_binds_name(i, name)) {
        return false;
    }
    f.condition
        .as_ref()
        .is_some_and(|c| condition_references_var(c, name))
        || f.update
            .as_ref()
            .is_some_and(|u| expr_references_var(u, name))
        || block_references_var(&f.body, name)
}

/// Whether a statement binds the name for what follows it, as a C-style `for`'s
/// initializer does for the rest of the loop.
fn stmt_binds_name(stmt: &Stmt, name: &str) -> bool {
    matches!(stmt, Stmt::Let(l) if pattern_binds_name(&l.pattern, name))
}

/// Whether a name a construct binds is the one being looked for, so the body it
/// scopes reads that binder rather than the binding outside.
fn pattern_binds_name(pattern: &Pattern, name: &str) -> bool {
    let mut binds = false;
    for_each_pattern_name(pattern, &mut |bound| binds |= bound.name == name);
    binds
}

/// A let-chain element binds for the elements after it, so the walk stops at the
/// first one taking the name.
fn condition_references_var(condition: &Condition, name: &str) -> bool {
    match condition {
        Condition::Expr(expr) => expr_references_var(expr, name),
        Condition::LetChain { elements, .. } => {
            for elem in elements {
                match elem {
                    ConditionElement::Let { pattern, expr, .. } => {
                        if expr_references_var(expr, name) {
                            return true;
                        }
                        if pattern_binds_name(pattern, name) {
                            return false;
                        }
                    }
                    ConditionElement::Expr(expr) => {
                        if expr_references_var(expr, name) {
                            return true;
                        }
                    }
                }
            }
            false
        }
    }
}

/// Whether a condition's bindings reach past it, into the block it guards.
fn condition_binds_name(condition: &Condition, name: &str) -> bool {
    let Condition::LetChain { elements, .. } = condition else {
        return false;
    };
    elements.iter().any(|elem| match elem {
        ConditionElement::Let { pattern, .. } => pattern_binds_name(pattern, name),
        ConditionElement::Expr(_) => false,
    })
}
