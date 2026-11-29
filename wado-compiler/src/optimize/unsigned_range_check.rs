//! A range check against a non-negative bound is one unsigned comparison:
//! `0 <= x && x < n` is `(x as u32) < (n as u32)`, since a negative `x` reads
//! as at least `2^31`, past every `n` below it. The violation `x < 0 || x >= n`
//! is likewise `(n as u32) <= (x as u32)`. Every `List` index contract is the
//! first shape, so each index pays one compare where it paid two and an `and`.
//!
//! A bound that may be negative is clamped first: `0 <= x < n` is
//! `x <u (n & !(n >> 31))`, and `0 <= x <= n` is `x <u ((n + 1) & !(n >> 31))`,
//! whose `n + 1` wraps only at `n = MAX`, to the `2^31` that admits every
//! non-negative `x`. The clamp costs what it saves, so it is taken only for a
//! bound bound once outside a loop the check runs in: computed once after that
//! `let`, it leaves each iteration the one compare.
//!
//! It runs after the bounds-check eliminators, which read the two halves of the
//! signed pair separately and would lose the lower half under a cast.

use std::cell::RefCell;

use crate::hashmap::IndexMap;
use crate::nir::NirBinaryOp;
use crate::nir_arena::{ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule, visit_every_body};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::parallel::Executor;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::arena_query::{binary_parts, is_pure_nontrapping_operand_typed, operand_local};
use super::condition_implication::{
    Binds, build_copy_bindings, is_non_negative, operand_same, parse_const_i64,
};

pub fn fuse_unsigned_range_checks(project: &mut NirPackage, exec: &Executor) -> bool {
    visit_every_body(project, exec, |engine| {
        // A snapshot, as condition implication's: a fused check writes no
        // local, so no bind it holds goes stale.
        let rule = UnsignedRangeCheckRule {
            binds: build_copy_bindings(engine),
            clamps: RefCell::default(),
        };
        engine.run(&[&rule])
    })
}

struct UnsignedRangeCheckRule {
    binds: Binds,
    /// The clamped bound minted for each bound local, by whether its check
    /// admits the bound itself.
    clamps: RefCell<IndexMap<(u32, bool), u32>>,
}

/// Which way a fused check answers.
#[derive(Clone, Copy)]
enum Shape {
    /// `0 <= x && x < n` (or `<= n`): holds inside the range.
    Inside,
    /// `x < 0 || x >= n` (or `> n`): holds outside it.
    Outside,
}

/// The unsigned comparison a check fuses into.
enum Fused {
    /// `left op right`, compared unsigned as written: the bound is
    /// non-negative.
    Direct(Operand, NirBinaryOp, Operand),
    /// `x` against the clamp of `bound`, a local bound once outside a loop the
    /// check runs in. `inclusive` where the check admits `bound` itself.
    Clamped {
        x: Operand,
        bound: u32,
        inclusive: bool,
        shape: Shape,
    },
}

impl UnsignedRangeCheckRule {
    /// `a op b` with `op` turned to `<` or `<=` by swapping the sides of a `>`
    /// or `>=`. Only a comparison written in place: the fused one takes over
    /// its operands, which a `let`'s value still holds.
    fn ordered(&self, engine: &Engine, op: Operand) -> Option<(Operand, NirBinaryOp, Operand)> {
        let (left, kind, right) = binary_parts(engine.body, op)?;
        match kind {
            NirBinaryOp::Lt | NirBinaryOp::LtEq => Some((left, kind, right)),
            NirBinaryOp::Gt | NirBinaryOp::GtEq => Some((right, kind.converse()?, left)),
            _ => None,
        }
    }

    /// The `x` of `0 <= x` (`Inside`) or `x < 0` (`Outside`).
    fn zero_side(&self, engine: &Engine, op: Operand, shape: Shape) -> Option<Operand> {
        let (left, kind, right) = self.ordered(engine, op)?;
        let konst = |o| parse_const_i64(engine, &self.binds, o);
        let holds = match (shape, kind) {
            (Shape::Inside, NirBinaryOp::LtEq) => konst(left) == Some(0),
            (Shape::Inside, NirBinaryOp::Lt) => konst(left) == Some(-1),
            (Shape::Outside, NirBinaryOp::Lt) => konst(right) == Some(0),
            (Shape::Outside, NirBinaryOp::LtEq) => konst(right) == Some(-1),
            _ => false,
        };
        holds.then_some(match shape {
            Shape::Inside => right,
            Shape::Outside => left,
        })
    }

    /// The comparison `x < n` / `x <= n` (`Inside`), or `x > n` / `x >= n`
    /// (`Outside`) read as `n < x` / `n <= x`, fuses into.
    fn bound_side(
        &self,
        engine: &mut Engine,
        check: ExprId,
        op: Operand,
        x: Operand,
        shape: Shape,
    ) -> Option<Fused> {
        let (left, kind, right) = self.ordered(engine, op)?;
        let (index, bound) = match shape {
            Shape::Inside => (left, right),
            Shape::Outside => (right, left),
        };
        if !operand_same(engine, &self.binds, index, x) {
            return None;
        }
        if is_non_negative(engine, &self.binds, bound) {
            return Some(Fused::Direct(left, kind, right));
        }
        // `n <= x` violates `x < n`, which admits no `n`; `n < x` violates
        // `x <= n`, which does.
        let inclusive = match (shape, kind) {
            (Shape::Inside, NirBinaryOp::LtEq) | (Shape::Outside, NirBinaryOp::Lt) => true,
            (Shape::Inside, _) | (Shape::Outside, _) => false,
        };
        let bound = operand_local(engine.body, bound)?;
        hoisted_out_of_a_loop(engine, bound, check).then_some(Fused::Clamped {
            x,
            bound,
            inclusive,
            shape,
        })
    }

    /// The comparison `id` fuses into: its halves, each in either order.
    fn fused(&self, engine: &mut Engine, id: ExprId) -> Option<Fused> {
        let ExprKind::Binary { left, op, right } = engine.body.exprs[id].kind else {
            return None;
        };
        let shape = match op {
            NirBinaryOp::And | NirBinaryOp::BitAnd => Shape::Inside,
            NirBinaryOp::Or | NirBinaryOp::BitOr => Shape::Outside,
            _ => return None,
        };
        if engine.body.exprs[id].type_id != TypeTable::BOOL
            || !is_pure_nontrapping_operand_typed(engine.body, right, Some(engine.type_table()))
        {
            return None;
        }
        [(left, right), (right, left)]
            .into_iter()
            .find_map(|(zero, bound)| {
                let x = self.zero_side(engine, zero, shape)?;
                self.bound_side(engine, id, bound, x, shape)
            })
    }

    /// The local holding `bound` clamped as the module docs give, bound once
    /// right after `bound`'s own `let`, where every read of `bound` sees it.
    fn clamp(&self, engine: &mut Engine, bound: u32, inclusive: bool, span: Span) -> u32 {
        if let Some(&clamped) = self.clamps.borrow().get(&(bound, inclusive)) {
            return clamped;
        }
        let ty = engine.locals()[bound as usize].type_id;
        let bits = match engine.type_table().primitive_head(ty) {
            Some(PrimitiveType::I32) => 32,
            Some(PrimitiveType::I64) => 64,
            other => unreachable!("a clamped bound is a signed integer, not {other:?}"),
        };
        let int = |engine: &mut Engine, c: i64| {
            engine.const_operand(ValueKind::Int(c.cast_unsigned(), ty), ty)
        };
        let binary = |engine: &mut Engine, left, op, right| {
            Operand::Expr(engine.alloc_expr(ExprKind::Binary { left, op, right }, ty, span))
        };
        let read = |engine: &mut Engine| {
            let name = engine.local_name(bound);
            Operand::Expr(engine.alloc_expr(ExprKind::Local { index: bound, name }, ty, span))
        };
        let shift = int(engine, bits - 1);
        let sign = read(engine);
        let sign = binary(engine, sign, NirBinaryOp::Shr, shift);
        let all = int(engine, -1);
        let non_negative = binary(engine, sign, NirBinaryOp::BitXor, all);
        let mut admitted = read(engine);
        if inclusive {
            let one = int(engine, 1);
            admitted = binary(engine, admitted, NirBinaryOp::Add, one);
        }
        let value = binary(engine, admitted, NirBinaryOp::BitAnd, non_negative);
        let (bind, _) = engine.bind_minted(CLAMP, value, ty, span);
        let def = engine.local_def(bound).expect("a clamped bound is bound once");
        let Some(NodeRef::Block(block)) = engine.parent_of(NodeRef::Stmt(def)) else {
            unreachable!("a `let` sits in a block");
        };
        let mut stmts = engine.body.blocks[block].stmts.clone();
        let at = stmts
            .iter()
            .position(|&s| s == def)
            .expect("a statement is in its parent block");
        stmts.insert(at + 1, bind);
        engine.set_block_stmts(block, stmts);
        let StmtKind::Let { local_index, .. } = engine.body.stmts[bind].kind else {
            unreachable!("`bind_minted` makes a `let`");
        };
        self.clamps
            .borrow_mut()
            .insert((bound, inclusive), local_index);
        local_index
    }
}

/// What a clamped bound is minted under.
const CLAMP: &str = "clamped_bound";

/// Whether `bound` is bound once, by a `let` outside a loop that `check` runs
/// in, so a clamp after that `let` runs fewer times than the check does.
fn hoisted_out_of_a_loop(engine: &mut Engine, bound: u32, check: ExprId) -> bool {
    if !engine.local_has_one_version(bound) {
        return false;
    }
    let Some(def) = engine.local_def(bound) else {
        return false;
    };
    if !matches!(
        engine.body.stmts[def].kind,
        StmtKind::Let {
            is_mut: false,
            value: Some(_),
            ..
        }
    ) {
        return false;
    }
    let Some(lp) = enclosing_loop(engine, NodeRef::Expr(check)) else {
        return false;
    };
    !is_under(engine, NodeRef::Stmt(def), lp)
}

/// The innermost `Loop` statement `node` sits in.
fn enclosing_loop(engine: &Engine, node: NodeRef) -> Option<StmtId> {
    let mut at = engine.parent_of(node)?;
    loop {
        if let NodeRef::Stmt(s) = at
            && matches!(engine.body.stmts[s].kind, StmtKind::Loop { .. })
        {
            return Some(s);
        }
        at = engine.parent_of(at)?;
    }
}

/// Whether `node` sits under the statement `ancestor`.
fn is_under(engine: &Engine, node: NodeRef, ancestor: StmtId) -> bool {
    let mut at = node;
    while let Some(parent) = engine.parent_of(at) {
        if parent == NodeRef::Stmt(ancestor) {
            return true;
        }
        at = parent;
    }
    false
}

/// The unsigned type of the same width as the signed `ty`.
fn unsigned_of(types: &TypeTable, ty: TypeId) -> Option<TypeId> {
    match types.primitive_head(ty)? {
        PrimitiveType::I32 => Some(TypeTable::U32),
        PrimitiveType::I64 => Some(TypeTable::U64),
        _ => None,
    }
}

impl Rule for UnsignedRangeCheckRule {
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let Some(fused) = self.fused(engine, id) else {
            return false;
        };
        let x = match fused {
            Fused::Direct(left, ..) | Fused::Clamped { x: left, .. } => left,
        };
        let Some(unsigned) = unsigned_of(engine.type_table(), engine.body.operand_type(x)) else {
            return false;
        };
        let span = engine.body.exprs[id].span;
        let (left, op, right) = match fused {
            Fused::Direct(left, op, right) => (left, op, right),
            Fused::Clamped {
                x,
                bound,
                inclusive,
                shape,
            } => {
                let clamped = self.clamp(engine, bound, inclusive, span);
                let ty = engine.locals()[clamped as usize].type_id;
                let name = engine.local_name(clamped);
                let clamped = Operand::Expr(engine.alloc_expr(
                    ExprKind::Local {
                        index: clamped,
                        name,
                    },
                    ty,
                    span,
                ));
                match shape {
                    Shape::Inside => (x, NirBinaryOp::Lt, clamped),
                    Shape::Outside => (clamped, NirBinaryOp::LtEq, x),
                }
            }
        };
        let cast = |engine: &mut Engine, expr| {
            Operand::Expr(engine.alloc_expr(
                ExprKind::Cast {
                    expr,
                    target_type: unsigned,
                },
                unsigned,
                span,
            ))
        };
        let (left, right) = (cast(engine, left), cast(engine, right));
        engine.replace_expr_kind(id, ExprKind::Binary { left, op, right });
        true
    }
}
