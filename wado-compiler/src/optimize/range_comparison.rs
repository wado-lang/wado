//! A comparison whose operands' ranges decide it is its answer: `x as i64 <=
//! i32::MAX` holds for every `i32` `x`, and `b as i32 >= 256` for no `u8` `b`.
//! [`value_range`](super::value_range) says what range each operand is in. A
//! contract check lowers to such a comparison where its operands widen a
//! narrower value, as `i64::clamp`'s `low <= high` does under
//! `clamp(x, n as i64, i32::MAX as i64)`, and the report it keeps costs its
//! function its inlining.

use std::cmp::Ordering;

use crate::const_eval::Value;
use crate::nir_arena::{ExprId, ExprKind, NodeRef};
use crate::nir_engine::{Engine, Rule};

use super::arena_query::is_pure_nontrapping_operand_typed;
use super::value_range::{EngineRanges, Range, range_at};

pub(super) struct RangeDecidedComparisonRule;

impl Rule for RangeDecidedComparisonRule {
    fn apply_expr(&self, e: &mut Engine, id: ExprId) -> bool {
        let ExprKind::Binary { left, op, right } = e.body.exprs[id].kind else {
            return false;
        };
        // Folding drops both operands, and with them any trap they would take.
        let types = Some(e.type_table());
        if op.holds_for(Ordering::Equal).is_none()
            || !is_pure_nontrapping_operand_typed(e.body, left, types)
            || !is_pure_nontrapping_operand_typed(e.body, right, types)
        {
            return false;
        }
        let at = NodeRef::Expr(id);
        let mut ranges = EngineRanges::new(e, None);
        let Some(l) = range_at(&mut ranges, left, at) else {
            return false;
        };
        let Some(r) = range_at(&mut ranges, right, at) else {
            return false;
        };
        // Two known values are constant folding's to compare.
        if l.0 == l.1 && r.0 == r.1 {
            return false;
        }
        let mut answers = orderings(l, r).filter_map(|o| op.holds_for(o));
        let Some(answer) = answers.next() else {
            return false;
        };
        if answers.any(|a| a != answer) {
            return false;
        }
        e.replace_expr_with_value(id, Value::Bool(answer))
    }
}

/// How a value in `l` can relate to one in `r`.
fn orderings((l_lo, l_hi): Range, (r_lo, r_hi): Range) -> impl Iterator<Item = Ordering> {
    [
        (l_lo < r_hi).then_some(Ordering::Less),
        (l_lo <= r_hi && r_lo <= l_hi).then_some(Ordering::Equal),
        (l_hi > r_lo).then_some(Ordering::Greater),
    ]
    .into_iter()
    .flatten()
}
