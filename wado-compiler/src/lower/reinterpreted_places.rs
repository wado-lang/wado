//! A reinterpretation of a place is that place ([`TypeTable::reinterprets`]).
//! The checks read the tree as written. Here, after them and ahead of the plan,
//! a reference to a reinterpreted place becomes the reference to the place,
//! reinterpreted, and a write into one becomes a write into the place of the
//! value reinterpreted back, so the plan meets only the places it knows.

use std::cell::RefCell;

use crate::flat_package::FlatPackage;
use crate::synthesis::common::reinterpret;
use crate::tir::{TirExpr, TirExprKind, TirUnaryOp};
use crate::tir_place::{Step, base_through_mut};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

pub fn fold(flat: &mut FlatPackage) {
    let mut folder = Folder {
        type_table: &flat.type_table,
    };
    for func in &flat.functions {
        if let Some(body) = func.borrow_mut().body.as_mut() {
            folder.visit_block(body);
        }
    }
    for global in &mut flat.globals {
        folder.visit_expr(global.init.slot_expr_mut());
    }
}

struct Folder<'a> {
    type_table: &'a RefCell<TypeTable>,
}

impl TirMutVisitor for Folder<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr(expr);
        let span = expr.span;
        match &mut expr.kind {
            TirExprKind::Unary {
                op: op @ (TirUnaryOp::Ref | TirUnaryOp::MutRef),
                expr: place,
            } if is_reinterpretation(place) => {
                let op = *op;
                let place = take_place(place);
                let reference_type = {
                    let mut tt = self.type_table.borrow_mut();
                    match op {
                        TirUnaryOp::Ref => tt.make_ref(place.type_id),
                        _ => tt.make_mut_ref(place.type_id),
                    }
                };
                let reference = TirExpr::new(
                    TirExprKind::Unary {
                        op,
                        expr: Box::new(place),
                    },
                    reference_type,
                    span,
                );
                *expr = reinterpret(reference, expr.type_id, span);
            }
            TirExprKind::Assign { target, value } if is_reinterpretation(target) => {
                let place = take_place(target);
                let written = std::mem::replace(&mut **value, unit(span));
                **value = reinterpret(written, place.type_id, span);
                **target = place;
            }
            _ => {}
        }
    }
}

fn is_reinterpretation(expr: &TirExpr) -> bool {
    matches!(expr.kind, TirExprKind::Reinterpret { .. })
}

/// The place under the reinterpretations `slot` holds, taken out of it.
fn take_place(slot: &mut TirExpr) -> TirExpr {
    let place = base_through_mut(slot, |step| step == Step::Reinterpret);
    std::mem::replace(place, unit(place.span))
}

fn unit(span: Span) -> TirExpr {
    TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span)
}
