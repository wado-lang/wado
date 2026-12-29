//! Where a lend, `&` or `&mut`, may be written. What was lent cannot be kept,
//! so it stands only where the syntax bounds it: [`AstVisitor`] names those
//! places as its lendable ones, and a lend anywhere else is an error. The one
//! exception is the standard library's own: a view's `#[shared_storage]` field.
//! See `docs/wep-2026-12-22-second-class-references.md`.

use crate::ast::{
    AstId, AstVisitor, Attribute, Expr, Item, StructLiteralField, Type, UnaryOp, walk_expr,
    walk_type,
};
use crate::attribute::SHARED_STORAGE;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::semantics::Semantics;
use crate::token::Span;

pub(crate) fn lend_position_diagnostics(sem: &Semantics) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in sem.judged_modules() {
        let mut walk = Misplaced {
            sem,
            sharing: sharing_fields(&module.items),
            found: Vec::new(),
        };
        for item in &module.items {
            walk.visit_item(item);
        }
        out.extend(walk.found.into_iter().map(|(what, span)| Diagnostic {
            severity: Severity::Error,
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
                What::Argument(op) => {
                    format!(
                        "this parameter takes a value, so the argument is written without `{op}`"
                    )
                }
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
    /// An argument of a parameter that takes a value of any type.
    Argument(&'static str),
}

/// The lends of one module written where none goes.
struct Misplaced<'a> {
    sem: &'a Semantics,
    /// The module's `#[shared_storage]` fields. A view's storage is private to
    /// the module declaring it, so no other module gives one a value.
    sharing: Vec<AstId>,
    found: Vec<(What, Span)>,
}

fn sharing_fields(items: &[Item]) -> Vec<AstId> {
    let mut out = Vec::new();
    for item in items {
        if let Item::Struct(decl) = item {
            out.extend(
                (decl.fields.iter())
                    .filter(|field| shares_storage(&field.attrs))
                    .map(|field| field.id),
            );
        }
    }
    out
}

fn shares_storage(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| attr.name == SHARED_STORAGE)
}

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

/// The call `expr` is, and its arguments.
fn arguments(expr: &Expr) -> Option<(AstId, &[Expr])> {
    match expr {
        Expr::Call(call) => Some((call.id, &call.args)),
        Expr::MethodCall(call) => Some((call.id, &call.args)),
        Expr::StaticMethodCall(call) => Some((call.id, &call.args)),
        _ => None,
    }
}

/// The marker of the lend `expr` is, and where it is written. A lend cast to
/// one, `&x as &B`, lends the same place as a `B`.
fn lend(expr: &Expr) -> Option<(&'static str, Span)> {
    match expr {
        Expr::Unary(unary) => match unary.op {
            UnaryOp::Ref => Some(("&", unary.span)),
            UnaryOp::MutRef => Some(("&mut", unary.span)),
            UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot | UnaryOp::Vouched | UnaryOp::Move => {
                None
            }
        },
        Expr::Cast(cast) => {
            lent_type(&cast.target_type)?;
            lend(&cast.expr)
        }
        _ => None,
    }
}

impl Misplaced<'_> {
    /// What the [`lend`] `expr` holds beside its marker.
    fn visit_lent(&mut self, expr: &Expr) {
        match expr {
            Expr::Unary(unary) => self.visit_expr(&unary.expr),
            Expr::Cast(cast) => {
                self.visit_lendable_type(&cast.target_type);
                self.visit_lent(&cast.expr);
            }
            _ => unreachable!("a lend is a marked place or a cast of one"),
        }
    }
}

impl<'ast> AstVisitor<'ast> for Misplaced<'_> {
    fn visit_attributed(&mut self, attrs: &'ast [Attribute], body: impl FnOnce(&mut Self)) {
        if !shares_storage(attrs) {
            body(self);
        }
    }

    fn visit_field_value(&mut self, field: &StructLiteralField) {
        let shares = (self.sem.referenced_symbol(field.name_id))
            .is_some_and(|declared| self.sharing.contains(&declared));
        if shares {
            self.visit_lendable_expr(&field.value);
        } else {
            self.visit_expr(&field.value);
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if let Some((op, span)) = lend(expr) {
            self.found.push((What::Value(op), span));
            self.visit_lent(expr);
            return;
        }
        if let Some((call, args)) = arguments(expr)
            && self.sem.binds_reference(call)
        {
            let lent = args.iter().filter_map(lend);
            (self.found).extend(lent.map(|(op, span)| (What::Argument(op), span)));
        }
        walk_expr(self, expr);
    }

    fn visit_type(&mut self, ty: &Type) {
        if let Some((op, inner)) = lent_type(ty) {
            self.found.push((What::Type(op), inner.span()));
        }
        walk_type(self, ty);
    }

    fn visit_lendable_expr(&mut self, expr: &Expr) {
        if lend(expr).is_some() {
            self.visit_lent(expr);
        } else {
            self.visit_expr(expr);
        }
    }

    fn visit_lendable_type(&mut self, ty: &Type) {
        match lent_type(ty) {
            Some((_, inner)) => self.visit_type(inner),
            None => self.visit_type(ty),
        }
    }
}
