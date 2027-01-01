//! Makes code that names a local, or an environment slot, read it through a
//! reference the slot holds instead.

use crate::hashmap::IndexMap;
use crate::tir::{CaptureSource, TirCapture, TirExpr, TirExprKind, TirUnaryOp, TypeId};
use crate::tir_place::take_reborrowed;
use crate::tir_visitor::TirMutVisitor;

/// Read what the slot `expr` names through the reference of type `held` it now
/// holds.
fn read_through(expr: &mut TirExpr, held: TypeId) {
    let (type_id, span) = (expr.type_id, expr.span);
    let mut reference = expr.take();
    reference.type_id = held;
    *expr = TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: Box::new(reference),
        },
        type_id,
        span,
    );
}

/// Make `capture`, the environment slot `slot` of the closure `body`, hold the
/// reference of type `ref_type` that its source now is.
fn capture_through_ref(capture: &mut TirCapture, slot: u32, ref_type: TypeId, body: &mut TirExpr) {
    capture.type_id = ref_type;
    SlotThroughRef { slot, ref_type }.visit_expr(body);
}

/// Reads environment slot `slot` through the reference it now holds, in this
/// body and in every nested closure handed the slot on.
struct SlotThroughRef {
    slot: u32,
    ref_type: TypeId,
}

impl TirMutVisitor for SlotThroughRef {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Capture { index, .. } => {
                if *index == self.slot {
                    read_through(expr, self.ref_type);
                }
            }
            // A nested body numbers its own environment: follow the slot only
            // where the closure takes it on.
            TirExprKind::Closure { captures, body, .. } => {
                for (slot, capture) in (0..).zip(captures) {
                    if capture.source == CaptureSource::Capture(self.slot) {
                        capture_through_ref(capture, slot, self.ref_type, body);
                    }
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// Reads each local named here through the reference, of the type given, its
/// slot now holds.
pub(crate) struct ThroughReferences<'a>(pub(crate) &'a IndexMap<u32, TypeId>);

impl TirMutVisitor for ThroughReferences<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } => {
                if let Some(&held) = self.0.get(index) {
                    read_through(expr, held);
                }
            }
            // The `&mut` of one is the reference the slot holds.
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                ..
            } => {
                self.walk_expr(expr);
                if let Some(reference) = take_reborrowed(expr) {
                    expr.rewrite(reference);
                }
            }
            TirExprKind::Closure { captures, body, .. } => {
                for (slot, capture) in (0..).zip(captures) {
                    if let Some(held) =
                        (capture.source.local()).and_then(|local| self.0.get(&local))
                    {
                        capture_through_ref(capture, slot, *held, body);
                    }
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}
