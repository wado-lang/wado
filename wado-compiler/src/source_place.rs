//! The steps a place written in source takes toward its root: the one
//! decomposition every place question over the AST reads, as
//! [`crate::tir_place`] is over TIR. A cast is a value, as in Rust, so it is a
//! root.

use crate::ast::{AstId, Expr, IndexExpr, UnaryOp};
use crate::name::RefKind;
use crate::tir::TypeId;
use crate::type_table::TypeTable;

/// One step a place takes toward its root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Field,
    Index,
}

/// The step `expr` takes and the expression it takes it over, or `None` where
/// `expr` is a root.
pub fn step(expr: &Expr) -> Option<(Step, &Expr)> {
    match expr {
        Expr::FieldAccess(access) => Some((Step::Field, &access.expr)),
        Expr::Index(index) => Some((Step::Index, &index.expr)),
        _ => None,
    }
}

/// What `expr` stands on past every step, and past each `vouched`.
pub fn innermost(expr: &Expr) -> &Expr {
    let mut at = expr.past_vouched();
    while let Some((_, base)) = step(at) {
        at = base.past_vouched();
    }
    at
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

/// Whether `expr` names storage: a variable, what a reference points to or a
/// cell holds, and a field or element of any, the reference read implicitly or
/// not, or the place a projection lends: `x`, `self.f`, `f().g[i]`.
/// `names_elsewhere` answers whether an expression's value is a reference or a
/// cell, and `lends` whether it calls a projection.
pub fn names_storage(
    expr: &Expr,
    names_elsewhere: impl Fn(&Expr) -> bool,
    lends: impl Fn(&Expr) -> bool,
) -> bool {
    let mut at = expr;
    while let Some((_, base)) = step(at) {
        if names_elsewhere(base) {
            return true;
        }
        at = base;
    }
    matches!(at, Expr::Ident(_)) || lends(at)
}

/// The expressions a place projects from, innermost last: `o[0][0]`, `o[0]`
/// and `o` for `o[0][0].n`, ending at the first that projects from nothing.
pub fn place_bases(target: &Expr) -> impl Iterator<Item = &Expr> {
    let base_of = |at| step(at).map(|(_, base)| base);
    std::iter::successors(base_of(target), move |&at| base_of(at))
}

/// A write into a place, by how it reaches the place.
#[derive(Clone, Copy)]
pub enum Write<'e> {
    /// `place = v` and `place op= v`, which write through what `place`
    /// projects from.
    Assign(&'e Expr),
    /// `&mut place`, which writes the slot `place` names, whatever it holds.
    Lend(&'e Expr),
    /// A method that writes its receiver `place`. A receiver that is a
    /// reference or a cell is written behind, in what it names.
    Receiver(&'e Expr),
}

impl<'e> Write<'e> {
    /// The place written.
    pub fn place(self) -> &'e Expr {
        match self {
            Write::Assign(place) | Write::Lend(place) | Write::Receiver(place) => place,
        }
    }
}

/// The place `expr`, a `&place` or a `&mut place`, lends and how, cast to
/// another lend or not.
pub fn lent(expr: &Expr) -> Option<(RefKind, &Expr)> {
    let Expr::Unary(unary) = expr.past_casts() else {
        return None;
    };
    match unary.op {
        UnaryOp::Ref => Some((RefKind::ImmutableReference, &unary.expr)),
        UnaryOp::MutRef => Some((RefKind::Mut, &unary.expr)),
        UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot | UnaryOp::Vouched | UnaryOp::Move => None,
    }
}

/// Every subscript `write` may land in, before the places' types say where a
/// reference or a cell stops it.
pub fn reachable_subscripts(write: Write<'_>) -> Vec<&IndexExpr> {
    written_subscripts(write, |_| false)
}

/// The subscripts `write` lands in, outermost first, by the type `type_of`
/// gives each place. The walk ends at the first reference or cell: a write
/// behind one lands in what it names, whatever handed it out.
pub fn landing_subscripts<'e>(
    write: Write<'e>,
    types: &TypeTable,
    type_of: impl Fn(AstId) -> Option<TypeId>,
) -> Vec<&'e IndexExpr> {
    written_subscripts(write, |place| {
        type_of(place.id()).is_some_and(|ty| types.names_elsewhere(ty))
    })
}

/// The subscripts `write` passes through, outermost first, up to the first
/// place `is_reference` holds of.
fn written_subscripts(write: Write<'_>, is_reference: impl Fn(&Expr) -> bool) -> Vec<&IndexExpr> {
    let (place, slot, walks_place) = match write {
        Write::Assign(place) => (place, None, false),
        Write::Lend(place) => (place, Some(place), false),
        Write::Receiver(place) => (place, None, true),
    };
    let walked = std::iter::once(place)
        .chain(place_bases(place))
        .skip(usize::from(!walks_place))
        .take_while(|place| !is_reference(place));
    slot.into_iter()
        .chain(walked)
        .filter_map(|expr| match expr {
            Expr::Index(index) => Some(&**index),
            _ => None,
        })
        .collect()
}

/// Whether `expr` is a literal, its sign and its type aside: it reads and runs
/// nothing.
pub fn is_inert(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) => true,
        Expr::Cast(c) => is_inert(&c.expr),
        Expr::Unary(u) => u.op == UnaryOp::Neg && is_inert(&u.expr),
        _ => false,
    }
}

/// Whether evaluating `expr` runs nothing that could write a place.
pub fn runs_nothing(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) | Expr::Ident(_) => true,
        Expr::FieldAccess(f) => runs_nothing(&f.expr),
        Expr::Cast(c) => runs_nothing(&c.expr),
        Expr::Unary(u) => {
            is_inert(expr)
                || matches!(u.op, UnaryOp::Ref | UnaryOp::MutRef) && runs_nothing(&u.expr)
        }
        _ => false,
    }
}
