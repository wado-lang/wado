//! A place taken apart: the steps from the expression toward its root, one at a
//! time. A walk built on [`step`] asks its question by which roots and steps it
//! accepts.

use crate::compiler_item::CompilerItem;
use crate::intrinsic::Intrinsic;
use crate::name::RefKind;
use crate::tir::{FunctionRef, LetStorage, TirExpr, TirExprKind, TirLocal, TirUnaryOp, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

/// One step from a place toward its root.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Field,
    Payload,
    Index,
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

/// The one list of the node kinds that are a step, for [`step`] and
/// [`step_mut`] alike.
macro_rules! step_of {
    ($expr:ident $(, $mutability:tt)?) => {
        match & $($mutability)? $expr.kind {
            TirExprKind::FieldAccess { expr: base, .. } => Some((Step::Field, base)),
            TirExprKind::VariantPayload { expr: base, .. } => Some((Step::Payload, base)),
            TirExprKind::Index { expr: base, .. } => Some((Step::Index, base)),
            TirExprKind::Unary { op, expr: base } => unary_step(*op).map(|step| (step, base)),
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::Local { .. }
            | TirExprKind::FuncRef { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::GlobalVarSet { .. }
            | TirExprKind::Binary { .. }
            | TirExprKind::Convert { .. }
            | TirExprKind::Reinterpret { .. }
            | TirExprKind::Assign { .. }
            | TirExprKind::Move { .. }
            | TirExprKind::Call { .. }
            | TirExprKind::CmRawCall { .. }
            | TirExprKind::Block(..)
            | TirExprKind::If { .. }
            | TirExprKind::Match { .. }
            | TirExprKind::StructLiteral { .. }
            | TirExprKind::TupleLiteral { .. }
            | TirExprKind::ArrayLiteral { .. }
            | TirExprKind::TupleSpread { .. }
            | TirExprKind::TupleZip { .. }
            | TirExprKind::TupleLen { .. }
            | TirExprKind::TypePackExpansion { .. }
            | TirExprKind::VariadicTupleComprehension { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::Closure { .. }
            | TirExprKind::IndirectCall { .. }
            | TirExprKind::VariantConstruct { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::LabeledBlock { .. }
            | TirExprKind::VariantTag { .. }
            | TirExprKind::VariantTest { .. }
            | TirExprKind::ListViewOf { .. }
            | TirExprKind::Widen { .. }
            | TirExprKind::WithHandler { .. }
            | TirExprKind::ContextSlot { .. }
            | TirExprKind::WithContext { .. } => None,
        }
        .map(|(step, base)| (step, & $($mutability)? **base))
    };
}

/// The step `expr` takes and the expression it takes it over, or `None` where
/// `expr` is a root: a local, a capture, a global, or a value of its own.
/// A dereference reads past the reinterpretations of its reference: `*(r as
/// &mut T)` is the place `*r` is.
#[must_use]
pub fn step(expr: &TirExpr) -> Option<(Step, &TirExpr)> {
    let (step, base) = step_of!(expr)?;
    Some(if step == Step::Deref {
        (step, past_reinterprets(base))
    } else {
        (step, base)
    })
}

/// [`step`] over a mutable expression.
pub fn step_mut(expr: &mut TirExpr) -> Option<(Step, &mut TirExpr)> {
    let (step, base) = step_of!(expr, mut)?;
    Some(if step == Step::Deref {
        (step, past_reinterprets_mut(base))
    } else {
        (step, base)
    })
}

/// The reference `expr` dereferences, or `expr` where it is no dereference: a
/// field's base past the `Deref` TIR spells for a field read through a reference.
#[must_use]
pub fn past_deref(expr: &TirExpr) -> &TirExpr {
    match step(expr) {
        Some((Step::Deref, reference)) => reference,
        _ => expr,
    }
}

/// [`past_deref`] over a mutable expression.
pub fn past_deref_mut(expr: &mut TirExpr) -> &mut TirExpr {
    if !matches!(step(expr), Some((Step::Deref, _))) {
        return expr;
    }
    let Some((_, reference)) = step_mut(expr) else {
        unreachable!()
    };
    reference
}

/// A reference under the casts that reinterpret it, which reach the place it
/// does: `&mut g` of `&mut g as &mut T`. A converting cast lends another value.
#[must_use]
pub fn past_reinterprets(mut expr: &TirExpr) -> &TirExpr {
    while let TirExprKind::Reinterpret { expr: inner } = &expr.kind {
        expr = inner;
    }
    expr
}

/// The arguments the place `expr` lends may lie in, where `expr` calls a
/// projection: any lent to it.
pub fn lent_from<'a>(
    expr: &'a TirExpr,
    types: &'a TypeTable,
) -> Option<impl Iterator<Item = &'a TirExpr>> {
    let TirExprKind::Call { args, .. } = &expr.kind else {
        return None;
    };
    types.is_reference(expr.type_id).then(|| {
        args.iter()
            .map(|arg| &arg.expr)
            .filter(|arg| types.is_reference(arg.type_id))
    })
}

/// [`past_reinterprets`] over a mutable expression.
pub fn past_reinterprets_mut(expr: &mut TirExpr) -> &mut TirExpr {
    match expr.kind {
        TirExprKind::Reinterpret { ref mut expr } => past_reinterprets_mut(expr),
        _ => expr,
    }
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
fn source_step<'e>(expr: &'e TirExpr, type_table: &TypeTable) -> Option<(Step, &'e TirExpr)> {
    match &expr.kind {
        TirExprKind::Call { func, args, .. } if is_index_accessor(func, type_table) => Some((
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
/// node a step it does not admit is taken at, or the root. A field step takes
/// the dereference beneath it along, so a field read through a reference is
/// rooted at that reference: the handle the field's storage is reached by.
#[must_use]
pub fn base_through(expr: &TirExpr, passes: impl Fn(Step) -> bool) -> &TirExpr {
    let mut at = expr;
    while let Some((step, base)) = step(at) {
        if !passes(step) {
            break;
        }
        at = if step == Step::Field {
            past_deref(base)
        } else {
            base
        };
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
pub fn source_root<'e>(expr: &'e TirExpr, type_table: &TypeTable) -> &'e TirExpr {
    let mut at = expr;
    while let Some((_, base)) = source_step(at, type_table) {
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

/// `place` lent as `ty`, a `kind` reference. A place `*r` names is lent on as
/// `r` itself: lowering takes a `&mut *r` it meets for a fresh box of `*r`,
/// which a write through it is stored back from. An element lent this way is
/// the call its accessor makes, marked as the element was.
#[must_use]
pub fn lend(kind: RefKind, place: TirExpr, ty: TypeId, span: Span) -> TirExpr {
    let element = place.marks().element;
    let op = match kind {
        RefKind::Mut => TirUnaryOp::MutRef,
        RefKind::ImmutableReference => TirUnaryOp::Ref,
    };
    let kind = TirExprKind::Unary {
        op,
        expr: Box::new(place),
    };
    let mut lent = TirExpr::new(kind, ty, span);
    let Some(mut reference) = take_reborrowed(&mut lent) else {
        return lent;
    };
    reference.span = span;
    if element && matches!(reference.kind, TirExprKind::Call { .. }) {
        reference.mark(|marks| marks.element = true);
    }
    reference
}

/// The reference a reborrow `&*r` or `&mut *r` lends again. A `&mut *r` of
/// another type than `r` takes a `&mut` out of a `&`, which `r` does not stand
/// for; a `&mut T` stands wherever a `&T` does. A cast reinterpreting `r` is
/// part of it: `&mut *(h as &mut T)` lends `h as &mut T`.
#[must_use]
pub fn reborrowed(expr: &TirExpr) -> Option<&TirExpr> {
    let (step, place) = step(expr)?;
    let TirExprKind::Unary {
        op: TirUnaryOp::Deref,
        expr: reference,
    } = &place.kind
    else {
        return None;
    };
    let stands = match step {
        Step::Ref => true,
        Step::MutRef => reference.type_id == expr.type_id,
        Step::Field | Step::Payload | Step::Index | Step::Deref => false,
    };
    stands.then_some(&**reference)
}

/// [`reborrowed`], taken out of `expr`.
pub fn take_reborrowed(expr: &mut TirExpr) -> Option<TirExpr> {
    reborrowed(expr)?;
    let Some((_, deref)) = step_mut(expr) else {
        unreachable!("a reborrow borrows")
    };
    let TirExprKind::Unary {
        expr: reference, ..
    } = &mut deref.kind
    else {
        unreachable!("a reborrow borrows a dereference")
    };
    Some(reference.take())
}

/// The local `root` reads, where it is one.
#[must_use]
pub fn local_index(root: &TirExpr) -> Option<u32> {
    match root.kind {
        TirExprKind::Local { index, .. } => Some(index),
        _ => None,
    }
}

/// The local `expr` is rooted at, past every step.
#[must_use]
pub fn root_local(expr: &TirExpr) -> Option<u32> {
    local_index(root(expr))
}

/// Whether a `move` hands the storage of `expr` over: one of `expr` itself, or
/// of a place it is a part of.
#[must_use]
pub fn is_given(expr: &TirExpr) -> bool {
    expr.marks().moves
        || step(expr).is_some_and(|(step, base)| step != Step::Deref && is_given(base))
}

/// What `expr` is rooted at past its fields alone: the slot a move out of the
/// field chain empties a part of. A deref of its own, a subscript, a cast or a
/// payload leaves the chain where it is taken.
#[must_use]
pub fn field_root(expr: &TirExpr) -> &TirExpr {
    base_through(expr, |step| step == Step::Field)
}

/// Whether this callee is what `a[i]` dispatches to: the `Index*` trait method,
/// or the `array_get_*` builtin under it. Both take the container as `args[0]`.
#[must_use]
pub fn is_index_accessor(func: &FunctionRef, type_table: &TypeTable) -> bool {
    if let Some(intrinsic) = func.intrinsic() {
        return matches!(
            intrinsic,
            Intrinsic::ArrayGetValue | Intrinsic::ArrayGetRef | Intrinsic::ArrayGetRefMut
        );
    }
    let implemented =
        (func.method_info.as_ref()).and_then(|method| type_table.implemented_item(method));
    matches!(
        implemented,
        Some(CompilerItem::Index | CompilerItem::IndexMut)
    )
}

/// Whether a `&mut` to `place` is a detached box: a replace type's. Only a
/// `variant` is written so. Only a generic body hides the other replace types,
/// since the reference site refuses theirs where it can read the type. A field
/// or an element boxed by [`TypeTable::boxes_slot`] is its own box, which `*r`
/// reaches.
#[must_use]
pub fn mut_ref_detaches(type_table: &TypeTable, place: &TirExpr) -> bool {
    type_table.is_boxed_reference_target(place.type_id)
        && !(matches!(
            place.kind,
            TirExprKind::FieldAccess { .. }
                | TirExprKind::Unary {
                    op: TirUnaryOp::Deref,
                    ..
                }
        ) && type_table.boxes_slot(place.type_id))
}

/// Lay out the evaluation of the place `place` writes: hand each part of it
/// that a later spelling must not evaluate again to `bind`, in the order the
/// source evaluates them. `bind` moves the part into a temp with the storage
/// given and leaves a read of it behind. This and [`hoist_base`] are the one
/// walk that decides what a place reads once.
///
/// - A reference or a cell along the path is read once, where it is reached,
///   so the place names the object it named then. Below it nothing more is
///   laid out: it is evaluated whole. The `&mut` an index accessor lends is
///   such a reference, so the accessor runs once. A reborrow of a reference
///   read once is read once with it.
/// - A subscript is read once, unless nothing ahead of the place's second
///   spelling can change it: a literal, or a local whose slot is not `mut`.
/// - A slot the path is rooted at holds the storage itself, so it is
///   re-read: a local, a capture, and a global.
/// - A borrow along the path, and an element an index accessor reads or lends
///   shared, are taken afresh of a place, which is laid out instead.
///
/// The second spelling names what those steps reach then, whether it writes
/// the place, reads through it, or stores back a scoped `&mut`, which the
/// specification copies out "to the place" once the scope ends.
///
/// `slots_mut`, from [`slots_mut`], says which locals can be rebound.
pub fn hoist_place(
    type_table: &TypeTable,
    slots_mut: &[bool],
    place: &mut TirExpr,
    bind: &mut PartBinder<'_>,
) {
    if !matches!(place.kind, TirExprKind::GlobalVarGet { .. }) {
        hoist_steps(type_table, slots_mut, place, bind);
    }
}

/// Whether each local slot of a frame is `mut`: the parameters a closure keeps
/// apart from its locals, then the locals. Taken before [`hoist_place`], whose
/// `bind` adds locals.
pub fn slots_mut(params_mut: &[bool], locals: &[TirLocal]) -> Vec<bool> {
    let locals_mut = locals.iter().map(|local| local.is_mut);
    params_mut.iter().copied().chain(locals_mut).collect()
}

/// What [`hoist_place`] hands each part it reads once.
pub type PartBinder<'b> = dyn FnMut(&mut TirExpr, LetStorage) + 'b;

fn hoist_steps(
    type_table: &TypeTable,
    slots_mut: &[bool],
    place: &mut TirExpr,
    bind: &mut PartBinder<'_>,
) {
    mark_subscript_lend(type_table, place);
    match &mut place.kind {
        TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::VariantPayload { expr, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr,
        } => hoist_base(type_table, slots_mut, expr, bind),
        // A borrow lends the place it is taken of.
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr,
        } => hoist_place(type_table, slots_mut, expr, bind),
        TirExprKind::Index { expr, index } => {
            hoist_base(type_table, slots_mut, expr, bind);
            hoist_subscript(slots_mut, index, bind);
        }
        TirExprKind::Call { func, args, .. } if is_index_accessor(func, type_table) => {
            let mut args = args.iter_mut();
            let container = args
                .next()
                .expect("an index accessor takes its container first");
            hoist_base(type_table, slots_mut, &mut container.expr, bind);
            for subscript in args {
                hoist_subscript(slots_mut, &mut subscript.expr, bind);
            }
        }
        // A cast makes a value of its own, which the write lands on.
        TirExprKind::Convert { .. } | TirExprKind::Reinterpret { .. } => {
            bind(place, LetStorage::Planned);
        }
        TirExprKind::Local { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::GlobalVarGet { .. } => {}
        _ => {
            if !is_literal(place) {
                bind(place, LetStorage::Aliased);
            }
        }
    }
}

/// [`hoist_place`] for `base`, a place read through rather than written.
pub fn hoist_base(
    type_table: &TypeTable,
    slots_mut: &[bool],
    base: &mut TirExpr,
    bind: &mut PartBinder<'_>,
) {
    if read_once(type_table, slots_mut, base) {
        bind(base, LetStorage::Aliased);
    } else {
        hoist_steps(type_table, slots_mut, base, bind);
    }
}

/// Whether [`hoist_base`] reads `base` once as a whole: a reference or a cell,
/// unless it is a local nothing can rebind. A borrow, and an element an index
/// accessor reads or lends shared, are taken afresh of a place, which is laid
/// out instead.
fn read_once(type_table: &TypeTable, slots_mut: &[bool], base: &TirExpr) -> bool {
    if let TirExprKind::Local { index, .. } = base.kind
        && !slots_mut[index as usize]
    {
        return false;
    }
    if !type_table.names_elsewhere(base.type_id) {
        return false;
    }
    match &base.kind {
        TirExprKind::Call { func, .. } => {
            !is_index_accessor(func, type_table) || lends_element(type_table, base)
        }
        _ => borrowed(base).is_none(),
    }
}

/// Mark the accessor call `place` dereferences where `place` is the element a
/// subscript lends through it: bound ahead, the call stays the subscript's. A
/// `&mut xs[i]` the source wrote is a lend of its own instead.
fn mark_subscript_lend(type_table: &TypeTable, place: &TirExpr) {
    if let TirExprKind::Unary {
        op: TirUnaryOp::Deref,
        expr: accessor,
    } = &place.kind
        && place.marks().element
        && lends_element(type_table, accessor)
        && !accessor.marks().element
    {
        accessor.mark(|marks| marks.subscript = true);
    }
}

/// [`hoist_place`] for a subscript.
fn hoist_subscript(slots_mut: &[bool], subscript: &mut TirExpr, bind: &mut PartBinder<'_>) {
    if !reads_alike_later(subscript, |index| slots_mut[index as usize]) {
        bind(subscript, LetStorage::Aliased);
    }
}

/// Whether `expr` read later gives what it gives now, whatever runs between:
/// a literal, or a local whose slot is not `mut` as `slot_mut` says.
pub fn reads_alike_later(expr: &TirExpr, slot_mut: impl Fn(u32) -> bool) -> bool {
    match expr.kind {
        TirExprKind::Local { index, .. } => !slot_mut(index),
        _ => is_literal(expr),
    }
}

/// Peel representation-preserving casts off a materialization: a newtype hands
/// over the storage it wraps (WEP 2026-01-29), as freshness already reads it.
pub fn strip_casts(mut expr: &TirExpr) -> &TirExpr {
    while let TirExprKind::Convert { expr: inner, .. } | TirExprKind::Reinterpret { expr: inner } =
        &expr.kind
    {
        expr = inner;
    }
    expr
}

/// A value no statement ahead of it can change.
pub fn is_literal(expr: &TirExpr) -> bool {
    matches!(
        expr.kind,
        TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::Unit
            | TirExprKind::Null
    )
}

/// Whether `expr` is a call handing out an element of its container.
pub fn is_accessor_call(expr: &TirExpr, type_table: &TypeTable) -> bool {
    matches!(&expr.kind, TirExprKind::Call { func, .. } if is_index_accessor(func, type_table))
}

/// Whether `expr` is a call lending an element of its container mutably: a
/// reference like any `&mut`, read once.
pub fn lends_element(type_table: &TypeTable, expr: &TirExpr) -> bool {
    is_accessor_call(expr, type_table) && type_table.ref_kind(expr.type_id) == Some(RefKind::Mut)
}
