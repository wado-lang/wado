//! Lower the `assert_failed` marker reify emits for an assertion failure, a
//! distinct callee precisely so this can treat it unlike an explicit `panic`. By
//! default it rewrites back to `core:rt::panic`, leaving no wrapper frame; under
//! `-f bare-asserts` (default at `-Os`) the cold block becomes `unreachable()`,
//! so the assertion still traps while its message-building falls out at DCE.

use crate::compiler_item::CompilerItem;
use crate::flat_package::FlatPackage;
use crate::synthesis::common::builtin_call;
use crate::tir::{TemplateId, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

/// The real trap-with-message routine `assert_failed` wraps, in its module.
const PANIC: &str = "panic";

/// Lower every `assert_failed(..)` call in `flat`. With `bare_asserts`, each
/// failure cold block becomes a bare trap; otherwise the call is rewritten to a
/// direct `panic`, leaving the diagnostic intact and the codegen unchanged.
<<<<<<< HEAD
pub fn lower(flat: &FlatPackage, bare_asserts: bool) {
    let assert_failed =
        (flat.type_table.borrow().compiler_items()).require_template(CompilerItem::AssertFailed);
||||||| 198b5d792da5
pub fn lower(flat: &FlatPackage, bare_asserts: bool) {
    let (module, name) = {
        let type_table = flat.type_table.borrow();
        let (module, name) = type_table
            .compiler_items()
            .require_function(CompilerItem::AssertFailed);
        (module.clone(), name.to_string())
    };
=======
///
/// It runs ahead of the prune before `lower`, which then drops what only a
/// dropped diagnostic reached, and ahead of `handler_context`, which gives each
/// call the arguments its callee takes.
pub fn lower(flat: &FlatPackage) {
    let (module, name) = {
        let type_table = flat.type_table.borrow();
        let (module, name) = type_table
            .compiler_items()
            .require_function(CompilerItem::AssertFailed);
        (module.clone(), name.to_string())
    };
>>>>>>> origin/main
    let mut visitor = AssertLowering {
<<<<<<< HEAD
        bare_asserts,
        assert_failed,
||||||| 198b5d792da5
        bare_asserts,
        assert_failed: AssertFailed { module, name },
=======
        bare_asserts: flat.codegen_flags.bare_asserts,
        assert_failed: AssertFailed { module, name },
>>>>>>> origin/main
    };
    flat.visit_bodies_mut(&mut visitor);
}

struct AssertLowering {
    bare_asserts: bool,
    /// The registered `core:rt` marker.
    assert_failed: TemplateId,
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
                TirStmtKind::Expr(builtin_call("unreachable", Vec::new(), TypeTable::NEVER)),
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
            func.name = PANIC.to_string();
            func.template = None;
        }
        self.walk_expr(expr);
    }
}
