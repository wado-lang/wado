//! A place taken apart: the steps from the expression toward its root, one at a
//! time. Every walk that asks a question of a place's syntax steps through
//! [`step`], and which roots and steps it accepts is the question it asks.

use crate::compiler_item::{CompilerItem, CompilerItems};
use crate::name::LocalMethodName;
use crate::tir::{FunctionRef, TirExpr, TirExprKind, TirUnaryOp};

/// One step from a place toward its root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Field,
    Payload,
    Index,
    Cast,
    Ref,
    MutRef,
    Deref,
}

impl Step {
    /// A step through a borrow or a dereference.
    #[must_use]
    pub fn is_reference(self) -> bool {
        matches!(self, Step::Ref | Step::MutRef | Step::Deref)
    }
}

/// The step `expr` takes and the expression it takes it over, or `None` where
/// `expr` is a root: a local, a capture, a global, or a value of its own.
#[must_use]
pub fn step(expr: &TirExpr) -> Option<(Step, &TirExpr)> {
    let (step, base) = match &expr.kind {
        TirExprKind::FieldAccess { expr: base, .. } => (Step::Field, base),
        TirExprKind::VariantPayload { expr: base, .. } => (Step::Payload, base),
        TirExprKind::Index { expr: base, .. } => (Step::Index, base),
        TirExprKind::Cast { expr: base, .. } => (Step::Cast, base),
        TirExprKind::Unary { op, expr: base } => (unary_step(*op)?, base),
        _ => return None,
    };
    Some((step, base))
}

/// [`step`] over a mutable expression.
pub fn step_mut(expr: &mut TirExpr) -> Option<(Step, &mut TirExpr)> {
    let (step, base) = match &mut expr.kind {
        TirExprKind::FieldAccess { expr: base, .. } => (Step::Field, base),
        TirExprKind::VariantPayload { expr: base, .. } => (Step::Payload, base),
        TirExprKind::Index { expr: base, .. } => (Step::Index, base),
        TirExprKind::Cast { expr: base, .. } => (Step::Cast, base),
        TirExprKind::Unary { op, expr: base } => (unary_step(*op)?, base),
        _ => return None,
    };
    Some((step, base))
}

fn unary_step(op: TirUnaryOp) -> Option<Step> {
    match op {
        TirUnaryOp::Ref => Some(Step::Ref),
        TirUnaryOp::MutRef => Some(Step::MutRef),
        TirUnaryOp::Deref => Some(Step::Deref),
        TirUnaryOp::Neg | TirUnaryOp::Not | TirUnaryOp::BitNot => None,
    }
}

/// [`step`] over the source's wider grammar, where `a[i]` reads as a call to
/// the indexing accessor, an [`Step::Index`] over the container it takes first.
#[must_use]
pub fn source_step<'e>(expr: &'e TirExpr, items: &CompilerItems) -> Option<(Step, &'e TirExpr)> {
    match &expr.kind {
        TirExprKind::Call { func, args, .. } if is_index_accessor(func, items) => Some((
            Step::Index,
            &args
                .first()
                .expect("an index accessor takes its container first")
                .expr,
        )),
        _ => step(expr),
    }
}

/// `expr` followed toward its root through every step `passes` admits: the
/// node a step it does not admit is taken at, or the root.
#[must_use]
pub fn base_through(expr: &TirExpr, passes: impl Fn(Step) -> bool) -> &TirExpr {
    let mut at = expr;
    while let Some((step, base)) = step(at) {
        if !passes(step) {
            break;
        }
        at = base;
    }
    at
}

/// What `expr` is rooted at, past every step.
#[must_use]
pub fn root(expr: &TirExpr) -> &TirExpr {
    base_through(expr, |_| true)
}

/// [`root`] through the steps of [`source_step`].
#[must_use]
pub fn source_root<'e>(expr: &'e TirExpr, items: &CompilerItems) -> &'e TirExpr {
    let mut at = expr;
    while let Some((_, base)) = source_step(at, items) {
        at = base;
    }
    at
}

/// The place `expr` borrows, where it is a `&` or a `&mut`.
#[must_use]
pub fn borrowed(expr: &TirExpr) -> Option<&TirExpr> {
    match step(expr)? {
        (Step::Ref | Step::MutRef, place) => Some(place),
        _ => None,
    }
}

/// The local `root` reads, where it is one.
#[must_use]
pub fn local_index(root: &TirExpr) -> Option<u32> {
    match root.kind {
        TirExprKind::Local { index, .. } => Some(index),
        _ => None,
    }
}

/// [`base_through`] over a mutable expression.
pub fn base_through_mut(expr: &mut TirExpr, passes: impl Fn(Step) -> bool) -> &mut TirExpr {
    let descends = step(expr).is_some_and(|(step, _)| passes(step));
    if !descends {
        return expr;
    }
    let (_, base) = step_mut(expr).expect("checked above");
    base_through_mut(base, passes)
}

/// Whether this callee is what `a[i]` dispatches to: the `Index*` trait method,
/// or the `array_get_*` builtin under it. Both take the container as `args[0]`.
#[must_use]
pub fn is_index_accessor(func: &FunctionRef, items: &CompilerItems) -> bool {
    if let Some(intrinsic) = func.intrinsic() {
        return matches!(
            intrinsic,
            "array_get_value" | "array_get_value_u8" | "array_get_ref" | "array_get_ref_mut"
        );
    }
    let Some(declared) = func
        .method_info
        .as_ref()
        .and_then(LocalMethodName::trait_decl)
    else {
        return false;
    };
    items
        .trait_among(
            declared,
            &[
                CompilerItem::IndexValue,
                CompilerItem::IndexRef,
                CompilerItem::IndexRefMut,
            ],
        )
        .is_some()
}
