//! The steps a place written in source takes toward its root: the one
//! decomposition every place question over the AST reads, as
//! [`crate::tir_place`] is over TIR. A cast is a value, as in Rust, so it is a
//! root.

use crate::ast::{AstId, Expr, IndexExpr, UnaryOp};
use crate::tir::TypeId;
use crate::type_table::TypeTable;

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

<<<<<<< HEAD
/// The binding `expr` is a place of without crossing a dereference: `x` of
/// `x.f[i]`, and `None` where it roots elsewhere.
pub fn binding(expr: &Expr) -> Option<&IdentExpr> {
    match base_through(expr, |step| step != Step::Deref) {
        Expr::Ident(ident) => Some(ident),
        _ => None,
    }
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
    while let Some((step, base)) = step(at) {
        if step == Step::Deref || names_elsewhere(base) {
            return true;
        }
        at = base;
    }
    matches!(at, Expr::Ident(_)) || lends(at)
}

||||||| f5e8fb898
/// The binding `expr` is a place of without crossing a dereference: `x` of
/// `x.f[i]`, and `None` where it roots elsewhere.
pub fn binding(expr: &Expr) -> Option<&IdentExpr> {
    match base_through(expr, |step| step != Step::Deref) {
        Expr::Ident(ident) => Some(ident),
        _ => None,
    }
}

=======
>>>>>>> origin/main
/// The expressions a place projects from, innermost last: `o[0][0]`, `o[0]`
/// and `o` for `o[0][0].n`, ending at the first that projects from nothing.
/// A dereference projects nothing: what it reaches is another place's.
pub fn place_bases(target: &Expr) -> impl Iterator<Item = &Expr> {
    bases_through(target, |step| step != Step::Deref)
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

/// The place an argument `&mut place` lends, cast to another reference or not.
pub fn lent(arg: &Expr) -> Option<&Expr> {
    match arg.past_casts() {
        Expr::Unary(unary) if unary.op == UnaryOp::MutRef => Some(&unary.expr),
        _ => None,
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
