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

/// What `expr` is rooted at past every step.
pub fn root(expr: &Expr) -> &Expr {
    base_through(expr, |_| true)
}

/// The binding `expr` is a place of without crossing a dereference: `x` of
/// `x.f[i]`, and `None` where it roots elsewhere.
pub fn binding(expr: &Expr) -> Option<&IdentExpr> {
    match base_through(expr, |step| step != Step::Deref) {
        Expr::Ident(ident) => Some(ident),
        _ => None,
    }
}
