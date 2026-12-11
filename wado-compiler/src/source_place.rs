//! The steps a place written in source takes toward its root: the one
//! decomposition every place question over the AST reads, as
//! [`crate::tir_place`] is over TIR.
//!
//! A cast is a step where it reinterprets its operand
//! ([`crate::type_table::TypeTable::reinterprets`]), which only types tell.
//! [`Casts`] answers that; before types are known, [`AnyCast`] takes every
//! cast as one, and the typed check refuses what a converting cast cannot
//! carry.

use crate::ast::{CastExpr, Expr, IdentExpr, UnaryOp};

/// One step a place takes toward its root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Field,
    Index,
    Deref,
    Reinterpret,
}

/// Whether a cast reinterprets its operand, so a cast of a place is that place.
pub trait Casts {
    fn reinterprets(&self, cast: &CastExpr) -> bool;
}

/// Every cast, for a question asked before types are known.
pub struct AnyCast;

impl Casts for AnyCast {
    fn reinterprets(&self, _cast: &CastExpr) -> bool {
        true
    }
}

/// The step `expr` takes and the expression it takes it over, or `None` where
/// `expr` is a root.
pub fn step<'e>(expr: &'e Expr, casts: &impl Casts) -> Option<(Step, &'e Expr)> {
    match expr {
        Expr::FieldAccess(access) => Some((Step::Field, &access.expr)),
        Expr::Index(index) => Some((Step::Index, &index.expr)),
        Expr::Unary(unary) if unary.op == UnaryOp::Deref => Some((Step::Deref, &unary.expr)),
        Expr::Cast(cast) if casts.reinterprets(cast) => Some((Step::Reinterpret, &cast.expr)),
        _ => None,
    }
}

/// What `expr` stands on past every step `passes` lets through.
pub fn base_through<'e>(
    mut expr: &'e Expr,
    casts: &impl Casts,
    passes: impl Fn(Step) -> bool,
) -> &'e Expr {
    while let Some((step, base)) = step(expr, casts)
        && passes(step)
    {
        expr = base;
    }
    expr
}

/// The expressions `expr` projects from, nearest first, past every step
/// `passes` lets through.
pub fn bases_through<'e, 'c>(
    expr: &'e Expr,
    casts: &'c impl Casts,
    passes: impl Fn(Step) -> bool + 'c,
) -> impl Iterator<Item = &'e Expr> + 'c
where
    'e: 'c,
{
    let base_of = move |at: &'e Expr| match step(at, casts) {
        Some((step, base)) if passes(step) => Some(base),
        _ => None,
    };
    std::iter::successors(base_of(expr), move |&at| base_of(at))
}

/// What `expr` is rooted at past every step.
pub fn root<'e>(expr: &'e Expr, casts: &impl Casts) -> &'e Expr {
    base_through(expr, casts, |_| true)
}

/// The binding `expr` is a place of without crossing a dereference: `x` of
/// `(x.f as T)[i]`, and `None` where it roots elsewhere.
pub fn binding<'e>(expr: &'e Expr, casts: &impl Casts) -> Option<&'e IdentExpr> {
    match base_through(expr, casts, |step| step != Step::Deref) {
        Expr::Ident(ident) => Some(ident),
        _ => None,
    }
}

/// The place `expr` names past the casts that reinterpret it.
pub fn reinterpreted<'e>(expr: &'e Expr, casts: &impl Casts) -> &'e Expr {
    base_through(expr, casts, |step| step == Step::Reinterpret)
}
