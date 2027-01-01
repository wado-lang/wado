//! Hands out a read of a type replaced on assignment by value.
//!
//! A `&` of such a type is a box of its own holding the value, so a projection
//! lending one returns the value, and only a call whose `&` is kept pays for
//! the box.

use crate::hashmap::IndexSet;
use crate::intrinsic::Intrinsic;
use crate::name::FunctionId;
use crate::synthesis::common::{builtin_call, deref_expr, ref_expr};
use crate::tir::{TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind, TirUnaryOp};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

/// Make `function` return the value its lends refer to.
pub(super) fn return_values(function: &mut TirFunction, table: &TypeTable) {
    let returned = function.return_type;
    function.return_type = (table.referent(returned)).expect("a projection lends a reference");
    let body = function.body.as_mut().expect("a projection has a body");
    Returns(table).visit_block(body);
}

struct Returns<'a>(&'a TypeTable);

impl TirMutVisitor for Returns<'_> {
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Return { value: Some(value) } => read(value, self.0),
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        // A closure's `return` is its own.
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }
}

/// Turn the reference `lent` into a read of what it refers to.
fn read(lent: &mut TirExpr, table: &TypeTable) {
    let span = lent.span;
    let referent = (table.referent(lent.type_id)).expect("a projection lends a reference");
    let mut taken = lent.take();
    *lent = match &mut taken.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: place,
        } if place.type_id == referent => place.take(),
        TirExprKind::Call { func, args, .. } if func.is_intrinsic(Intrinsic::ArrayGetRef) => {
            let args = args.iter_mut().map(|arg| arg.expr.take()).collect();
            let mut element = builtin_call(Intrinsic::ArrayGetValue, args, referent);
            element.span = span;
            element
        }
        _ => deref_expr(taken, referent, span),
    };
}

/// Read each call in `body` of a function `by_value` names as the value it
/// returns: `*call` is the call, and any other takes a `&` of it.
pub(super) fn read_calls(body: &mut TirBlock, by_value: &IndexSet<FunctionId>, table: &TypeTable) {
    Calls { by_value, table }.visit_block(body);
}

struct Calls<'a> {
    by_value: &'a IndexSet<FunctionId>,
    table: &'a TypeTable,
}

impl Calls<'_> {
    fn returns_value(&self, expr: &TirExpr) -> bool {
        matches!(&expr.kind, TirExprKind::Call { func, .. }
            if self.by_value.contains(&func.function_id()))
    }
}

impl TirMutVisitor for Calls<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: call,
        } = &mut expr.kind
            && self.returns_value(call)
        {
            self.walk_expr(call);
            call.type_id = (self.table.referent(call.type_id)).expect("a projection's call lends");
            let call = call.take();
            expr.rewrite(call);
            return;
        }
        self.walk_expr(expr);
        if self.returns_value(expr) {
            let (lent, span) = (expr.type_id, expr.span);
            expr.type_id = (self.table.referent(lent)).expect("a projection's call lends");
            expr.mark(|marks| marks.element = true);
            *expr = ref_expr(expr.take(), lent, span);
        }
    }
}
