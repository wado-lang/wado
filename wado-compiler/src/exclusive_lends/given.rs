//! What a construct is given: an argument, a scrutinee, an iterable, a handler.

use crate::ast::{Expr, SelfKind};
use crate::elaborator::flow::Access;
use crate::semantics::Semantics;
use crate::source_place;

#[derive(Clone, Copy)]
pub(super) struct Given<'a> {
    /// The place lent, or the expression whose value is taken.
    pub(super) expr: &'a Expr,
    /// How the place is lent, or `None` where the value is taken.
    pub(super) lent: Option<Access>,
}

impl<'a> Given<'a> {
    pub(super) fn of(written: &'a Expr) -> Self {
        match source_place::lent(written) {
            Some((kind, expr)) => Self {
                expr,
                lent: Some(Access::of_lend(kind)),
            },
            None => Self {
                expr: written,
                lent: None,
            },
        }
    }

    /// The receiver of `call`, where it is a method call, lent where the method
    /// takes it so. A receiver has no marker.
    pub(super) fn receiver(sem: &Semantics, call: &'a Expr) -> Option<Self> {
        let Expr::MethodCall(method) = call else {
            return None;
        };
        let lent = if sem.method_call_takes_mut_receiver(call.id()) {
            Some(Access::Write)
        } else {
            sem.method_dispatches_at(call.id())
                .any(|dispatch| dispatch.self_kind == SelfKind::Ref)
                .then_some(Access::Read)
        };
        Some(Self {
            expr: &method.receiver,
            lent,
        })
    }
}

/// What `call` gives each parameter of its callee, the receiver first; nothing
/// where it is no call.
pub(super) fn arguments<'a>(sem: &Semantics, call: &'a Expr) -> Vec<Given<'a>> {
    let args = match call {
        Expr::Call(e) => &e.args,
        Expr::StaticMethodCall(e) => &e.args,
        Expr::MethodCall(e) => &e.args,
        _ => return Vec::new(),
    };
    (Given::receiver(sem, call).into_iter())
        .chain(args.iter().map(Given::of))
        .collect()
}
