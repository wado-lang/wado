//! Inside an arm of an integer `match` or `switch` that one value reaches, the
//! scrutinee is that value: every expression of the scrutinee's shape becomes
//! the constant, where the arm writes nothing the shape reads. A
//! `match key.len() { 2 => … key[1] … }` then proves the index contract below
//! it.

use crate::const_eval::Value;
use crate::nir::NirLiteralPattern;
use crate::nir_arena::{ExprId, ExprKind, NodeRef, Operand, PatKind, StmtKind};
use crate::nir_engine::{Engine, Rule};
use crate::primitive::PrimitiveType;

use super::arena_query::PureShape;
use super::writes::modifies_any_root;

pub(super) struct ArmScrutineeRule;

impl Rule for ArmScrutineeRule {
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let Some((scrutinee, arms)) = known_arms(engine, id) else {
            return false;
        };
        let Operand::Expr(scrutinee) = scrutinee else {
            return false;
        };
        let bound = bound_value(engine, scrutinee, id);
        let body = &*engine.body;
        let Some(prim) = engine
            .type_table()
            .primitive_head(body.exprs[scrutinee].type_id)
            .filter(|p| {
                matches!(
                    p,
                    PrimitiveType::I8
                        | PrimitiveType::I16
                        | PrimitiveType::I32
                        | PrimitiveType::I64
                        | PrimitiveType::U8
                        | PrimitiveType::U16
                        | PrimitiveType::U32
                        | PrimitiveType::U64
                )
            })
        else {
            return false;
        };
        let leaf = &mut |local| Some(PureShape::Local(local));
        let shapes: Vec<(PureShape, Vec<u32>)> = std::iter::once(Operand::Expr(scrutinee))
            .chain(bound)
            .filter_map(|op| {
                let shape = PureShape::of(body, op, leaf)?;
                let mut roots = Vec::new();
                shape.locals(&mut roots);
                (!roots.is_empty()).then_some((shape, roots))
            })
            .collect();
        let mut known: Vec<(ExprId, i64)> = Vec::new();
        for (arm, value) in arms {
            for (shape, roots) in &shapes {
                if modifies_any_root(engine, arm, roots) {
                    continue;
                }
                body.for_each_node_under(arm, |node| {
                    if let NodeRef::Expr(e) = node
                        && matches!(
                            body.exprs[e].kind,
                            ExprKind::Binary { .. } | ExprKind::Unary { .. } | ExprKind::Cast { .. }
                        )
                        && PureShape::of(body, Operand::Expr(e), leaf).as_ref() == Some(shape)
                    {
                        known.push((e, value));
                    }
                });
            }
        }
        let mut changed = false;
        for (e, value) in known {
            // The raw bits, sign-extended for a signed type, as `Value::Int` holds them.
            let value = Value::Int {
                value: value.cast_unsigned(),
                prim,
            };
            changed |= engine.replace_expr_with_value(e, value);
        }
        changed
    }
}

/// The value a scrutinee local holds, where its one `let` is the statement just
/// before the one that holds the match and so evaluates it first: nothing runs
/// between them.
fn bound_value(engine: &mut Engine, scrutinee: ExprId, matched: ExprId) -> Option<Operand> {
    let ExprKind::Local { index, .. } = engine.body.exprs[scrutinee].kind else {
        return None;
    };
    if !engine.local_has_one_version(index) {
        return None;
    }
    let def = engine.local_def(index)?;
    let StmtKind::Let {
        is_mut: false,
        value: Some(value),
        ..
    } = engine.body.stmts[def].kind
    else {
        return None;
    };
    let Some(NodeRef::Stmt(held)) = engine.parent_of(NodeRef::Expr(matched)) else {
        return None;
    };
    let Some(NodeRef::Block(block)) = engine.parent_of(NodeRef::Stmt(def)) else {
        return None;
    };
    let stmts = &engine.body.blocks[block].stmts;
    let at = stmts.iter().position(|&s| s == def)?;
    (stmts.get(at + 1) == Some(&held)).then_some(value)
}

/// The scrutinee of the `match` or `switch` `id`, and each arm one value
/// reaches, with that value.
fn known_arms(engine: &Engine, id: ExprId) -> Option<(Operand, Vec<(NodeRef, i64)>)> {
    let body = &*engine.body;
    match &body.exprs[id].kind {
        ExprKind::Match { expr, arms } => {
            let arms = arms
                .iter()
                .filter_map(|arm| {
                    let value = match &body.pats[arm.pattern].kind {
                        PatKind::Literal(NirLiteralPattern::I128(v)) => i64::try_from(*v).ok(),
                        PatKind::Literal(NirLiteralPattern::U128(v)) => i64::try_from(*v).ok(),
                        _ => None,
                    }?;
                    Some((NodeRef::Expr(arm.body.as_expr()?), value))
                })
                .collect();
            Some((*expr, arms))
        }
        ExprKind::Switch {
            scrutinee,
            min_value,
            table,
            arms,
            ..
        } => {
            let arms = arms
                .iter()
                .enumerate()
                .filter_map(|(arm, &block)| {
                    let mut reaching = table
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| **t == Some(arm))
                        .map(|(offset, _)| offset);
                    let offset = reaching.next()?;
                    reaching.next().is_none().then(|| {
                        let offset = i64::try_from(offset).expect("a switch table fits i64");
                        (NodeRef::Block(block), min_value + offset)
                    })
                })
                .collect();
            Some((*scrutinee, arms))
        }
        _ => None,
    }
}
