//! Lower the `assert_failed` marker reify emits for an assertion failure, a
//! distinct callee precisely so this can treat it unlike an explicit `panic`. By
//! default it rewrites back to `core:rt::panic`, leaving no wrapper frame; under
//! `-f bare-asserts` (default at `-Os`) the cold block becomes `unreachable()`,
//! so the assertion still traps while its message-building falls out at DCE.

use crate::compiler_item::CompilerItem;
use crate::flat_package::FlatPackage;
use crate::synthesis::common::{rt_func_ref, unreachable_call};
use crate::tir::{FunctionRef, TemplateId, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

/// Lower every `assert_failed(..)` call in `flat`. With `bare_asserts`, each
/// failure cold block becomes a bare trap; otherwise the call is rewritten to a
/// direct `panic`, leaving the diagnostic intact and the codegen unchanged.
///
/// It runs ahead of the prune before `lower`, which then drops what only a
/// dropped diagnostic reached, and ahead of `handler_context`, which gives each
/// call the arguments its callee takes.
pub fn lower(flat: &FlatPackage) {
    let mut visitor = {
        let tt = flat.type_table.borrow();
        let items = tt.compiler_items();
        AssertLowering {
            bare_asserts: flat.codegen_flags.bare_asserts,
            assert_failed: items.require_template(CompilerItem::AssertFailed),
            panic: rt_func_ref(items, CompilerItem::Panic),
        }
    };
    flat.visit_bodies_mut(&mut visitor);
}

struct AssertLowering {
    bare_asserts: bool,
    /// The registered `core:rt` marker.
    assert_failed: TemplateId,
    /// The trap-with-message routine it wraps.
    panic: FunctionRef,
}

impl TirMutVisitor for AssertLowering {
    fn visit_block(&mut self, block: &mut TirBlock) {
        if self.bare_asserts && block.calls(&self.assert_failed) {
            // `assert_failed` diverges, so every statement here is diagnostic
            // prep (cold_path, message building) or dead code after it. Replace
            // the lot with a bare trap; the WIR trap-based branch-hint inference
            // still marks the enclosing `if` guard cold, so no explicit
            // `cold_path()` marker is needed.
            let span = block.span;
            block.stmts = vec![TirStmt::new(
                TirStmtKind::Expr(unreachable_call(TypeTable::NEVER, span)),
                span,
            )];
            return;
        }
        self.walk_block(block);
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        // Default mode: the marker is transparent — route it straight to
        // `panic` so codegen sees exactly what a direct `panic(<template>)`
        // would produce.
        if !self.bare_asserts
            && let TirExprKind::Call { func, .. } = &mut expr.kind
            && func.instantiates(&self.assert_failed)
        {
            **func = self.panic.clone();
        }
        self.walk_expr(expr);
    }
}
