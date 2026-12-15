//! Deliver a freshly built aggregate to its consumer directly, so the binding
//! [`super::sroa`] sees is the literal — its candidate is a `Let` bound to one.
//!
//! `?` leaves two hops in the way. `sroa_variant_return` puts a `Result`-
//! returning call into slots, so an inlined callee that always succeeds builds
//! the `Ok` only for the caller to open again, and re-binds the payload:
//!
//! ```text
//! $vr   = Option<S>::Some(S { … });
//! $qm_v = $variant_payload($vr, case=0);
//! seq    = $qm_v;                          // `mut`, so copy_prop declines
//! ```
//!
//! Neither is elidable alone — `elide_local` wants a local nobody reads, and
//! `copy_prop` will not propagate into one later written. Both collapse here,
//! leaving `seq = S { … }` for SROA to scalarize.

use crate::nir_arena::{BlockId, Body, ExprId, ExprKind, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};

pub(super) struct AggregateForwardRule;

/// A fresh aggregate: an allocation whose identity nothing has observed yet.
fn is_aggregate_literal(body: &Body, expr: ExprId) -> bool {
    matches!(
        body.exprs[expr].kind,
        ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::VariantConstruct { .. }
    )
}

/// The payload `expr` hands back when it is `case_index`'s construct.
fn construct_payload(body: &Body, expr: ExprId, case_index: u32) -> Option<Operand> {
    let ExprKind::VariantConstruct {
        case_index: built,
        payload,
        ..
    } = &body.exprs[expr].kind
    else {
        return None;
    };
    (*built == case_index).then_some(*payload)
}

/// Make `dst` read `payload`: an expression moves into its place, a constant
/// is spliced into its parent's slot.
fn forward(engine: &mut Engine, dst: ExprId, payload: Operand) -> bool {
    match payload {
        Operand::Expr(src) => {
            engine.become_expr(dst, src);
            true
        }
        Operand::Value(_) => engine.redirect_expr(dst, payload),
    }
}

/// The value `stmt` binds, with the local it binds it to.
fn binding(body: &Body, stmt: StmtId) -> Option<(u32, ExprId)> {
    let StmtKind::Let {
        local_index,
        value: Some(value),
        ..
    } = &body.stmts[stmt].kind
    else {
        return None;
    };
    Some((*local_index, value.as_expr()?))
}

/// Reading `local` back out of `source`: either the whole value, or the payload
/// of the case `source` constructs. Returns the node to overwrite and the
/// operand that should replace it.
fn consumer(body: &Body, stmt: StmtId, local: u32, source: ExprId) -> Option<(ExprId, Operand)> {
    let read = match &body.stmts[stmt].kind {
        // `break L: b` — the value an inlined callee's exit hands its block.
        StmtKind::Break {
            value: Some(value), ..
        } => value.as_expr()?,
        _ => binding(body, stmt)?.1,
    };
    match &body.exprs[read].kind {
        // `let b = a` — a copy, kept alive only because `b` is later written.
        ExprKind::Local { index, .. } if *index == local && is_aggregate_literal(body, source) => {
            Some((read, Operand::Expr(source)))
        }
        // `let b = $variant_payload(a, c)` — the construct/extract pair.
        ExprKind::VariantPayload {
            expr, case_index, ..
        } => {
            let ExprKind::Local { index, .. } = &body.exprs[expr.as_expr()?].kind else {
                return None;
            };
            if *index != local {
                return None;
            }
            Some((read, construct_payload(body, source, *case_index)?))
        }
        _ => None,
    }
}

impl Rule for AggregateForwardRule {
    /// The construct sitting directly inside the extraction — nothing to see
    /// through, so no ordering to preserve.
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let ExprKind::VariantPayload {
            expr, case_index, ..
        } = &engine.body.exprs[id].kind
        else {
            return false;
        };
        let (Some(source), case_index) = (expr.as_expr(), *case_index) else {
            return false;
        };
        let Some(payload) = construct_payload(engine.body, source, case_index) else {
            return false;
        };
        forward(engine, id, payload)
    }

    /// The value bound to a local that the next statement reads. The aggregate
    /// moves to where that read stood, so the two statements must be adjacent
    /// and the binding must have this one reader — counting the promoted ones,
    /// which the `Let` would otherwise leave naming a local it no longer binds.
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let stmts = engine.body.blocks[id].stmts.clone();
        for (at, pair) in stmts.windows(2).enumerate() {
            let Some((local, source)) = binding(engine.body, pair[0]) else {
                continue;
            };
            let Some((read, forwarded)) = consumer(engine.body, pair[1], local, source) else {
                continue;
            };
            let sole_reader = engine.local_reads(local).count() == 1
                && engine.local_has_one_version(local)
                && engine.promoted_read_count(local) == 0;
            // A declined forward leaves the body untouched, so a later window
            // may still take.
            if sole_reader && forward(engine, read, forwarded) {
                let mut kept = stmts;
                kept.remove(at);
                engine.set_block_stmts(id, kept);
                return true;
            }
        }
        false
    }
}
