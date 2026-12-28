//! Where a lend, `&` or `&mut`, may be written. What was lent cannot be kept,
//! so it stands only where the syntax bounds it: [`AstVisitor`] names those
//! places as its lendable ones, and a lend anywhere else is an error. See
//! `docs/wep-2026-12-22-second-class-references.md`.

use crate::ast::{AstVisitor, Expr, Type, UnaryOp, walk_expr, walk_type};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::semantics::Semantics;
use crate::token::Span;

pub(crate) fn lend_position_diagnostics(sem: &Semantics) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in sem.judged_modules() {
        let mut walk = Misplaced(Vec::new());
        for item in &module.items {
            walk.visit_item(item);
        }
        out.extend(walk.0.into_iter().map(|(what, span)| Diagnostic {
            severity: Severity::Warning,
            code: Code::MisplacedLend,
            message: match what {
                What::Value(op) => format!(
                    "a `{op}` lends a place to a call, an arm, a loop, a handler or a \
                     projection's caller, and cannot be kept; write the value, or write the \
                     `{op}` where the place is used"
                ),
                What::Type(op) => format!(
                    "a `{op}` is no type of its own: it is written on a parameter or on what a \
                     projection returns; hold the value, or a `Shared` where it has several \
                     holders"
                ),
            },
            span: Some(DiagnosticSpan::from_span(
                &span,
                Some(src.source_path().as_str()),
            )),
        }));
    }
    out
}

enum What {
    Value(&'static str),
    Type(&'static str),
}

/// The lends of one module written where none goes.
struct Misplaced(Vec<(What, Span)>);

fn lent_type(ty: &Type) -> Option<(&'static str, &Type)> {
    match ty {
        Type::Reference(inner) => Some(("&", inner)),
        Type::MutReference(inner) => Some(("&mut", inner)),
        Type::Named(_)
        | Type::Generic(_)
        | Type::NamespacedGeneric(_)
        | Type::Function(_)
        | Type::Tuple(_)
        | Type::TypePackSpread(_)
        | Type::Infer(_)
        | Type::Error(_) => None,
    }
}

fn lent_place(expr: &Expr) -> Option<(&'static str, &Expr, Span)> {
    let Expr::Unary(unary) = expr else {
        return None;
    };
    let op = match unary.op {
        UnaryOp::Ref => "&",
        UnaryOp::MutRef => "&mut",
        UnaryOp::Neg
        | UnaryOp::Not
        | UnaryOp::BitNot
        | UnaryOp::Deref
        | UnaryOp::Vouched
        | UnaryOp::Move => return None,
    };
    Some((op, &unary.expr, unary.span))
}

impl AstVisitor<'_> for Misplaced {
    fn visit_expr(&mut self, expr: &Expr) {
        if let Some((op, _, span)) = lent_place(expr) {
            self.0.push((What::Value(op), span));
        }
        walk_expr(self, expr);
    }

    fn visit_type(&mut self, ty: &Type) {
        if let Some((op, inner)) = lent_type(ty) {
            self.0.push((What::Type(op), inner.span()));
        }
        walk_type(self, ty);
    }

    fn visit_lendable_expr(&mut self, expr: &Expr) {
        match lent_place(expr) {
            Some((_, place, _)) => self.visit_expr(place),
            None => self.visit_expr(expr),
        }
    }

    fn visit_lendable_type(&mut self, ty: &Type) {
        match lent_type(ty) {
            Some((_, inner)) => self.visit_type(inner),
            None => self.visit_type(ty),
        }
    }
}
