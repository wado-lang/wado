//! Lowering `FlatPackage` → `NirPackage` (WEP 2026-05-11), as planner then
//! translator. [`plan::plan`] runs the TIR-mutating sub-passes — pattern
//! lowering, global-initializer extraction, boxing, closure lowering, value-copy
//! materialization, string-literal collection — and hands the translator a
//! [`plan::LowerPlan`]. [`translate::translate`] is then a single fold.

pub mod bare_asserts;
pub(crate) mod cast;
mod cold_paths;
pub mod contract_checks;
pub mod merge_instances;
pub mod plan;
pub mod translate;
pub mod wide_arith;
pub(crate) mod wide_int_literal;

use crate::OptOverrides;
use crate::compiler_host::{SpanEmitter, in_span};
use crate::flat_package::FlatPackage;
use crate::logger::{Bail, ErrorSink};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;

use crate::tir::{TirExpr, TirExprKind, TirUnaryOp};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

/// What lowering refuses. The prune ahead of it keeps each module
/// `LivenessScope::judges_whole` answers for whole, and so it is judged whole.
pub fn check(
    flat: &mut FlatPackage,
    errors: &dyn ErrorSink,
    profiler: &dyn SpanEmitter,
) -> Result<(), Bail> {
    in_span(profiler, "lower/check", || {
        plan::check(flat, errors, profiler)
    })?;
    // After the write-backs, which lend a detached `&mut` through a temp: an
    // argument is then a reference the clauses can share with the callee.
    contract_checks::lower(flat);
    Ok(())
}

/// Lower a [`FlatPackage`] that [`check`] passed and return a [`NirPackage`].
pub fn lower(
    mut flat: FlatPackage,
    opt: &OptOverrides,
    profiler: &dyn SpanEmitter,
    exec: &Executor,
) -> NirPackage {
    let plan = in_span(profiler, "lower/plan", || {
        plan::plan(&mut flat, opt, profiler, exec)
    });
    flat.visit_bodies_mut(&mut FieldThroughHandle(&flat.type_table.borrow()));
    // `translate` mints canonical FuncIds and stamps every call node at
    // construction ("born resolved"); there is no post-pass id assignment.
    in_span(profiler, "lower/translate", || {
        translate::translate(flat, plan, profiler, exec)
    })
}

/// NIR reads a field through the one reference that is the struct's handle,
/// so the dereference TIR spells under a field access is folded away once the
/// checks and plans that read it are done.
struct FieldThroughHandle<'t>(&'t TypeTable);

impl TirMutVisitor for FieldThroughHandle<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr(expr);
        let TirExprKind::FieldAccess { expr: base, .. } = &mut expr.kind else {
            return;
        };
        assert!(
            !self.0.is_reference(base.type_id),
            "TIR spells every dereference a field is reached through"
        );
        if let TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: handle,
        } = &mut base.kind
        {
            **base = handle.take();
        }
    }
}
