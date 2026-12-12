//! The steps a place written in source takes toward its root: the one
//! decomposition every place question over the AST reads, as
//! [`crate::tir_place`] is over TIR. A cast is a value, as in Rust, so it is a
//! root.

use crate::ast::{Expr, IdentExpr, UnaryOp};

/// One step a place takes toward its root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Field,
    Index,
    Deref,
}

/// The step `expr` takes and the expression it takes it over, or `None` where
/// `expr` is a root.
pub fn step(expr: &Expr) -> Option<(Step, &Expr)> {
    match expr {
        Expr::FieldAccess(access) => Some((Step::Field, &access.expr)),
        Expr::Index(index) => Some((Step::Index, &index.expr)),
        Expr::Unary(unary) if unary.op == UnaryOp::Deref => Some((Step::Deref, &unary.expr)),
        _ => None,
    }
}

/// What `expr` stands on past every step `passes` lets through.
pub fn base_through(mut expr: &Expr, passes: impl Fn(Step) -> bool) -> &Expr {
    while let Some((step, base)) = step(expr)
        && passes(step)
    {
        expr = base;
    }
    expr
}

/// The expressions `expr` projects from, nearest first, past every step
/// `passes` lets through.
pub fn bases_through<'e>(
    expr: &'e Expr,
    passes: impl Fn(Step) -> bool,
) -> impl Iterator<Item = &'e Expr> {
    let base_of = move |at: &'e Expr| match step(at) {
        Some((step, base)) if passes(step) => Some(base),
        _ => None,
    };
    std::iter::successors(base_of(expr), move |&at| base_of(at))
}

/// The expression the storage `expr` reaches is reached through: its base
/// where it takes a step, and the operand of a borrow, which lends the
/// operand's storage.
pub fn toward_storage(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Unary(unary) if matches!(unary.op, UnaryOp::Ref | UnaryOp::MutRef) => {
            Some(&unary.expr)
        }
        _ => step(expr).map(|(_, base)| base),
    }
}

/// What the storage `expr` reaches is rooted at, past every step and borrow.
pub fn root(mut expr: &Expr) -> &Expr {
    while let Some(base) = toward_storage(expr) {
        expr = base;
    }
    expr
}

/// The binding `expr` is a place of without crossing a dereference: `x` of
/// `x.f[i]`, and `None` where it roots elsewhere.
pub fn binding(expr: &Expr) -> Option<&IdentExpr> {
    match base_through(expr, |step| step != Step::Deref) {
        Expr::Ident(ident) => Some(ident),
        _ => None,
    }
}
