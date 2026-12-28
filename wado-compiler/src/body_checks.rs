//! The checks every program passes before synthesis: effects, purity, affine
//! moves, writes and scoped places. They read [`Semantics`] (the AST, its
//! recorded facts, and the TIR of every clean body, dead ones included), so
//! they see every source function and share their logic with the LSP.
//!
//! Each skips the modules a snapshot serves, which the snapshot's own build
//! puts through all of them.

use crate::Lints;
use crate::affine_move_check::check_affine_moves_semantic;
use crate::ast::Function;
use crate::compiler_host::{CompilerHost, Diagnostic, Severity};
use crate::effect_check::{ReachedEffects, check_semantics};
use crate::hashmap::IndexSet;
use crate::lend_positions::lend_position_diagnostics;
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::scoped_places::scoped_place_diagnostics;
use crate::semantics::Semantics;
use crate::tir::EffectRows;
use crate::write_check::check_writes;

/// What [`check_bodies`] found.
pub(crate) struct Findings {
    pub(crate) errors: Vec<Diagnostic>,
    pub(crate) warnings: Vec<Diagnostic>,
    /// What each effect variable the bodies' calls minted was solved to, those
    /// of the served modules included.
    pub(crate) rows: EffectRows,
    /// What each body checked reaches, those of the served modules left out.
    pub(crate) reached: ReachedEffects,
    /// The `wasi:*` interfaces a library's exports hold, for a library build.
    pub(crate) exported_host_interfaces: Option<IndexSet<String>>,
}

/// Run every check over `sem`. `library_exports` are the functions a library
/// build exports, each with its module.
pub(crate) fn check_bodies<H: CompilerHost>(
    sem: &Semantics,
    library_exports: Option<&[(&ModuleSource, &Function)]>,
    lints: Lints,
    logger: &Logger<'_, H>,
) -> Findings {
    let effects = {
        let _span = logger.span("effect-check/effects");
        check_semantics(sem, library_exports, lints)
    };
    let moves = {
        let _span = logger.span("effect-check/moves");
        check_affine_moves_semantic(sem)
    };
    let writes = {
        let _span = logger.span("effect-check/writes");
        check_writes(sem)
    };
    let (scoped_errors, scoped_warnings): (Vec<_>, Vec<_>) = {
        let _span = logger.span("effect-check/scoped_places");
        scoped_place_diagnostics(sem, lints)
            .into_iter()
            .partition(|diag| diag.severity == Severity::Error)
    };
    let mut errors: Vec<Diagnostic> = writes.into_iter().map(Diagnostic::from).collect();
    errors.extend(scoped_errors);
    errors.extend(effects.effects.into_iter().map(Diagnostic::from));
    errors.extend(effects.purity.into_iter().map(Diagnostic::from));
    errors.extend(moves.into_iter().map(Diagnostic::from));
    let mut warnings = scoped_warnings;
    warnings.extend(lend_position_diagnostics(sem));
    warnings.extend(effects.unhandled.into_iter().map(Diagnostic::from));
    Findings {
        errors,
        warnings,
        rows: effects.rows,
        reached: effects.reached,
        exported_host_interfaces: effects.exported_host_interfaces,
    }
}
