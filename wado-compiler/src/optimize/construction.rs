//! What an operand's value was built by, traced back through the bindings,
//! references, blocks, fields and payloads between the two.

use crate::nir_arena::{ExprId, ExprKind, NodeRef, Operand, StmtKind};
use crate::nir_engine::Engine;
use crate::nir_value_graph::builder::FieldFacts;

use super::arena_query::{is_addressed, strip_refs};

/// How far a walk follows bindings, references, blocks and fields, so a long
/// chain costs a fixed amount. Well past what the adaptor shapes need.
const MAX_DEPTH: u32 = 12;

/// Traces a value back to its construction. `facts` says which fields hold what
/// they were built with, whoever else holds the struct.
#[derive(Clone, Copy)]
pub(super) struct Construction<'a> {
    pub(super) facts: &'a FieldFacts,
}

/// What may have written the field read off a struct since it was built.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Written {
    /// Nothing: no assignment in the package names the field.
    Never,
    /// Whoever holds the struct.
    ByHolders,
}

impl Construction<'_> {
    /// The `ClosureToCanonical` the operand's value was built by.
    pub(super) fn canonical(&self, engine: &mut Engine, op: Operand) -> Option<ExprId> {
        self.canonical_within(engine, op, MAX_DEPTH)
    }

    /// The case the operand's value was built as, and its payload.
    pub(super) fn case(&self, engine: &mut Engine, op: Operand) -> Option<(u32, Option<Operand>)> {
        self.case_within(engine, op, MAX_DEPTH)
    }

    fn canonical_within(&self, engine: &mut Engine, op: Operand, depth: u32) -> Option<ExprId> {
        let (expr, depth) = past_transparent(engine, op, depth)?;
        match &engine.body.exprs[expr].kind {
            ExprKind::ClosureToCanonical { .. } => Some(expr),
            ExprKind::Cast { expr: inner, .. } => {
                let inner = *inner;
                self.canonical_within(engine, inner, depth)
            }
            ExprKind::Local { index, .. } => {
                let index = *index;
                let value = binding_value(engine, index)?;
                self.canonical_within(engine, value, depth)
            }
            ExprKind::FieldAccess {
                expr: base,
                field_index,
                ..
            } => {
                let (base, field_index) = (*base, *field_index);
                let field = self.field(engine, base, field_index, depth)?;
                self.canonical_within(engine, field, depth)
            }
            _ => None,
        }
    }

    fn case_within(
        &self,
        engine: &mut Engine,
        op: Operand,
        depth: u32,
    ) -> Option<(u32, Option<Operand>)> {
        if let Some(built) = engine.body.built_case(op) {
            return Some(built);
        }
        let depth = depth.checked_sub(1)?;
        let expr = op.as_expr()?;
        // Not past a reference: whoever holds one may write another case there.
        if let Some(yielded) = engine.body.block_yield(expr) {
            return self.case_within(engine, yielded, depth);
        }
        match &engine.body.exprs[expr].kind {
            ExprKind::Local { index, .. } => {
                let index = *index;
                let value = binding_value(engine, index)?;
                self.case_within(engine, value, depth)
            }
            ExprKind::FieldAccess {
                expr: base,
                field_index,
                ..
            } => {
                let (base, field_index) = (*base, *field_index);
                if self.written(engine, base, field_index) == Written::ByHolders {
                    return None;
                }
                let field = self.field(engine, base, field_index, depth)?;
                self.case_within(engine, field, depth)
            }
            _ => None,
        }
    }

    /// The struct literal the operand's value was built by, when nothing on the
    /// way could have written the field since.
    fn struct_literal(
        &self,
        engine: &mut Engine,
        op: Operand,
        written: Written,
        depth: u32,
    ) -> Option<ExprId> {
        let (expr, depth) = past_transparent(engine, op, depth)?;
        match &engine.body.exprs[expr].kind {
            ExprKind::StructLiteral { .. } => Some(expr),
            ExprKind::Local { index, .. } => {
                let index = *index;
                if written == Written::ByHolders && !field_read_only_local(engine, index) {
                    return None;
                }
                let value = binding_value(engine, index)?;
                self.struct_literal(engine, value, written, depth)
            }
            // A reference out of a case or a field names an object others may
            // hold as well. Only the reference is known to be the one the case
            // was built with: a payload held in place may be written there.
            ExprKind::VariantPayload {
                expr: variant,
                case_index,
                ..
            } if written == Written::Never => {
                let (variant, case_index) = (*variant, *case_index);
                let (built, payload) = self.case_within(engine, variant, depth)?;
                let payload = payload.filter(|&payload| {
                    built == case_index
                        && engine
                            .type_table()
                            .is_reference(engine.body.operand_type(payload))
                })?;
                self.struct_literal(engine, payload, written, depth)
            }
            ExprKind::FieldAccess {
                expr: base,
                field_index,
                ..
            } if written == Written::Never => {
                let (base, field_index) = (*base, *field_index);
                let field = self.field(engine, base, field_index, depth)?;
                self.struct_literal(engine, field, written, depth)
            }
            _ => None,
        }
    }

    /// The operand `base.field_index` reads, when `base` names a struct literal
    /// nothing can have written the field of.
    fn field(
        &self,
        engine: &mut Engine,
        base: Operand,
        field_index: u32,
        depth: u32,
    ) -> Option<Operand> {
        let written = self.written(engine, base, field_index);
        let literal = self.struct_literal(engine, base, written, depth)?;
        let ExprKind::StructLiteral { fields, .. } = &engine.body.exprs[literal].kind else {
            unreachable!("`struct_literal` answers with one");
        };
        fields.get(field_index as usize).map(|f| f.value)
    }

    fn written(&self, engine: &Engine, base: Operand, field_index: u32) -> Written {
        let owner = engine.body.operand_type(base);
        if self
            .facts
            .is_immutable(engine.type_table(), owner, field_index)
        {
            Written::Never
        } else {
            Written::ByHolders
        }
    }
}

/// The expression the operand denotes, past the references around it and the
/// blocks that only yield it, and the budget left for resolving that further.
// A step is charged for the landing expression as well as each block hop, so
// the budget handed back is one an exhausted walk has already refused.
fn past_transparent(engine: &Engine, op: Operand, depth: u32) -> Option<(ExprId, u32)> {
    let mut left = depth.checked_sub(1)?;
    let mut expr = strip_refs(engine.body, op.as_expr()?);
    while let Some(yielded) = engine.body.block_yield(expr) {
        left = left.checked_sub(1)?;
        expr = strip_refs(engine.body, yielded.as_expr()?);
    }
    Some((expr, left))
}

/// The value bound to `local`, when the body binds it exactly once.
fn binding_value(engine: &mut Engine, local: u32) -> Option<Operand> {
    if !engine.local_has_one_version(local) {
        return None;
    }
    let stmt = engine.local_def(local)?;
    let StmtKind::Let { value, .. } = &engine.body.stmts[stmt].kind else {
        return None;
    };
    *value
}

/// Whether every mention of `local` is a plain field read: nothing writes
/// through it, references a field of it, or hands it to a callee.
fn field_read_only_local(engine: &mut Engine, local: u32) -> bool {
    if engine.promoted_read_count(local) > 0 || engine.body_address_taken().contains(&local) {
        return false;
    }
    let reads: Vec<ExprId> = engine.local_reads(local).collect();
    reads.iter().all(|&read| {
        let Some(NodeRef::Expr(access)) = engine.parent_of(NodeRef::Expr(read)) else {
            return false;
        };
        matches!(engine.body.exprs[access].kind, ExprKind::FieldAccess { .. })
            && !engine.is_assign_target(access)
            && !is_addressed(engine, access)
    })
}
