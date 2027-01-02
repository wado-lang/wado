//! Replace a call to a small function no call cycle is cut at
//! ([`cut_call_cycles`]) with its body, spliced into a labeled block so the
//! `return` becomes a `break`.
//!
//! A body carries two prices, parting company where it keeps a cold arm.
//! `inline_cost` is what running one copy costs and is what the threshold
//! judges; `inline_size` is what holding one costs, cold paths included.
//! `InlineBudget` spends the second over a cap set as a percentage of the unit
//! as the loop found it, cheapest body first, and reports at debug level what it
//! turned down. `cold_outline` is what keeps the two prices in agreement, so no
//! level sets a cap by default.
//!
//! A callee over budget as written is re-read under the constants its callers
//! pass, taken across every call site so admission stays a property of the
//! callee. Fitting folded is not enough on its own — admitting every marginal
//! fold measured -9% on cbor-twitter — so the fold must also delete a loop or
//! halve the body. Such a callee then receives no inlining itself: growing a
//! body worth more copied than called past the budget destroys it, one-way.

mod decisions;

use std::cell::{Cell, RefCell};
use std::sync::Mutex;

pub use decisions::InlineLog;
use decisions::{CalleeEntry, Round, SiteEntry};

use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{inline_block_label, inline_temp_name};
use crate::nir::{
    FunctionRef, InlineHint, NirFunction, NirLocal, NirUnaryOp, StructDecls, aggregate_fields,
};
use crate::nir_arena::{
    ArenaCallArg, ArenaStructField, ArenaStructPatternField, ArmData, BlockId, BlockNode, Body,
    ExprId, ExprKind, ExprNode, NodeRef, Operand, PatId, PatKind, PatNode, StmtId, StmtKind,
    StmtNode, Tracked,
};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use cranelift_entity::EntityRef;

use super::arena_query::{self, MarkerBuiltins, RareRuns, stmt_diverges, unreached_through};
use super::body_memo::BodyMemo;
use super::bounds;
use super::gate::{FunctionGate, GatedPass};
use crate::compiler_trace;
use crate::nir::FuncId;
use crate::niri::is_ctfe_eligible;
use crate::optimize::dce::{
    DescriptorCache, ReachabilityCache, ReachableFunctions, reachable_function_positions,
};
use crate::optimize::mod_ref::SummaryCache;
use crate::parallel::{Executor, lock};
use crate::pgo::{Heat, HeatMap};
use crate::rarity::Rarity;
use crate::token::Span;
use crate::trace;

/// Inline cost weights, in emitted Wasm instructions. The threshold is read in
/// the same unit, so "`-O2` inlines a callee of up to N instructions" is a
/// statement about the output rather than about NIR node shape.
mod weight {
    /// One instruction over its operands: arithmetic, a `struct.get`, an
    /// `array.get`, a `ref.test`, a `struct.new`.
    pub const OP: usize = 1;
    /// A call: the `call` itself plus the ABI edge the caller pays for it. Two
    /// rather than one because a callee built out of calls is a driver, and
    /// splicing it exposes nothing the passes downstream can use.
    pub const CALL: usize = 2;
    /// A branch and the block structure around it. Control flow is what makes a
    /// spliced body expensive in the caller — it splits the caller's regions and
    /// costs it register pressure — so it outweighs a straight-line operation.
    pub const BRANCH: usize = 2;
    /// A loop, for the same reason as [`BRANCH`], one step further: a loop
    /// spliced into a caller is a region of its own.
    pub const LOOP: usize = 3;
}

/// The Wasm value type a primitive occupies. `None` for one with no scalar
/// shape of its own — a `v128`, a reference.
fn wasm_shape(type_table: &TypeTable, id: TypeId) -> Option<PrimitiveType> {
    let ResolvedType::Primitive(prim) = type_table.get(id) else {
        return None;
    };
    match prim {
        PrimitiveType::I8
        | PrimitiveType::U8
        | PrimitiveType::I16
        | PrimitiveType::U16
        | PrimitiveType::I32
        | PrimitiveType::U32
        | PrimitiveType::F16
        | PrimitiveType::Bf16
        | PrimitiveType::Bool
        | PrimitiveType::Char => Some(PrimitiveType::I32),
        PrimitiveType::I64 | PrimitiveType::U64 => Some(PrimitiveType::I64),
        PrimitiveType::F32 => Some(PrimitiveType::F32),
        PrimitiveType::F64 => Some(PrimitiveType::F64),
        PrimitiveType::V128 => None,
    }
}

/// Whether a cast emits an instruction, which is what the weights are counted
/// in. `translate_cast` passes a cast between two types of the same Wasm shape
/// straight through — `char`, `u32` and `bool` are all i32 — so charging one
/// prices a callee above what it emits and holds it back from inlining. Only
/// a shape change, or a narrowing the target has to mask, costs anything.
/// Unknown shapes stay charged: this narrows the estimate, never widens it.
fn cast_emits_instruction(type_table: &TypeTable, from: TypeId, to: TypeId) -> bool {
    let (Some(from_shape), Some(to_shape)) =
        (wasm_shape(type_table, from), wasm_shape(type_table, to))
    else {
        return true;
    };
    let narrows = matches!(
        type_table.get(to),
        ResolvedType::Primitive(
            PrimitiveType::I8 | PrimitiveType::U8 | PrimitiveType::I16 | PrimitiveType::U16
        )
    );
    from_shape != to_shape || narrows
}

/// Whether a cast widens an unsigned 32-bit-shaped value to 64 bits, an
/// `i64.extend_i32_u`. A 64-bit target writes a 32-bit result with its upper
/// half cleared, so Cranelift folds the extension into an arithmetic producer or
/// a load (`extend_to_gpr` in the x64 backend), and anywhere else it is a 32-bit
/// register move.
fn is_zero_extension(type_table: &TypeTable, from: TypeId, to: TypeId) -> bool {
    let unsigned = matches!(
        type_table.get(from),
        ResolvedType::Primitive(
            PrimitiveType::U8
                | PrimitiveType::U16
                | PrimitiveType::U32
                | PrimitiveType::Bool
                | PrimitiveType::Char
        )
    );
    unsigned && wasm_shape(type_table, to) == Some(PrimitiveType::I64)
}

/// Which of a body's two prices a walk is computing. Both are counted in
/// [`weight`]'s unit; they differ over cold code, which runs rarely but is
/// emitted all the same.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Price {
    /// What a caller pays to *run* one copy — the question the inline threshold
    /// asks. A block's cold run is no part of it.
    Hot,
    /// What the module pays to *hold* one copy — the question the growth budget
    /// asks. Cold code counts; only what a divergence makes unreachable does
    /// not, since that is never emitted.
    Size,
}

/// The immutable context of the inline cost walk: how many Wasm instructions a
/// callee emits, in the unit [`weight`] defines and under the [`Price`] asked.
///
/// The `seen` set threaded through it charges each promoted value once. The
/// operand graph is hash-consed, so a sub-value reachable from several operands
/// emits once too, and the set also bounds the walk on a wide DAG.
struct CostWalk<'a> {
    body: &'a Body,
    type_table: &'a TypeTable,
    cold: &'a RareRuns,
    price: Price,
    /// The constants this walk prices the body under, or `None` to price it as
    /// written. See [`ConstView`].
    consts: Option<&'a ConstView<'a>>,
    /// Per-callee price to charge a call, indexed by `FuncId`; `0` for one this
    /// pass will leave as a call, or one charged as a call because its loops
    /// run [fixed counts](bounds::loops_run_fixed_counts). See
    /// [`CostWalk::splicing`].
    spliced: &'a [usize],
}

/// What the caller's constant arguments make of a callee's body: which of its
/// parameters hold a constant throughout, which callees fold away on constant
/// arguments, and which of those spin a loop while doing it.
pub(super) struct ConstView<'a> {
    params: &'a IndexSet<u32>,
    foldable: &'a [bool],
    loopy: &'a [bool],
}

/// Promoted values already charged by one walk.
type SeenValues = IndexSet<ValueId>;

impl<'a> CostWalk<'a> {
    fn new(body: &'a Body, type_table: &'a TypeTable, cold: &'a RareRuns, price: Price) -> Self {
        Self {
            body,
            type_table,
            cold,
            price,
            consts: None,
            spliced: &[],
        }
    }

    /// Price the body under the constants `view` says arrive at every call site.
    fn under(mut self, view: &'a ConstView<'a>) -> Self {
        self.consts = Some(view);
        self
    }

    /// Price a call to a callee this pass will splice at what the splice costs,
    /// rather than at the ABI edge. See [`CostWalk::call_price`]; the table
    /// itself is built in [`inline_functions`].
    fn splicing(mut self, spliced: &'a [usize]) -> Self {
        self.spliced = spliced;
        self
    }

    /// What the whole body costs at this walk's price.
    fn whole_body(&self) -> usize {
        self.block(self.body.root(), &mut SeenValues::default())
    }

    /// What a call to `callee` costs this body: the body it splices, when the
    /// table says this pass will splice it, and the ABI edge otherwise.
    ///
    /// [`weight::CALL`] is what a call that *stays* a call costs. The driver it
    /// describes comes in cheap on its own edges, while its caller receives every
    /// one of the bodies behind them. `i64::fmt_decimal` is three such calls, two
    /// of them loops, and splicing it put the whole integer-writing path into
    /// `JsonSerializer::serialize_i64` for -6.9% on json-catalog serialize.
    ///
    /// A site handing the callee *any* constant is charged the edge regardless,
    /// because the constant may unroll the loop the table priced:
    /// `push_be(buf, bits, 8)` in `CborSerializer::serialize_f64` is that shape,
    /// and charging it costs cbor-canada serialize 24%. A callee whose own
    /// constants fix its loops' counts is that call with the argument baked in,
    /// and the table charges it the same way. The precise question —
    /// does the fold this constant licenses delete a loop — is
    /// [`fold_drops_loop`], but it reads a [`ConstView`] over the *callee's*
    /// parameters, not one site's arguments, so `null`, `false` and a radix
    /// argument all switch the lookahead off too.
    fn call_price(&self, callee: FuncId, args: &[ArenaCallArg]) -> usize {
        if args.iter().any(|a| self.arg_is_constant(a.expr)) {
            return weight::CALL;
        }
        let spliced = self.spliced.get(callee.index()).copied().unwrap_or(0);
        spliced.max(weight::CALL)
    }

    /// Whether an argument reaches the callee as a compile-time constant:
    /// written as one, or made one by the caller's constants under
    /// [`CostWalk::under`]. A folded walk is exactly where the literal that
    /// unrolls the callee's loop comes from, so reading only the as-written
    /// shape would charge the loop the caller never receives.
    fn arg_is_constant(&self, op: Operand) -> bool {
        match op {
            Operand::Value(v) if self.body.values.kind(v).is_operand_constant() => true,
            other => self.folds(other),
        }
    }

    /// Whether `op` is a constant once the caller's constant arguments are
    /// substituted, so constant folding decides whatever reads it. Only the
    /// shapes `const_folding` itself folds are admitted.
    fn folds(&self, op: Operand) -> bool {
        let Some(view) = self.consts else {
            return false;
        };
        match op {
            Operand::Value(v) => self.value_folds(view, v),
            Operand::Expr(e) => self.expr_folds(view, e),
        }
    }

    fn value_folds(&self, view: &ConstView<'_>, v: ValueId) -> bool {
        let kind = self.body.values.kind(v);
        if kind.is_operand_constant() {
            return true;
        }
        match kind {
            ValueKind::Binary { lhs, rhs, .. } => {
                self.value_folds(view, *lhs) && self.value_folds(view, *rhs)
            }
            ValueKind::Unary { operand, .. } | ValueKind::Cast { operand, .. } => {
                self.value_folds(view, *operand)
            }
            ValueKind::Opaque(oid) => view
                .params
                .contains(&self.body.values.promoted_opaque_local(*oid)),
            ValueKind::Const(..) => true,
            ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Select { .. }
            | ValueKind::LoopPhi { .. }
            | ValueKind::FieldAccess { .. } => false,
        }
    }

    fn expr_folds(&self, view: &ConstView<'_>, id: ExprId) -> bool {
        match &self.body.exprs[id].kind {
            ExprKind::Local { index, .. } => view.params.contains(index),
            ExprKind::PackedArray(_) | ExprKind::EnumConstruct { .. } => true,
            ExprKind::Binary { left, right, .. } => self.folds(*left) && self.folds(*right),
            ExprKind::Unary { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::FieldAccess { expr, .. }
            | ExprKind::VariantTag { expr }
            | ExprKind::VariantTest { expr, .. }
            | ExprKind::VariantPayload { expr, .. } => self.folds(*expr),
            ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                elements.iter().all(|&e| self.folds(e))
            }
            ExprKind::StructLiteral { fields, .. } => fields.iter().all(|f| self.folds(f.value)),
            ExprKind::VariantConstruct { payload, .. } => self.folds(*payload),
            // A call the compile-time engine runs on constant arguments leaves
            // a literal behind, so it costs the caller nothing.
            ExprKind::Call { func_id, args, .. } => {
                view.foldable[func_id.index()] && args.iter().all(|a| self.folds(a.expr))
            }
            ExprKind::LabeledBlock { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Switch { .. }
            | ExprKind::Index { .. }
            | ExprKind::Assign { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::Dead => false,
        }
    }

    /// [`Self::block`] over a copy of `seen`, for weighing one arm of a decided
    /// branch against another without either charging the other's values.
    fn block_cloned(&self, block: BlockId, seen: &SeenValues) -> (usize, SeenValues) {
        let mut s = seen.clone();
        let c = self.block(block, &mut s);
        (c, s)
    }

    /// The cost of the one arm a decided branch keeps. The rest are pruned
    /// before the caller sees them, so only the survivor is charged — which one
    /// that is takes running the condition, so the cheapest stands in.
    fn decided_arms(&self, costs: Vec<(usize, SeenValues)>, seen: &mut SeenValues) -> usize {
        let Some((cost, won)) = costs.into_iter().min_by_key(|(c, _)| *c) else {
            return 0;
        };
        *seen = won;
        cost
    }

    /// What an `if` costs over its operands. A guard, an arm-less `if` whose
    /// arm is cold throughout, is laid out of line and never merges back, so
    /// running it costs the test and a jump and splits no region: one
    /// [`weight::OP`]. Pricing it as a [`weight::BRANCH`] held `Slice::slice`
    /// back once the `contract` checks of its two `i32::clamp` calls were
    /// copied into it, and with it every fold of a constant slice.
    fn branch_weight(&self, then_block: BlockId, else_block: Option<BlockId>) -> usize {
        let guard = self.price == Price::Hot
            && else_block.is_none()
            && self.cold.start(then_block) == Some(0);
        if guard { weight::OP } else { weight::BRANCH }
    }

    /// Cost of a NIR block: at [`Price::Hot`], the part ahead of its cold run.
    /// A marker emits nothing, and a diverging statement is itself charged but
    /// cuts off its unreachable tail at either price.
    fn block(&self, block: BlockId, seen: &mut SeenValues) -> usize {
        let stmts = match self.price {
            Price::Hot => self.cold.hot(self.body, block),
            Price::Size => &self.body.blocks[block].stmts,
        };
        let mut total = 0;
        for &stmt in stmts {
            if self.cold.marker_at(self.body, stmt).is_some() {
                continue;
            }
            total += self.stmt(stmt, seen);
            if stmt_diverges(self.body, stmt, self.type_table) {
                break;
            }
        }
        total
    }

    fn stmt(&self, stmt: StmtId, seen: &mut SeenValues) -> usize {
        match &self.body.stmts[stmt].kind {
            StmtKind::Expr(expr) => self.operand(*expr, seen),
            // A `let` is a `local.set` the backend folds into its producer, and
            // one whose value is a bare operand disappears in copy propagation.
            StmtKind::LetDestructure { value, .. } => self.operand(*value, seen),
            // A `break L: <expr>` carries a value just like a `return`; charge it
            // so labeled-block-valued callees are not systematically undercounted.
            StmtKind::Let { value, .. }
            | StmtKind::Return { value }
            | StmtKind::Break { value, .. } => value.map_or(0, |v| self.operand(v, seen)),
            StmtKind::If {
                condition,
                then_block,
                else_block,
                ..
            } => {
                if self.folds(*condition) {
                    let mut arms = vec![self.block_cloned(*then_block, seen)];
                    arms.push(match else_block {
                        Some(b) => self.block_cloned(*b, seen),
                        None => (0, seen.clone()),
                    });
                    return self.decided_arms(arms, seen);
                }
                self.branch_weight(*then_block, *else_block)
                    + self.operand(*condition, seen)
                    + self.block(*then_block, seen)
                    + else_block.map_or(0, |b| self.block(b, seen))
            }
            StmtKind::Loop { body } => weight::LOOP + self.block(*body, seen),
            StmtKind::LabeledBlock { block, .. } => self.block(*block, seen),
            StmtKind::Continue => 0,
        }
    }

    /// Cost reached through an operand slot, which holds either a skeleton
    /// expression or a promoted pure value.
    fn operand(&self, op: Operand, seen: &mut SeenValues) -> usize {
        match op {
            Operand::Expr(e) => self.expr(e, seen),
            Operand::Value(v) => self.value(v, seen),
        }
    }

    /// The type an operand carries, where the body records one.
    fn operand_type(&self, op: Operand) -> Option<TypeId> {
        match op {
            Operand::Expr(e) => Some(self.body.exprs[e].type_id),
            Operand::Value(v) => self.body.values.type_of(v),
        }
    }

    /// What a cast from `from` (unknown where the body records no type) to `to`
    /// costs. A zero-extension is emitted but runs as nothing or a register
    /// move, so only [`Price::Size`] charges it.
    fn cast_price(&self, from: Option<TypeId>, to: TypeId) -> usize {
        let Some(from) = from else {
            return weight::OP;
        };
        let runs = match self.price {
            Price::Hot => !is_zero_extension(self.type_table, from, to),
            Price::Size => true,
        };
        usize::from(runs && cast_emits_instruction(self.type_table, from, to)) * weight::OP
    }

    /// Cost of a promoted pure value, charged once per distinct `ValueId`.
    fn value(&self, v: ValueId, seen: &mut SeenValues) -> usize {
        if !seen.insert(v) {
            return 0;
        }
        match self.body.values.kind(v) {
            // A `T.const` / `local.get` the consuming instruction takes in place.
            ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Opaque(_) => 0,
            // An aggregate constant materialises — as a `global.get` once
            // `const_object_globalization` has placed it, as the allocation
            // itself until then.
            ValueKind::Const(..) => weight::OP,
            ValueKind::Binary { lhs, rhs, .. } => {
                weight::OP + self.value(*lhs, seen) + self.value(*rhs, seen)
            }
            ValueKind::Unary { operand, .. } => weight::OP + self.value(*operand, seen),
            ValueKind::Cast { operand, target } => {
                self.cast_price(self.body.values.type_of(*operand), *target)
                    + self.value(*operand, seen)
            }
            // `select_lowering`'s branchless form: one instruction, three operands.
            ValueKind::Select { cond, then, else_ } => {
                weight::OP
                    + self.value(*cond, seen)
                    + self.value(*then, seen)
                    + self.value(*else_, seen)
            }
            // A loop-carried local: the recurrence is the enclosing loop's cost,
            // and the value itself reads as a local.
            ValueKind::LoopPhi { .. } => 0,
            ValueKind::FieldAccess { receiver, .. } => weight::OP + self.value(*receiver, seen),
        }
    }

    fn expr(&self, id: ExprId, seen: &mut SeenValues) -> usize {
        match &self.body.exprs[id].kind {
            // Operand leaves: a `local.get` / `T.const` / `global.get` the
            // consuming instruction takes in place. Charging them is what made a
            // chain of cheap field reads price as high as a call.
            ExprKind::Local { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::EnumConstruct { .. }
            | ExprKind::Dead => 0,

            // An allocation of its own, not a leaf the consumer takes in place.
            ExprKind::PackedArray(_) => weight::OP,

            // One instruction over its operands.
            ExprKind::Binary { left, right, .. } => {
                weight::OP + self.operand(*left, seen) + self.operand(*right, seen)
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::FieldAccess { expr, .. }
            | ExprKind::VariantTag { expr }
            | ExprKind::VariantTest { expr, .. }
            | ExprKind::VariantPayload { expr, .. } => weight::OP + self.operand(*expr, seen),
            ExprKind::Cast { expr, target_type } => {
                self.cast_price(self.operand_type(*expr), *target_type) + self.operand(*expr, seen)
            }
            ExprKind::Index { expr, index, .. } => {
                weight::OP + self.operand(*expr, seen) + self.operand(*index, seen)
            }
            ExprKind::GlobalVarSet { value, .. } => weight::OP + self.operand(*value, seen),
            // The place supplies the store's own instruction — a `FieldAccess`
            // target lowers to `struct.set` where a read would be `struct.get` —
            // so the assignment adds only its value.
            ExprKind::Assign { target, value } => {
                self.expr(*target, seen) + self.operand(*value, seen)
            }

            // One allocation instruction, the initialisers' own cost, and a
            // push per initialiser past [`FREE_ARITY`]. An aggregate's arity is
            // its type's, so leaving every leaf free — sound where arity is
            // fixed — priced a whole-struct constructor as one instruction.
            ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                weight::OP
                    + arity_excess(elements.len())
                    + elements
                        .iter()
                        .map(|e| self.operand(*e, seen))
                        .sum::<usize>()
            }
            ExprKind::StructLiteral { fields, .. } => {
                weight::OP
                    + arity_excess(fields.len())
                    + fields
                        .iter()
                        .map(|f| self.operand(f.value, seen))
                        .sum::<usize>()
            }
            ExprKind::VariantConstruct { payload, .. } => weight::OP + self.operand(*payload, seen),

            // A call is an ABI edge, not an operation — unless the compile-time
            // engine runs it on constant arguments, leaving a literal.
            ExprKind::Call { func_id, args, .. } => {
                if self.folds(Operand::Expr(id)) {
                    return 0;
                }
                self.call_price(*func_id, args)
                    + args
                        .iter()
                        .map(|a| self.operand(a.expr, seen))
                        .sum::<usize>()
            }
            ExprKind::CmRawCall { args, .. } => {
                weight::CALL + args.iter().map(|a| self.operand(*a, seen)).sum::<usize>()
            }
            ExprKind::IndirectCall { callee, args, .. } => {
                weight::CALL
                    + self.operand(*callee, seen)
                    + args.iter().map(|a| self.operand(*a, seen)).sum::<usize>()
            }
            ExprKind::ClosureToCanonical { functor, .. } => {
                weight::CALL + self.operand(*functor, seen)
            }

            // Control flow. Cold arms contribute nothing: `block` stops at a
            // cold run or a diverging statement within each one.
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                if self.folds(*condition) {
                    let mut arms = vec![self.block_cloned(*then_branch, seen)];
                    arms.push(match else_branch {
                        Some(b) => self.block_cloned(*b, seen),
                        None => (0, seen.clone()),
                    });
                    return self.decided_arms(arms, seen);
                }
                self.branch_weight(*then_branch, *else_branch)
                    + self.operand(*condition, seen)
                    + self.block(*then_branch, seen)
                    + else_branch.map_or(0, |b| self.block(b, seen))
            }
            // One branch for the dispatch, and an arm apiece: each is a block
            // spliced into the caller however cheap its body is.
            ExprKind::Match { expr, arms } => {
                if self.folds(*expr) {
                    let costs = arms
                        .iter()
                        .map(|arm| {
                            let mut s = seen.clone();
                            let c = arm.guard.map_or(0, |g| self.operand(g, &mut s))
                                + self.operand(arm.body, &mut s);
                            (c, s)
                        })
                        .collect();
                    return self.decided_arms(costs, seen);
                }
                weight::BRANCH
                    + arms.len() * weight::OP
                    + self.operand(*expr, seen)
                    + arms
                        .iter()
                        .map(|arm| {
                            arm.guard.map_or(0, |g| self.operand(g, seen))
                                + self.operand(arm.body, seen)
                        })
                        .sum::<usize>()
            }
            ExprKind::Switch {
                scrutinee,
                arms,
                default,
                ..
            } => {
                if self.folds(*scrutinee) {
                    let costs = arms
                        .iter()
                        .chain(std::iter::once(default))
                        .map(|&b| self.block_cloned(b, seen))
                        .collect();
                    return self.decided_arms(costs, seen);
                }
                weight::BRANCH
                    + (arms.len() + 1) * weight::OP
                    + self.operand(*scrutinee, seen)
                    + arms.iter().map(|a| self.block(*a, seen)).sum::<usize>()
                    + self.block(*default, seen)
            }

            // Structural: no instruction of its own.
            ExprKind::LabeledBlock { block, .. } => self.block(*block, seen),
        }
    }
}

/// One [`weight::OP`] per initialiser past [`FREE_ARITY`].
fn arity_excess(len: usize) -> usize {
    len.saturating_sub(FREE_ARITY) * weight::OP
}

/// How many operand leaves a node carries before the model charges for them.
/// Two is what a binary — the widest fixed-arity node — already takes free.
const FREE_ARITY: usize = 2;

/// The inline cost of a function body, in the unit [`weight`] defines. `spliced`
/// prices its calls — see [`CostWalk::splicing`]; empty prices them as ABI edges.
fn inline_cost(body: &Body, type_table: &TypeTable, cold: &RareRuns, spliced: &[usize]) -> usize {
    CostWalk::new(body, type_table, cold, Price::Hot)
        .splicing(spliced)
        .whole_body()
}

/// What one copy of `body` occupies, cold paths included — the quantity the
/// growth budget spends. A `cold_path()` branch is free to run and not free to
/// store, so this parts company with [`inline_cost`] exactly where a callee
/// keeps a rare heavy arm: `TreeBuilder::push_row` in the Gale runtime prices at
/// 27 hot and 166 by size.
fn inline_size(body: &Body, type_table: &TypeTable, cold: &RareRuns) -> usize {
    CostWalk::new(body, type_table, cold, Price::Size).whole_body()
}

/// What a run of statements occupies, on the same terms as [`inline_size`].
/// `cold_outline` weighs a region against the call that would replace it with
/// this, since a region's cost is its whole subtree — a lone `panic(…)` call
/// whose argument builds a message is a statement to look at and 150 to hold.
pub(super) fn region_size(
    body: &Body,
    type_table: &TypeTable,
    cold: &RareRuns,
    stmts: &[StmtId],
) -> usize {
    let walk = CostWalk::new(body, type_table, cold, Price::Size);
    let mut seen = SeenValues::default();
    stmts.iter().map(|&s| walk.stmt(s, &mut seen)).sum()
}

/// What a call to a helper taking `param_count` arguments costs the caller: the
/// call itself, plus reading each argument out of a local.
pub(super) fn call_site_size(param_count: usize) -> usize {
    weight::CALL + param_count * weight::OP
}

/// What splicing a leaf at a [`Site::Cold`] may add to its caller. One
/// instruction of code that rarely runs is nothing beside the frame the call it
/// replaces sets up each time it does run: `low_bits` in `core:deflate`, one over
/// its call, ran zlib's decompress 2.4% faster spliced into its 5% path. A
/// callee that calls on keeps a call on the cold run, and is what `cold_outline`
/// moves out of its caller, so it takes no allowance.
const COLD_GROWTH: usize = weight::OP;

/// What splicing a body of `gross` price actually adds to the caller: the body
/// less the call site it replaces.
///
/// The threshold bounds the caller's *increase*, so this is the quantity it
/// judges. Comparing `gross` against it prices every callee as if calling it
/// were free, and so under-inlines by exactly the arity: a four-parameter callee
/// whose call site costs six is worth six more instructions than a nullary one
/// of the same size. [`super::cold_outline`] makes the same trade in the other
/// direction, weighing a region against the call that would replace it.
fn net_cost(gross: usize, param_count: usize) -> usize {
    gross.saturating_sub(call_site_size(param_count))
}

/// What the caller pays for `body` once constant folding has run on it, given
/// the parameters in `view` arrive constant at every call site: a branch a
/// constant decides keeps one arm, and a pure call over constants becomes a
/// literal.
fn inline_cost_folded(
    body: &Body,
    type_table: &TypeTable,
    cold: &RareRuns,
    view: &ConstView<'_>,
    spliced: &[usize],
) -> usize {
    CostWalk::new(body, type_table, cold, Price::Hot)
        .under(view)
        .splicing(spliced)
        .whole_body()
}

fn collect_inner_labels(callee: &Body, node: NodeRef, labels: &mut IndexSet<String>) {
    match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::LabeledBlock { label, .. } = &callee.stmts[s].kind {
                labels.insert(label.clone());
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::LabeledBlock { label, .. } = &callee.exprs[e].kind {
                labels.insert(label.clone());
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    callee.for_each_child(node, |c| collect_inner_labels(callee, c, labels));
}

/// Mints the labels of one caller's inlined blocks. A block encloses the call's
/// arguments, so its label must differ from every label a break there can name.
#[derive(Default)]
struct InlineLabels {
    taken: Option<IndexSet<String>>,
    serial: u32,
}

impl InlineLabels {
    fn fresh(&mut self, caller: &Body, callee: &str) -> String {
        let taken = self.taken.get_or_insert_with(|| {
            let mut taken = IndexSet::default();
            collect_inner_labels(caller, NodeRef::Block(caller.root()), &mut taken);
            taken
        });
        loop {
            let label = inline_block_label(callee, self.serial);
            self.serial += 1;
            if !taken.contains(&label) {
                return label;
            }
        }
    }
}

/// Whether the folds `view` licenses delete a loop — directly, or inside a
/// call they turn into a literal. The model prices a loop at three
/// instructions; what it is worth is however many times it spins, so size
/// alone cannot tell a worthwhile fold from a trivial one.
fn fold_drops_loop(body: &Body, view: &ConstView<'_>, walk: &CostWalk<'_>) -> bool {
    for node in arena_query::reachable_nodes(body) {
        let decided_arms: Vec<BlockId> = match node {
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Call { func_id, args, .. } => {
                    // Both halves: the engine has to be able to run it away
                    // (`foldable`), and there has to be a loop in what goes.
                    if view.foldable[func_id.index()]
                        && view.loopy[func_id.index()]
                        && args.iter().all(|a| walk.folds(a.expr))
                    {
                        return true;
                    }
                    continue;
                }
                ExprKind::If {
                    condition,
                    then_branch,
                    else_branch,
                } if walk.folds(*condition) => {
                    let mut v = vec![*then_branch];
                    v.extend(else_branch);
                    v
                }
                ExprKind::Switch {
                    scrutinee,
                    arms,
                    default,
                    ..
                } if walk.folds(*scrutinee) => {
                    let mut v = arms.clone();
                    v.push(*default);
                    v
                }
                _ => continue,
            },
            NodeRef::Stmt(st) => match &body.stmts[st].kind {
                StmtKind::If {
                    condition,
                    then_block,
                    else_block,
                    ..
                } if walk.folds(*condition) => {
                    let mut v = vec![*then_block];
                    v.extend(else_block);
                    v
                }
                _ => continue,
            },
            NodeRef::Block(_) | NodeRef::Pat(_) => continue,
        };
        // Every arm but the survivor is deleted, so a loop in any of them is a
        // loop the caller may stop running. Which one survives takes evaluating
        // the condition; one loop among them is evidence enough.
        if decided_arms
            .iter()
            .any(|&b| arena_query::block_contains_loop(body, b))
        {
            return true;
        }
    }
    false
}

/// Whether running `body` reaches a safepoint: a call, or an allocation, where
/// the collector may run. A copying collector moves objects there, so every
/// reference live across one is spilled and reloaded, and a loop holds more of
/// them than the callee does. `safepoint_calls` says which calls are one. The
/// literal a `return` hands back, on whichever path a branch or a labeled block
/// takes, is not: it is the body's last act, so what is
/// live across it is what was live across the call it replaces, and a caller
/// that takes it apart deletes it. Nor is a literal of constants that a `let`
/// binds to a local the body never writes (none in `written`), or that a
/// shared `&` lends:
/// `const_object_globalization` builds it once for the module rather than per
/// run. A cold run is no part of the run.
fn has_safepoint(
    body: &Body,
    type_table: &TypeTable,
    cold: &RareRuns,
    safepoint_calls: &[CallSafepoint],
    written: &IndexSet<u32>,
) -> bool {
    struct Walk<'a> {
        body: &'a Body,
        type_table: &'a TypeTable,
        cold: &'a RareRuns,
        safepoint_calls: &'a [CallSafepoint],
        written: &'a IndexSet<u32>,
        /// The literals a `return` hands back, on whichever path it takes.
        returned: IndexSet<ExprId>,
    }
    impl Walk<'_> {
        fn block(&self, block: BlockId) -> bool {
            for &stmt in self.cold.hot(self.body, block) {
                if self.node(NodeRef::Stmt(stmt)) {
                    return true;
                }
                if stmt_diverges(self.body, stmt, self.type_table) {
                    break;
                }
            }
            false
        }

        fn node(&self, node: NodeRef) -> bool {
            match node {
                NodeRef::Block(b) => return self.block(b),
                NodeRef::Expr(e) if self.lends_constant(e) => return false,
                NodeRef::Expr(e) if !self.returned.contains(&e) && self.is_safepoint(e) => {
                    return true;
                }
                NodeRef::Stmt(s) => match self.body.stmts[s].kind {
                    StmtKind::Let {
                        local_index,
                        value: Some(value),
                        ..
                    } if !self.written.contains(&local_index)
                        && is_constant_arg(self.body, value, &IndexSet::default()) =>
                    {
                        return false;
                    }
                    _ => {}
                },
                NodeRef::Expr(_) | NodeRef::Pat(_) => {}
            }
            self.children(node)
        }

        fn children(&self, node: NodeRef) -> bool {
            let mut found = false;
            self.body
                .for_each_child(node, |c| found = found || self.node(c));
            found
        }

        fn is_safepoint(&self, e: ExprId) -> bool {
            match &self.body.exprs[e].kind {
                ExprKind::Call { func_id, .. } => match self.safepoint_calls[func_id.index()] {
                    CallSafepoint::Never => false,
                    CallSafepoint::Always => true,
                    CallSafepoint::WhereObject => !self
                        .type_table
                        .is_primitive_like(self.body.exprs[e].type_id),
                },
                ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => true,
                kind => allocates(kind),
            }
        }

        fn lends_constant(&self, e: ExprId) -> bool {
            matches!(
                self.body.exprs[e].kind,
                ExprKind::Unary { op: NirUnaryOp::Ref, expr }
                    if is_constant_arg(self.body, expr, &IndexSet::default())
            )
        }
    }
    fn allocates(kind: &ExprKind) -> bool {
        matches!(
            kind,
            ExprKind::StructLiteral { .. }
                | ExprKind::TupleLiteral { .. }
                | ExprKind::ArrayLiteral { .. }
                | ExprKind::PackedArray(_)
                | ExprKind::ClosureToCanonical { .. }
                | ExprKind::VariantConstruct { .. }
        )
    }
    let mut returned = IndexSet::default();
    body.for_each_node_under(NodeRef::Block(body.root()), |node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Return {
                value: Some(Operand::Expr(e)),
            } = body.stmts[s].kind
        {
            body.for_each_value_leaf(e, &mut |leaf| {
                if allocates(&body.exprs[leaf].kind) {
                    returned.insert(leaf);
                }
            });
        }
    });
    Walk {
        body,
        type_table,
        cold,
        safepoint_calls,
        written,
        returned,
    }
    .block(body.root())
}

/// Whether a call to a function is a safepoint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CallSafepoint {
    /// A builtin that is a Wasm instruction.
    Never,
    /// A function with a body, or a builtin declaring `#[side_effect(opaque)]`,
    /// which leaves for the host.
    Always,
    /// A builtin whose result is freshly allocated, which allocates only where
    /// that result is an object: a generic one such as `load::<v128>` hands
    /// back a number.
    WhereObject,
}

/// What a call to each function is as a safepoint, by `FuncId` index.
fn safepoint_calls(project: &NirPackage, descriptors: &[FunctionRef]) -> Vec<CallSafepoint> {
    let declarations = &project.builtin_declarations;
    descriptors
        .iter()
        .map(|callee| {
            if declarations.leaves_for_host(callee) {
                CallSafepoint::Always
            } else if declarations.allocates(callee) {
                CallSafepoint::WhereObject
            } else {
                CallSafepoint::Never
            }
        })
        .collect()
}

/// What `inline` reads off one body each round, gathered in one walk; empty for
/// a bodyless function.
#[derive(Default, Debug, PartialEq)]
struct BodyScan {
    /// Locals the body writes, counting a write anywhere in the place (`p.x =
    /// f()` writes `p`) and a mutable hand-out, which is a write the body does
    /// not show.
    written: IndexSet<u32>,
    /// Every `let`, as the local and the value bound to it.
    lets: Vec<(u32, Option<Operand>)>,
    /// Every call, with its by-value arguments keyed by position: an
    /// [`ArgSite`] before the callee's own writes rule any out.
    calls: Vec<ArgSite>,
    /// Whether it makes a call [`BodyScan::calls`] does not list: through a
    /// reference, or across the component boundary.
    calls_out: bool,
    /// The callees called from at least one site a cold marker covers.
    cold_callees: IndexSet<FuncId>,
    /// The callees called from at least one site outside every loop.
    unlooped_callees: IndexSet<FuncId>,
    /// The callees called from at least one site no cold marker covers, with
    /// where those sites sit, by the heat the profile set on the site.
    warm_sites: IndexMap<FuncId, ByHeat<Spots>>,
    /// Whether the body holds a `loop`.
    loopy: bool,
    /// Whether it holds a `loop` the profile does not show spinning less than
    /// once per arrival, so the body's time is in the loop.
    spins: bool,
    /// The callee of the call the body ends in, where that call is handed an
    /// aggregate the body bound itself. See [`Merges`].
    tail_handover: Option<FuncId>,
}

/// The callee `func`'s body ends in calling, where an argument is a struct or a
/// tuple with a field, held by a local that is no parameter.
fn tail_handover(
    func: &NirFunction,
    body: &Body,
    structs: &StructDecls<'_>,
    type_table: &TypeTable,
) -> Option<FuncId> {
    let &last = body.blocks[body.root()].stmts.last()?;
    let (StmtKind::Expr(Operand::Expr(tail))
    | StmtKind::Return {
        value: Some(Operand::Expr(tail)),
    }) = body.stmts[last].kind
    else {
        return None;
    };
    let ExprKind::Call { func_id, args, .. } = &body.exprs[tail].kind else {
        return None;
    };
    let params = func.params().len();
    let built = |arg: &ArenaCallArg| {
        body.argument_local(arg.expr)
            .is_some_and(|local| local as usize >= params)
            && aggregate_fields(body.operand_type(arg.expr), type_table, structs)
                .is_some_and(|(fields, _)| !fields.is_empty())
    };
    args.iter().any(built).then_some(*func_id)
}

/// The functions this round merges into one: a caller that ends by calling a
/// callee no other site calls, and hands it an aggregate it built. The callee
/// moves whatever it costs: the splice copies nothing, leaves nothing of the
/// caller live past it, and lets `sroa` take the aggregate apart. The caller
/// stays a call until the next round prices it whole. Spliced before that, it
/// is a small shell, copied into loops where its callee is too large to follow,
/// and the aggregate stays a heap object there.
struct Merges {
    /// By store position, whether the function moves into its caller.
    moved: Vec<bool>,
    /// By store position, the callee that moves into the function.
    takes: Vec<Option<FuncId>>,
}

impl Merges {
    /// `splices` says whether a caller may ever take a callee in.
    fn of(
        scans: &[BodyScan],
        live: &[bool],
        cold: &[bool],
        call_sites: &[usize],
        splices: impl Fn(usize, FuncId) -> bool,
    ) -> Self {
        let mut merges = Self {
            moved: vec![false; scans.len()],
            takes: vec![None; scans.len()],
        };
        for (caller, scan) in scans.iter().enumerate() {
            if let Some(callee) = scan.tail_handover
                && live[caller]
                && !cold[caller]
                && !scan.cold_callees.contains(&callee)
                && call_sites[callee.index()] == 1
                && splices(caller, callee)
            {
                merges.moved[callee.index()] = true;
                merges.takes[caller] = Some(callee);
            }
        }
        merges
    }

    /// Give up each merge whose callee `cuts` bars.
    fn drop_cut(&mut self, cuts: &IndexSet<FuncId>) {
        for takes in &mut self.takes {
            if let Some(callee) = takes.take_if(|callee| cuts.contains(callee)) {
                self.moved[callee.index()] = false;
            }
        }
    }
}

/// Whether one callee has sites of one heat inside a loop of the body, and
/// outside every loop.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Spots {
    in_loop: bool,
    outside_loops: bool,
}

impl Spots {
    fn any(self) -> bool {
        self.in_loop || self.outside_loops
    }
}

/// The [`BodyScan`]s, and what the last sweep read about each function, kept
/// across rounds.
#[derive(Default)]
pub(super) struct InlineScans {
    bodies: BodyMemo<BodyScan>,
    /// Indexed by store position.
    read: Vec<SweepRead>,
    /// See [`cut_call_cycles`].
    cycle_cuts: IndexSet<FuncId>,
}

/// What a sweep reads about a function that its own body does not decide:
/// as a callee, whether a site admits it; as a caller, which [`Site`] its body
/// starts at. Each moves with call sites anywhere in the program.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SweepRead {
    reach: ByHeat<Reach>,
    fits_cold: bool,
    entry: Site,
}

/// Have the inliner revisit each function whose sweep would read something
/// new: a caller of a callee whose admission moved, and a function whose body
/// starts at another site. For the inliner the gate re-dirties only a changed
/// body, so a callee
/// left with one site after a splice elsewhere would otherwise wait on an
/// unrelated change to reach its last caller. A function new this round is
/// dirty already.
fn revisit_moved_reads(
    before: &[SweepRead],
    after: &[SweepRead],
    scans: &[BodyScan],
    gate: &mut FunctionGate,
) {
    let pair = |i: usize| before.get(i).map(|b| (b, &after[i]));
    let turned = |i: usize| pair(i).is_some_and(|(b, a)| b.entry != a.entry);
    let readmitted =
        |i: usize| pair(i).is_some_and(|(b, a)| (b.reach, b.fits_cold) != (a.reach, a.fits_cold));
    for (caller, scan) in scans.iter().enumerate() {
        if turned(caller)
            || scan
                .calls
                .iter()
                .any(|(callee, _)| readmitted(callee.index()))
        {
            gate.revisit(GatedPass::Inline, FuncId::new(caller));
        }
    }
}

/// Whether the loop `st`, whose body is `inner`, runs its body at least as
/// often as the code around it reaches it. A `while` that only drains a buffer
/// now and then (`BitWriter::write_bits`) does not: its function's time is
/// outside the loop. With no counts, the loop is taken to spin.
///
/// Only the loop's own source is read: a splice brings code counted wherever
/// its callee is written. Of that, a node still in the region around the loop,
/// such as the condition a `while` lowers into the body, counts arrivals rather
/// than iterations.
fn spins(body: &Body, st: StmtId, inner: BlockId, heat_map: &HeatMap) -> bool {
    let written = body.stmts[st].span;
    let Some((around, arrivals)) = heat_map.runs(written) else {
        return true;
    };
    let mut most = None;
    body.for_each_node_under(NodeRef::Block(inner), |node| {
        let span = body.span_of(node);
        if written.encloses(&span)
            && let Some((region, runs)) = heat_map.runs(span)
            && region != around
        {
            most = most.max(Some(runs));
        }
    });
    most.is_none_or(|runs| runs >= arrivals)
}

fn scan_body(
    func: &NirFunction,
    markers: MarkerBuiltins,
    heat_map: &HeatMap,
    structs: &StructDecls<'_>,
    type_table: &TypeTable,
) -> BodyScan {
    let mut scan = BodyScan::default();
    let Some(body) = &func.body else {
        return scan;
    };
    // A site's arguments are keyed by position and the callee's writes by
    // local index.
    assert!(
        func.params()
            .iter()
            .enumerate()
            .all(|(pos, p)| p.local_index == pos as u32),
        "a parameter's local index is its position"
    );
    scan.tail_handover = tail_handover(func, body, structs, type_table);
    let cold = RareRuns::of(body, markers, Rarity::Cold).exprs(body);
    let unlikely = unlikely_runs(body, markers, heat_map).exprs(body);
    let looped = looped_exprs(body);
    let mut copies: Vec<(u32, Operand)> = Vec::new();
    body.for_each_reachable_node(|node| match node {
        NodeRef::Stmt(st) => match &body.stmts[st].kind {
            StmtKind::Let {
                local_index, value, ..
            } => {
                scan.lets.push((*local_index, *value));
                copies.extend(value.map(|value| (*local_index, value)));
            }
            StmtKind::Loop { body: inner } => {
                scan.loopy = true;
                scan.spins |= spins(body, st, *inner, heat_map);
            }
            _ => {}
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Assign { target, value } => {
                scan.written.extend(place_root_local(body, *target));
                if let ExprKind::Local { index, .. } = &body.exprs[*target].kind {
                    copies.push((*index, *value));
                }
            }
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } => {
                scan.written
                    .extend(inner.as_expr().and_then(|x| place_root_local(body, x)));
            }
            // A `&mut` argument is the callee's write. A `&mut` parameter passed
            // on wears no `MutRef` of its own — it is already a reference, so it
            // reaches the next call as a bare place and only `is_mut` says so.
            // `args[0]` carries a method's `&mut self` the same way.
            ExprKind::Call { func_id, args, .. } => {
                for arg in args.iter().filter(|a| a.is_mut) {
                    scan.written
                        .extend(arg.expr.as_expr().and_then(|x| place_root_local(body, x)));
                }
                let by_value = args
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| !a.is_mut)
                    .map(|(pos, a)| (pos as u32, a.expr))
                    .collect();
                scan.calls.push((*func_id, by_value));
                if cold.contains(&e) {
                    scan.cold_callees.insert(*func_id);
                } else {
                    let heat =
                        call_heat(heat_map, &body.exprs[e]).plain_where(unlikely.contains(&e));
                    let spots = scan.warm_sites.entry(*func_id).or_default().at_mut(heat);
                    if looped.contains(&e) {
                        spots.in_loop = true;
                    } else {
                        spots.outside_loops = true;
                    }
                }
                if !looped.contains(&e) {
                    scan.unlooped_callees.insert(*func_id);
                }
            }
            ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => scan.calls_out = true,
            _ => {}
        },
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    });
    // A handle copied out of a place shares the place's object, so a write
    // through the copy writes the root: `let r = xs.repr; array_set(&mut r, …)`,
    // or `r = xs.repr` where LICM reloads a hoisted handle.
    let handle_copies: Vec<[u32; 2]> = copies
        .iter()
        .filter_map(|&(copy, value)| {
            let e = value.as_expr()?;
            if type_table.is_primitive_like(body.exprs[e].type_id) {
                return None;
            }
            Some([copy, place_root_local(body, e)?])
        })
        .collect();
    let mut grew = true;
    while grew {
        grew = false;
        for &[copy, root] in &handle_copies {
            if scan.written.contains(&copy) {
                grew |= scan.written.insert(root);
            }
        }
    }
    scan
}

/// The heat a profile sets on `call`: its region's, bounded by every site a
/// splice carried it through.
fn call_heat(heat_map: &HeatMap, call: &ExprNode) -> Heat {
    heat_map.heat(call.span).min(call.kind.ceiling())
}

/// Every expression under a `loop`. A loop inside another is covered by the
/// outer one's walk, so it is not walked again.
fn looped_exprs(body: &Body) -> IndexSet<ExprId> {
    let mut out = IndexSet::default();
    let mut covered: IndexSet<StmtId> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(st) = node
            && !covered.contains(&st)
            && let StmtKind::Loop { body: b } = &body.stmts[st].kind
        {
            body.for_each_node_under(NodeRef::Block(*b), |n| match n {
                NodeRef::Expr(e) => {
                    out.insert(e);
                }
                NodeRef::Stmt(inner) => {
                    covered.insert(inner);
                }
                NodeRef::Block(_) | NodeRef::Pat(_) => {}
            });
        }
    });
    out
}

/// Locals a body binds once, to a constant, and never writes — the shape a
/// literal argument wears by the time it reaches a call (`let name = "id";
/// f(&name)`), which is otherwise indistinguishable from a runtime value.
fn constant_locals(body: &Body, scan: &BodyScan) -> IndexSet<u32> {
    let mut bound: IndexMap<u32, bool> = IndexMap::default();
    for &(local_index, value) in &scan.lets {
        let is_const =
            value.is_some_and(|value| is_constant_arg(body, value, &IndexSet::default()));
        match bound.get_mut(&local_index) {
            // A second binding of the same slot: keep it only if both are
            // constant, since either may reach the call.
            Some(prev) => *prev &= is_const,
            None => {
                bound.insert(local_index, is_const);
            }
        }
    }
    let written = &scan.written;
    bound
        .into_iter()
        .filter(|&(idx, is_const)| is_const && !written.contains(&idx))
        .map(|(idx, _)| idx)
        .collect()
}

/// The local a place expression is rooted at, through field, index and deref
/// steps: `p.inner[i]` is rooted at `p`.
fn place_root_local(body: &Body, expr: ExprId) -> Option<u32> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. }
        | ExprKind::Unary { expr: inner, .. } => {
            inner.as_expr().and_then(|x| place_root_local(body, x))
        }
        ExprKind::Index { expr: inner, .. } => {
            inner.as_expr().and_then(|x| place_root_local(body, x))
        }
        _ => None,
    }
}

/// Whether an argument reaches the callee as a compile-time constant — the
/// shapes `const_folding` reads as one, plus the `&` a referenced literal wears
/// and the local it may be bound to first.
pub(crate) fn is_constant_arg(body: &Body, op: Operand, const_locals: &IndexSet<u32>) -> bool {
    folds_to_constant(body, op, const_locals, None)
}

/// The parameters among `params` that hold a number. A constant receiver halves
/// almost any method, so only a number is worth waiting for.
fn numeric_params(
    func: &NirFunction,
    params: &IndexSet<u32>,
    type_table: &TypeTable,
) -> IndexSet<u32> {
    params
        .iter()
        .copied()
        .filter(|&p| type_table.is_primitive_like(func.params()[p as usize].type_id))
        .collect()
}

/// [`is_constant_arg`], also seeing what the compile-time engine reads as a
/// value given `ctfe_eligible`: a call to an eligible callee given such
/// arguments, a field of such a value, and a block exiting with one.
fn folds_to_constant(
    body: &Body,
    op: Operand,
    const_locals: &IndexSet<u32>,
    ctfe_eligible: Option<&[bool]>,
) -> bool {
    let recurse = |op| folds_to_constant(body, op, const_locals, ctfe_eligible);
    match op {
        // `Const` covers the aggregate a string / list literal becomes once
        // frozen.
        Operand::Value(v) => {
            let kind = body.values.kind(v);
            kind.is_operand_constant() || matches!(kind, ValueKind::Const(..))
        }
        Operand::Expr(e) => match &body.exprs[e].kind {
            ExprKind::PackedArray(_) | ExprKind::EnumConstruct { .. } => true,
            ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => recurse(*expr),
            ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                elements.iter().all(|&e| recurse(e))
            }
            ExprKind::StructLiteral { fields, .. } => fields.iter().all(|f| recurse(f.value)),
            ExprKind::VariantConstruct { payload, .. } => recurse(*payload),
            ExprKind::Local { index, .. } => const_locals.contains(index),
            ExprKind::Call { func_id, args, .. } => {
                ctfe_eligible.is_some_and(|eligible| eligible[func_id.index()])
                    && args.iter().all(|a| recurse(a.expr))
            }
            // The engine reads a field of a value it holds. `let_block_flatten`
            // lays a block's statements out before the engine runs, so what
            // reaches the call is the value the block exits with: one value
            // where the block has one exit. Several leave the choice to the
            // run, and none means the block never yields one.
            ExprKind::FieldAccess { expr, .. } => ctfe_eligible.is_some() && recurse(*expr),
            ExprKind::LabeledBlock { .. } => {
                ctfe_eligible.is_some()
                    && matches!(
                        body.block_exits(e).expect("a labeled block")[..],
                        [Some(v)] if recurse(v)
                    )
            }
            ExprKind::Dead
            | ExprKind::Binary { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::VariantPayload { .. }
            | ExprKind::Index { .. }
            | ExprKind::Assign { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Switch { .. } => false,
        },
    }
}

/// The locals of `body` the compile-time engine may hold a constant for: each
/// immutable one [once bound](single_bindings) to a value [`folds_to_constant`]
/// reads as one, given the others. The engine seeds no region from a `let mut`,
/// written or not.
fn engine_constant_locals(
    body: &Body,
    locals: &[NirLocal],
    bindings: &IndexMap<u32, Operand>,
    ctfe_eligible: &[bool],
) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    // A binding may read a local bound after it in `bindings`, such as one its
    // own block binds, so settle until a sweep adds none.
    loop {
        let before = out.len();
        for (&index, &value) in bindings {
            if !out.contains(&index)
                && !locals[index as usize].is_mut
                && folds_to_constant(body, value, &out, Some(ctfe_eligible))
            {
                out.insert(index);
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// One call in a body: the callee, and the arguments that may carry a constant
/// into it — by value, to a parameter the callee never writes, keyed by
/// position. A written parameter is out because the readers here are
/// flow-insensitive: `fn f(mut n: i32) { n = g(); .. }` holds no argument.
type ArgSite = (FuncId, Vec<(u32, Operand)>);

/// The [`ArgSite`]s of every function, indexed by store position; empty for a
/// bodyless one and for one no entry reaches.
fn argument_sites(scans: &[BodyScan], live: &[bool]) -> Vec<Vec<ArgSite>> {
    scans
        .iter()
        .zip(live)
        .map(|(scan, &live)| {
            if !live {
                return Vec::new();
            }
            scan.calls
                .iter()
                .map(|(callee, args)| {
                    let callee_written = &scans[callee.index()].written;
                    let args = args
                        .iter()
                        .filter(|(pos, _)| !callee_written.contains(pos))
                        .copied()
                        .collect();
                    (*callee, args)
                })
                .collect()
        })
        .collect()
}

/// For each callee, the parameters *every* call site in the program fills with
/// a compile-time constant and the callee's own body never writes.
///
/// Whole-program rather than per-site: admission stays a property of the
/// callee, so a body taken on its folded cost is never spliced at a site that
/// would not fold it. A callee nothing calls is absent.
fn constant_params(
    project: &NirPackage,
    scans: &[BodyScan],
    sites: &[Vec<ArgSite>],
    exec: &Executor,
) -> IndexMap<FuncId, IndexSet<u32>> {
    let functions = &project.functions;
    let per_caller = exec.map_indices(functions.len(), |i| {
        let func = functions[i].borrow();
        let Some(body) = &func.body else {
            return Vec::new();
        };
        let const_locals = constant_locals(body, &scans[i]);
        sites[i]
            .iter()
            .map(|(callee, args)| {
                let here: IndexSet<u32> = args
                    .iter()
                    .filter(|&&(_, op)| is_constant_arg(body, op, &const_locals))
                    .map(|&(pos, _)| pos)
                    .collect();
                (*callee, here)
            })
            .collect()
    });
    let mut out: IndexMap<FuncId, IndexSet<u32>> = IndexMap::default();
    for (callee, here) in per_caller.into_iter().flatten() {
        match out.get_mut(&callee) {
            Some(prev) => prev.retain(|q| here.contains(q)),
            None => {
                out.insert(callee, here);
            }
        }
    }
    out.retain(|_, params| !params.is_empty());
    out
}

/// Per function, the parameters it never writes that some call site may still
/// hand a constant ([`Caller::may_turn_constant`]). A hold bets on a constant
/// arriving, and only these can.
///
/// Transitive: a caller's own parameter carries a constant on only once one
/// may reach it, so the sets grow from the literal arguments outward, and a
/// caller's sites are weighed again each time its set grows.
fn hopeful_params(
    project: &NirPackage,
    scans: &[BodyScan],
    bindings: &[IndexMap<u32, Operand>],
    sites: &[Vec<ArgSite>],
    opens: &[bool],
) -> Vec<IndexSet<u32>> {
    let n = project.functions.len();
    let funcs: Vec<_> = project.functions.iter().map(|f| f.borrow()).collect();
    let callers: Vec<Option<Caller<'_>>> = funcs
        .iter()
        .zip(scans)
        .zip(bindings)
        .map(|((func, scan), bindings)| {
            func.body.as_ref().map(|body| Caller {
                body,
                written: &scan.written,
                bindings,
                opens,
            })
        })
        .collect();
    let mut hopeful: Vec<IndexSet<u32>> = vec![IndexSet::default(); n];
    let mut queued = vec![true; n];
    let mut worklist: Vec<usize> = (0..n).collect();
    while let Some(c) = worklist.pop() {
        queued[c] = false;
        let Some(caller) = &callers[c] else {
            continue;
        };
        let own = hopeful[c].clone();
        let memo = RefCell::default();
        for (callee, args) in &sites[c] {
            let callee = callee.index();
            let mut grew = false;
            for &(pos, op) in args {
                if !hopeful[callee].contains(&pos) && caller.may_turn_constant(op, &own, &memo, 0) {
                    hopeful[callee].insert(pos);
                    grew = true;
                }
            }
            if grew && !queued[callee] {
                queued[callee] = true;
                worklist.push(callee);
            }
        }
    }
    hopeful
}

/// What [`Caller::may_turn_constant`] reads about the body holding a call site.
struct Caller<'a> {
    body: &'a Body,
    written: &'a IndexSet<u32>,
    /// The one value each unwritten, once-bound local holds.
    bindings: &'a IndexMap<u32, Operand>,
    /// Per function, whether a call to it may fold to its value: a splice or
    /// the compile-time engine reaches its body. `builtin::black_box(7)` and
    /// an `#[inline(never)]` call stay calls, and never turn constant.
    opens: &'a [bool],
}

/// How deep [`Caller::may_turn_constant`] follows an operand before it answers
/// yes, so a long chain of lets cannot take the recursion as deep as itself.
const MAY_TURN_CONSTANT_DEPTH: u32 = 16;

impl Caller<'_> {
    /// Whether a later round may still fold `op` to a constant, given the
    /// parameters of this body a constant may reach. Optimistic: only a value
    /// that no splice or fold can pin — another parameter, a loop-carried
    /// value, an indirect call, a write — answers no.
    ///
    /// `memo` holds each bound local's answer under this `hopeful`: a local
    /// read twice shares its binding, so the bindings form a DAG that an
    /// unmemoized walk covers exponentially.
    fn may_turn_constant(
        &self,
        op: Operand,
        hopeful: &IndexSet<u32>,
        memo: &RefCell<IndexMap<u32, bool>>,
        depth: u32,
    ) -> bool {
        if depth == MAY_TURN_CONSTANT_DEPTH {
            return true;
        }
        let next = |op: Operand| self.may_turn_constant(op, hopeful, memo, depth + 1);
        let local = |index: &u32| {
            if self.written.contains(index) {
                return false;
            }
            if hopeful.contains(index) {
                return true;
            }
            let Some(&value) = self.bindings.get(index) else {
                return false;
            };
            if let Some(&known) = memo.borrow().get(index) {
                return known;
            }
            let answer = next(value);
            memo.borrow_mut().insert(*index, answer);
            answer
        };
        let e = match op {
            Operand::Value(v) => {
                return match self.body.values.kind(v) {
                    ValueKind::Opaque(oid) => local(&self.body.values.promoted_opaque_local(*oid)),
                    ValueKind::LoopPhi { .. } => false,
                    _ => true,
                };
            }
            Operand::Expr(e) => e,
        };
        match &self.body.exprs[e].kind {
            ExprKind::Local { index, .. } => local(index),
            ExprKind::LabeledBlock { .. } => self
                .body
                .block_exits(e)
                .expect("a labeled block")
                .into_iter()
                .all(|v| v.is_none_or(next)),
            ExprKind::PackedArray(_)
            | ExprKind::EnumConstruct { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Switch { .. } => true,
            ExprKind::Unary { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::FieldAccess { expr, .. }
            | ExprKind::VariantTag { expr, .. }
            | ExprKind::VariantTest { expr, .. }
            | ExprKind::VariantPayload { expr, .. } => next(*expr),
            ExprKind::Binary { left, right, .. } => next(*left) && next(*right),
            ExprKind::Index { expr, index } => next(*expr) && next(*index),
            ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                elements.iter().all(|&el| next(el))
            }
            ExprKind::StructLiteral { fields, .. } => fields.iter().all(|f| next(f.value)),
            ExprKind::VariantConstruct { payload, .. } => next(*payload),
            ExprKind::Call { func_id, args, .. } => {
                self.opens[func_id.index()] && args.iter().all(|a| !a.is_mut && next(a.expr))
            }
            ExprKind::Dead
            | ExprKind::Assign { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. } => false,
        }
    }

    /// Whether the call `call_id` may still hand its callee a constant it
    /// lacks now at one of `numbers`, the parameters [`Verdict::awaits`] waits
    /// on: the argument may turn constant given `hopeful`, the caller's own
    /// parameters its sites may hand one, and cannot without them. A constant
    /// arriving later arrives that way. Waiting anywhere else only delays the
    /// splice: `String::len` waited at every site of a cbor serializer's loop,
    /// for 12% of its fuel.
    fn may_still_hand_constant(
        &self,
        call_id: ExprId,
        numbers: &IndexSet<u32>,
        hopeful: &IndexSet<u32>,
    ) -> bool {
        let ExprKind::Call { args, .. } = &self.body.exprs[call_id].kind else {
            unreachable!("a site is a call")
        };
        let given = |op: Operand, hopeful: &IndexSet<u32>| {
            self.may_turn_constant(op, hopeful, &RefCell::default(), 0)
        };
        numbers.iter().any(|&p| {
            let op = args[p as usize].expr;
            given(op, hopeful) && !given(op, &IndexSet::default())
        })
    }
}

/// The value each local holds where the body binds it once and never writes
/// it again.
fn single_bindings(scan: &BodyScan) -> IndexMap<u32, Operand> {
    let mut bound: IndexMap<u32, Option<Operand>> = IndexMap::default();
    for &(local_index, value) in &scan.lets {
        bound
            .entry(local_index)
            .and_modify(|v| *v = None)
            .or_insert(value);
    }
    bound
        .into_iter()
        .filter(|(idx, _)| !scan.written.contains(idx))
        .filter_map(|(idx, v)| v.map(|v| (idx, v)))
        .collect()
}

/// How much more a callee may cost where its splice pays back than anywhere
/// else: at a site inside a loop, whose call edge is paid on every iteration,
/// and at the callee's only site, where the body moves rather than being
/// copied. Only a callee reaching no safepoint qualifies inside a loop, so the
/// splice brings its body alone and none of the spills a safepoint costs the
/// loop ([`Reach::SoleOutsideLoops`] says what qualifies outside one, and
/// [`Reach::SoleClosure`] what qualifies in one anyway). At `-O2`
/// this admits up to 120, which reaches the stdlib's UTF-8 codec helpers and
/// the zlib match helpers that once carried an inline hint each. Priced with
/// what each splices, a tagged template's one-site `sql` driver is 105.
const PAYBACK_FACTOR: usize = 5;

/// One value for each [`Heat`] a profile sets on a call site.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct ByHeat<T> {
    pub cold: T,
    pub plain: T,
    pub hot: T,
}

impl<T> ByHeat<T> {
    fn at(&self, heat: Heat) -> &T {
        match heat {
            Heat::Cold => &self.cold,
            Heat::Plain => &self.plain,
            Heat::Hot => &self.hot,
        }
    }

    fn at_mut(&mut self, heat: Heat) -> &mut T {
        match heat {
            Heat::Cold => &mut self.cold,
            Heat::Plain => &mut self.plain,
            Heat::Hot => &mut self.hot,
        }
    }

    fn map<U>(&self, f: impl Fn(&T) -> U) -> ByHeat<U> {
        ByHeat {
            cold: f(&self.cold),
            plain: f(&self.plain),
            hot: f(&self.hot),
        }
    }
}

/// The inlining threshold at each heat of call site.
pub type Thresholds = ByHeat<usize>;

/// Which call sites splice a callee.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Reach {
    #[default]
    Nowhere,
    /// Only a site inside a loop, where it is the callee's only site: a
    /// callee under [`PAYBACK_FACTOR`] with more than one site.
    Loops,
    /// Only the one site the round began with: a callee under
    /// [`PAYBACK_FACTOR`] with one site, or one that [moves](Merges). A splice
    /// of its caller copies that site, and the copy is a second one.
    Sole,
    /// [`Reach::Sole`] for a loop-free callee reaching a safepoint, and only
    /// outside a loop: the call it replaces is a safepoint too, so the caller
    /// spills nothing it did not already, where a loop would reload its
    /// references on every iteration.
    SoleOutsideLoops,
    /// [`Reach::SoleOutsideLoops`] for a closure literal's `$call` body, which
    /// a loop takes as well: spliced, its environment is a literal SROA splits
    /// and its captures are loads LICM hoists. Admitting every such callee in a
    /// loop spliced the derived deserializers' `next_field` and measured slower.
    /// Not [`Reach::Sole`]: its plain site still leaves a call the engine may
    /// fold to it, which splicing the closure first keeps from folding.
    SoleClosure,
    Everywhere,
}

/// Where a call site sits, as far as the price it may pay goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Site {
    Plain,
    /// Inside a loop of the caller, or anywhere in a function only loops reach.
    Loop,
    /// In a cold run, or anywhere in a function only such sites
    /// reach: only `#[inline(always)]` and a splice within [`COLD_GROWTH`] of
    /// the call happen here, since anything else only bloats code that rarely
    /// runs.
    Cold(ColdBy),
    /// [`Site::Plain`] in an unlikely run, which the profile's hot regions do
    /// not raise: the branch into it is predicted not taken.
    UnlikelyPlain,
    /// [`Site::Loop`] in an unlikely run.
    UnlikelyLoop,
}

/// What made a [`Site::Cold`] cold.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ColdBy {
    /// The statement opening the cold run the site is in, which a marker's
    /// path passes through.
    Run(Span),
    /// Every path into the function passes a cold run.
    Callers,
}

impl Reach {
    /// Whether a site of `spots` admits a callee of this reach, as far as its
    /// loop depth decides.
    fn covers(self, spots: Spots) -> bool {
        match self {
            Reach::Everywhere | Reach::Sole | Reach::SoleClosure => spots.any(),
            Reach::SoleOutsideLoops => spots.outside_loops,
            Reach::Loops => spots.in_loop,
            Reach::Nowhere => false,
        }
    }
}

impl Site {
    fn entering_loop(self) -> Self {
        match self {
            Site::Cold(by) => Site::Cold(by),
            Site::Plain | Site::Loop => Site::Loop,
            Site::UnlikelyPlain | Site::UnlikelyLoop => Site::UnlikelyLoop,
        }
    }

    fn entering_unlikely(self) -> Self {
        match self {
            Site::Plain => Site::UnlikelyPlain,
            Site::Loop => Site::UnlikelyLoop,
            Site::Cold(_) | Site::UnlikelyPlain | Site::UnlikelyLoop => self,
        }
    }

    /// The site as admission reads it, whatever run it is in.
    fn admission(self) -> Self {
        match self {
            Site::UnlikelyPlain => Site::Plain,
            Site::UnlikelyLoop => Site::Loop,
            Site::Cold(_) | Site::Plain | Site::Loop => self,
        }
    }

    /// Whether a profile's hot region raises a call here to the hot threshold.
    fn heats(self) -> bool {
        matches!(self, Site::Plain | Site::Loop)
    }
}

/// `body`'s unlikely runs, which only lower a hot price: none where no site is
/// hot.
fn unlikely_runs(body: &Body, markers: MarkerBuiltins, heat_map: &HeatMap) -> RareRuns {
    if heat_map.any_hot() {
        RareRuns::of(body, markers, Rarity::Unlikely)
    } else {
        RareRuns::none(markers, Rarity::Unlikely)
    }
}

/// The runs of one caller's body that move its [`Site`]: cold and unlikely.
#[derive(Clone)]
struct SiteRuns([RareRuns; 2]);

impl SiteRuns {
    /// `body`'s runs, its cold ones `cold`.
    fn of(cold: RareRuns, body: &Body, markers: MarkerBuiltins, heat_map: &HeatMap) -> Self {
        Self([cold, unlikely_runs(body, markers, heat_map)])
    }

    /// Where `block` turns cold and unlikely.
    fn starts(&self, block: BlockId) -> [Option<usize>; 2] {
        self.0.each_ref().map(|runs| runs.start(block))
    }

    fn add_under(&mut self, body: &Body, e: ExprId) {
        for runs in &mut self.0 {
            runs.add_under(body, e);
        }
    }
}

/// Why a callee's [`Reach`] is what it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Basis {
    NoBody,
    /// The member a call cycle is cut at, which splicing around the cycle
    /// would expand without bound.
    CycleCut,
    /// `#[inline(never)]`.
    NeverHint,
    /// A CM binding, which stays a function of its own.
    CmBinding,
    /// It returns `!`: an error path, never hot.
    Diverges,
    /// `#[inline(always)]`.
    Forced,
    /// Its net price is under the threshold.
    Fits,
    /// The constants every caller passes fold it under the threshold.
    Folds,
    /// It moves into its one caller ([`Merges`]).
    Moved,
    /// It takes a callee that moves, and is priced with it next round.
    Merging,
    /// Its net price is over [`PAYBACK_FACTOR`] times the threshold.
    OverPayback,
    /// Under the payback bound, but it reaches a safepoint: one site outside a
    /// loop, where the body holds none, or nowhere.
    Safepoint {
        sole_and_loop_free: bool,
    },
    /// [`Basis::Safepoint`]'s one site for a closure literal's `$call` body,
    /// in a loop too.
    SoleClosure,
    /// Under the payback bound: its one site, or its sites in loops.
    Payback {
        sole: bool,
    },
}

impl Basis {
    fn reach(self) -> Reach {
        match self {
            Basis::NoBody
            | Basis::CycleCut
            | Basis::NeverHint
            | Basis::CmBinding
            | Basis::Diverges
            | Basis::Merging
            | Basis::OverPayback
            | Basis::Safepoint {
                sole_and_loop_free: false,
            } => Reach::Nowhere,
            Basis::Forced | Basis::Fits | Basis::Folds => Reach::Everywhere,
            Basis::Safepoint {
                sole_and_loop_free: true,
            } => Reach::SoleOutsideLoops,
            Basis::SoleClosure => Reach::SoleClosure,
            Basis::Moved | Basis::Payback { sole: true } => Reach::Sole,
            Basis::Payback { sole: false } => Reach::Loops,
        }
    }
}

/// Why a site declines a candidate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refusal {
    /// A cold site takes only an `#[inline(always)]` callee or one that
    /// [`fits_cold`](Candidates::fits_cold).
    Cold,
    /// The caller is CM binding glue.
    Glue,
    /// A callee admitted at its one site, and this site came with a splice.
    NotTheSoleSite,
    /// The compile-time engine may fold the call to its value first.
    LeftToEngine,
    /// A value copy, kept whole for copy elision until the loop converges.
    LeftToCopyElision,
    /// The callee waits for the constants a site may still hand it.
    AwaitingConstant,
    /// A callee admitted outside loops only, at a site in one.
    InLoop,
    /// A callee admitted in loops only, at a site outside them.
    OutsideLoop,
    /// A callee admitted only at sites of another [`Heat`].
    OtherHeat,
    /// A callee admitted in loops only, called from several sites of this one.
    SeveralLoopSites,
    /// The splice under way has spent what its re-scan may add.
    RescanSpent,
}

/// What the engine decides about one callee.
#[derive(Clone, Copy)]
struct Verdict {
    /// The hot price the verdict was reached on, or `None` for a callee turned
    /// down before it was priced at all.
    hot: Option<usize>,
    /// Why its call sites splice it where they do.
    basis: Basis,
    /// Keep it as a template: splice nothing *into* it.
    ///
    /// A body whose parameters, were they constant, delete a loop from it is
    /// worth more as something callers copy than as something callers call, and
    /// growing it past the budget is one-way. This is what an
    /// `#[inline(never)]` on each leaf otherwise applies by hand.
    hold: bool,
    /// Wait at a site whose numeric arguments may still turn constant: they
    /// halve the callee, and spliced into a caller that lacks them it can no
    /// longer fold on what that caller's own callers pass.
    awaits: bool,
}

impl Verdict {
    /// A verdict reached before any price was taken.
    fn unpriced(basis: Basis) -> Self {
        assert!(
            basis.reach() == Reach::Nowhere,
            "a callee splicing admits is priced"
        );
        Verdict {
            hot: None,
            basis,
            hold: false,
            awaits: false,
        }
    }

    fn reach(&self) -> Reach {
        self.basis.reach()
    }
}

/// Why this pass declines `func` outright, before any price is taken. The
/// `spliced` lookahead table reads it too, so the table cannot charge a caller
/// for a body that will stay a call.
fn splice_barred(
    func: &NirFunction,
    cycle_cuts: &IndexSet<FuncId>,
    type_table: &TypeTable,
) -> Option<Basis> {
    // A cut is barred ahead of the `#[inline(always)]` short-circuit in
    // `never_spliced`: splicing around a cycle only exposes the next call, so a
    // force would expand without bound over the fixed point (a compiler stack
    // overflow at higher iteration counts). Keyed on `FuncId`, the identity the
    // set is built on, so a cross-module cycle is not missed.
    if func.id.is_some_and(|id| cycle_cuts.contains(&id)) {
        return Some(Basis::CycleCut);
    }
    never_spliced(func, type_table)
}

/// Why this pass declines `func` whatever calls it. A call into such a
/// function stays a call, so it closes no cycle splicing could expand.
fn never_spliced(func: &NirFunction, type_table: &TypeTable) -> Option<Basis> {
    match func.inline_hint {
        InlineHint::Never => return Some(Basis::NeverHint),
        InlineHint::Always => return None,
        InlineHint::Auto | InlineHint::Hint => {}
    }
    // A CM binding is an ABI bridge between Wado GC types and CM linear memory,
    // and has to stay a function of its own unless synthesis forced it in.
    if func.is_cm_binding {
        return Some(Basis::CmBinding);
    }
    // A `!`-returning body is an error/abort path: never hot, nothing to gain.
    func.diverges(type_table).then_some(Basis::Diverges)
}

/// The threshold `func`'s own hint puts it under. An `#[inline]` hint raises it
/// 5x.
///
/// The threshold applies even at a single call site: if that site sits inside a
/// function itself duplicated at N sites, the large callee is copied N times
/// rather than shared. Bypassing it measured +87% (`pi_approx`) / +186% (zlib) at
/// `-Os` and regressed already at `-O1`.
fn effective_threshold(func: &NirFunction, inline_threshold: usize) -> usize {
    if func.inline_hint == InlineHint::Hint {
        inline_threshold * 5
    } else {
        inline_threshold
    }
}

/// Decide a callee's fate: whether to splice it, and whether to leave it
/// alone so it stays spliceable. Both answers come from here so they cannot
/// disagree about the budget or about which callees are eligible at all.
fn classify_callee(
    func: &NirFunction,
    const_view: Option<&ConstView<'_>>,
    cycle_cuts: &IndexSet<FuncId>,
    type_table: &TypeTable,
    inline_threshold: usize,
    cold: &RareRuns,
    foldable: &[bool],
    loopy: &[bool],
    safepoint_calls: &[CallSafepoint],
    written: &IndexSet<u32>,
    sites: usize,
    moved: bool,
    takes: bool,
    spliced: &[usize],
    hopeful: &IndexSet<u32>,
) -> Verdict {
    let Some(body) = &func.body else {
        return Verdict::unpriced(Basis::NoBody);
    };

    if let Some(basis) = splice_barred(func, cycle_cuts, type_table) {
        return Verdict::unpriced(basis);
    }
    if takes && func.inline_hint != InlineHint::Always {
        return Verdict::unpriced(Basis::Merging);
    }

    let plain = inline_cost(body, type_table, cold, spliced);
    // #[inline(always)] skips the remaining heuristic checks (but still requires
    // a body and passes `splice_barred`, both checked above)
    if func.inline_hint == InlineHint::Always {
        return Verdict {
            hot: Some(plain),
            basis: Basis::Forced,
            hold: false,
            awaits: false,
        };
    }

    let effective_threshold = effective_threshold(func, inline_threshold);
    let params = func.params().len();

    // `(halves, drops a loop)` for one reading of the body, both false unless
    // the folded body fits.
    let weigh = |view: &ConstView<'_>| {
        let folded = inline_cost_folded(body, type_table, cold, view, spliced);
        if net_cost(folded, params) > effective_threshold {
            return (false, false);
        }
        let walk = CostWalk::new(body, type_table, cold, Price::Hot).under(view);
        (folded * 2 <= plain, fold_drops_loop(body, view, &walk))
    };
    let weigh_on = |params: &IndexSet<u32>| {
        (!params.is_empty()).then(|| {
            weigh(&ConstView {
                params,
                foldable,
                loopy,
            })
        })
    };
    // `$template_segment` is the shape: a dispatch on its index, spliced into
    // `TemplateHole::lit` while `lit`'s own index is a parameter, priced `lit`
    // out of reaching the `String::format` site whose literal index folds it.
    let numbers = numeric_params(func, hopeful, type_table);
    let on_numbers = weigh_on(&numbers);
    let awaits = on_numbers.is_some_and(|(halves, _)| halves);

    if net_cost(plain, params) <= effective_threshold {
        return Verdict {
            hot: Some(plain),
            basis: Basis::Fits,
            hold: false,
            awaits,
        };
    }

    // Over budget as written, but the caller's constants may still fold it
    // under.
    //
    // `inline` reads the call sites, since splicing pays at the sites that
    // exist; the hold reads the body alone, since it protects an option whose
    // evidence has not arrived — a `field<T>` in a derived serializer is
    // admitted at plain=18 against a budget of 13, on a folded price the
    // reflection walk only produces rounds later.
    //
    // Only a deleted loop counts: a constant receiver halves almost any body,
    // and holding on that stopped `String::byte_at` reaching a
    // two-line `peek`. Measured slower and not worth retrying — holding what
    // the call sites already admit, holding every candidate, and splicing from
    // a frozen copy, which no other pass can reach and `sroa_param` invalidates.
    // Optimistic about the call sites, but only as far as they leave room: a
    // parameter no site can still hand a constant is a bet already lost, and
    // holding on it only defers the splices into this body to a second
    // convergence of the loop.
    let on_hopeful = if numbers.len() == hopeful.len() {
        on_numbers
    } else {
        weigh_on(hopeful)
    };
    let optimistic_loop = on_hopeful.is_some_and(|(_, drops_loop)| drops_loop);
    let folds = const_view.is_some_and(|view| {
        let (halves, drops_loop) = weigh(view);
        halves || drops_loop
    });
    let basis = if folds {
        Basis::Folds
    } else if moved {
        Basis::Moved
    } else if net_cost(plain, params) > effective_threshold * PAYBACK_FACTOR {
        Basis::OverPayback
    } else if has_safepoint(body, type_table, cold, safepoint_calls, written) {
        let sole_and_loop_free = sites == 1 && !arena_query::block_contains_loop(body, body.root());
        if sole_and_loop_free && func.is_closure_body() {
            Basis::SoleClosure
        } else {
            Basis::Safepoint { sole_and_loop_free }
        }
    } else {
        Basis::Payback { sole: sites == 1 }
    };
    Verdict {
        hot: Some(plain),
        basis,
        hold: optimistic_loop,
        awaits,
    }
}

/// A function's edges in the call graph [`recursive_functions`] reads: each
/// callee once, by store position; none for a bodyless function.
///
/// Every function's `FuncId` equals its store position in `project.functions`
/// (`FuncId == position`, asserted end-to-end at WIR build), and every call
/// site's stamped `func_id` resolves to that same position. So the call graph
/// is indexed directly by position: a node is a function, its edges are the
/// `func_id.index()` of each callee — no name-keyed identity table, and no
/// dedup that could collapse two distinct functions onto one node.
pub(super) fn body_callees(func: &NirFunction) -> Vec<usize> {
    let Some(body) = &func.body else {
        return Vec::new();
    };
    let mut callee_ids: IndexSet<usize> = IndexSet::default();
    collect_callees(body, &mut callee_ids);
    callee_ids.into_iter().collect()
}

/// Settle `cuts` to the functions splicing must leave alone so no call cycle
/// expands: a call into a cut member stays a call, so every cycle through one
/// is closed. Each cycle no cut closes yet loses its costliest member by
/// `price`, the one least worth splicing anyway, and the rest of the cycle
/// splices. A cut kept while its member is on a cycle is what bounds the
/// rounds: one that moved could splice what an earlier round left a call.
///
/// Barring every member instead left a cycle's hot entry a call: `core:json`'s
/// `deserialize_i32`, which re-reads a quoted number through `T::deserialize`.
fn cut_call_cycles(
    call_graph: &[Vec<usize>],
    cuts: &mut IndexSet<FuncId>,
    price: impl Fn(usize) -> usize,
) {
    let on_cycle = recursive_scc_members(call_graph);
    cuts.retain(|f| on_cycle[f.index()]);
    let mut cut = vec![false; call_graph.len()];
    for f in cuts.iter() {
        cut[f.index()] = true;
    }
    // Only an edge between two members of one cycle can close another, so each
    // round walks the cycles the previous one left open, never the whole graph.
    let mut open: Vec<Vec<usize>> = call_graph
        .iter()
        .enumerate()
        .map(|(f, callees)| {
            if !on_cycle[f] {
                return Vec::new();
            }
            callees.iter().copied().filter(|&c| on_cycle[c]).collect()
        })
        .collect();
    let mut prices: Vec<Option<usize>> = vec![None; call_graph.len()];
    loop {
        for callees in &mut open {
            callees.retain(|&c| !cut[c]);
        }
        let components = cycle_components(&open);
        let mut costliest: IndexMap<usize, (usize, usize)> = IndexMap::default();
        for (f, &component) in components.iter().enumerate() {
            let Some(component) = component else {
                open[f].clear();
                continue;
            };
            let p = *prices[f].get_or_insert_with(|| price(f));
            costliest
                .entry(component)
                .and_modify(|best| {
                    if p > best.1 {
                        *best = (f, p);
                    }
                })
                .or_insert((f, p));
        }
        if costliest.is_empty() {
            return;
        }
        for &(f, _) in costliest.values() {
            cut[f] = true;
            cuts.insert(FuncId::new(f));
        }
    }
}

/// The functions on a call cycle of `call_graph`, which holds each function's
/// callees by store position.
pub(super) fn recursive_functions(call_graph: &[Vec<usize>]) -> IndexSet<FuncId> {
    // A function is recursive iff it lies on a call cycle — i.e. it is a member
    // of a non-trivial strongly-connected component, or has a self-edge. One
    // iterative Tarjan pass computes every SCC in O(V + E), versus the old
    // per-function reachability DFS at O(V·(V + E)).
    let recursive_idx = recursive_scc_members(call_graph);
    (0..call_graph.len())
        .filter(|&i| recursive_idx[i])
        .map(FuncId::new)
        .collect()
}

/// One bool per node: `true` when the node lies on a call cycle (a
/// non-singleton SCC member, or a node with a self-edge).
pub(super) fn recursive_scc_members<E: AsRef<[usize]>>(call_graph: &[E]) -> Vec<bool> {
    cycle_components(call_graph)
        .into_iter()
        .map(|c| c.is_some())
        .collect()
}

/// Iterative Tarjan SCC. Per node, the component it shares a call cycle with,
/// or `None` for a node on no cycle.
fn cycle_components<E: AsRef<[usize]>>(call_graph: &[E]) -> Vec<Option<usize>> {
    let n = call_graph.len();
    const UNVISITED: usize = usize::MAX;
    let mut index_of = vec![UNVISITED; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut scc_stack: Vec<usize> = Vec::new();
    let mut component = vec![None; n];
    let mut next_index = 0usize;
    // Explicit DFS stack: (node, next child position).
    let mut work: Vec<(usize, usize)> = Vec::new();

    for start in 0..n {
        if index_of[start] != UNVISITED {
            continue;
        }
        work.push((start, 0));
        while let Some(&(v, ci)) = work.last() {
            if ci == 0 {
                index_of[v] = next_index;
                lowlink[v] = next_index;
                next_index += 1;
                scc_stack.push(v);
                on_stack[v] = true;
            }
            let callees = call_graph[v].as_ref();
            if ci < callees.len() {
                let w = callees[ci];
                work.last_mut().unwrap().1 += 1;
                if index_of[w] == UNVISITED {
                    work.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(index_of[w]);
                }
                continue;
            }
            // All of `v`'s children are done. If `v` roots an SCC, pop it.
            if lowlink[v] == index_of[v] {
                let mut size = 0usize;
                loop {
                    let w = scc_stack.pop().unwrap();
                    on_stack[w] = false;
                    component[w] = Some(v);
                    size += 1;
                    if w == v {
                        break;
                    }
                }
                // A singleton SCC is only recursive through a self-edge.
                if size == 1 && !callees.contains(&v) {
                    component[v] = None;
                }
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                lowlink[parent] = lowlink[parent].min(lowlink[v]);
            }
        }
    }
    component
}

/// The callee of every `Call` site under `node`, once per site.
fn for_each_call_site(body: &Body, node: NodeRef, mut f: impl FnMut(FuncId)) {
    body.for_each_node_under(node, |n| {
        if let NodeRef::Expr(id) = n
            && let ExprKind::Call { func_id, .. } = &body.exprs[id].kind
        {
            f(*func_id);
        }
    });
}

/// Collect the store position (`func_id.index()`) of every `Call` callee
/// reachable in `body` (order is irrelevant — the result is a set feeding the
/// recursion call graph). Each stamped `func_id` is total and resolves to a
/// position in `project.functions`, which is exactly the call-graph node index.
fn collect_callees(body: &Body, callees: &mut IndexSet<usize>) {
    for_each_call_site(body, NodeRef::Block(body.root()), |callee| {
        callees.insert(callee.index());
    });
}

/// How many call sites each callee has, counted with repetition and keyed by
/// store position. This is the multiplier on what one splice adds, so a callee
/// reached twice from one body counts twice — unlike [`collect_callees`], whose
/// answer is a set because the recursion graph only asks whether an edge exists.
/// A site in a function no entry reaches never runs, so it is not counted.
fn call_site_counts(sites: &[Vec<ArgSite>]) -> Vec<usize> {
    let mut counts = vec![0usize; sites.len()];
    for (callee, _) in sites.iter().flatten() {
        counts[callee.index()] += 1;
    }
    counts
}

/// The functions some cold site calls, indexed by store position: the ones a
/// [`Site::Cold`] admission asks whether they fit it.
fn called_cold(scans: &[BodyScan], live: &[bool], cold: &[bool]) -> Vec<bool> {
    let mut called = vec![false; scans.len()];
    for (caller, scan) in scans.iter().enumerate() {
        if !live[caller] {
            continue;
        }
        if cold[caller] {
            for (callee, _) in &scan.calls {
                called[callee.index()] = true;
            }
        } else {
            for callee in &scan.cold_callees {
                called[callee.index()] = true;
            }
        }
    }
    called
}

/// The candidates some site this round visits may admit, read off the sites'
/// shapes: a warm site whose loop depth and heat the candidate's [`Reach`]
/// covers, and a cold site taking an `#[inline(always)]` callee or one that
/// fits it.
/// A refusal that turns on the splice under way (a copied site, glue, a spent
/// re-scan, a call left to the engine) is read as admitting, so a doubt leaves
/// the candidate where its hot sites wait for it.
fn movable(
    scans: &[BodyScan],
    visited: impl Fn(usize) -> bool,
    cold_functions: &[bool],
    looped: &[bool],
    candidates: &IndexMap<FuncId, NirFunction>,
    reach: &IndexMap<FuncId, ByHeat<Reach>>,
    fits_cold: &IndexSet<FuncId>,
) -> IndexSet<FuncId> {
    let takes_cold = |callee: &FuncId| {
        candidates
            .get(callee)
            .is_some_and(|f| fits_cold.contains(callee) || f.inline_hint == InlineHint::Always)
    };
    let mut movable = IndexSet::default();
    for (caller, scan) in scans.iter().enumerate() {
        if !visited(caller) {
            continue;
        }
        if cold_functions[caller] {
            movable.extend(
                scan.calls
                    .iter()
                    .map(|(callee, _)| *callee)
                    .filter(takes_cold),
            );
            continue;
        }
        movable.extend(scan.cold_callees.iter().copied().filter(takes_cold));
        // A caller only loops reach is a loop around every site in it.
        let placed = |spots: Spots| {
            if looped[caller] {
                Spots {
                    in_loop: spots.any(),
                    outside_loops: false,
                }
            } else {
                spots
            }
        };
        for (callee, at) in &scan.warm_sites {
            let Some(reach) = reach.get(callee) else {
                continue;
            };
            // A hot site prices plain where its caller is movable itself.
            let admits = |site: Heat, priced: Heat| reach.at(priced).covers(placed(*at.at(site)));
            if admits(Heat::Cold, Heat::Cold)
                || admits(Heat::Plain, Heat::Plain)
                || admits(Heat::Hot, Heat::Hot)
                || admits(Heat::Hot, Heat::Plain)
            {
                movable.insert(*callee);
            }
        }
    }
    movable
}

/// A callee the heuristic admitted, priced for the budget.
struct Candidate {
    id: FuncId,
    name: String,
    /// What running one copy costs — the price the threshold judged.
    hot: usize,
    /// What holding one copy costs. Above `hot` exactly when the body keeps a
    /// cold path the threshold discounted.
    size: usize,
    sites: usize,
    /// `#[inline(always)]`: a directive, so it is charged but never declined.
    forced: bool,
}

/// A callee the budget turned down, for the post-loop report.
pub(super) struct Declined {
    name: String,
    hot: usize,
    size: usize,
    sites: usize,
}

/// How far the inliner may push the package past the size it entered the
/// optimizer loop at.
///
/// The threshold decides whether one copy is worth making; this decides how many
/// copies the package can afford. One number cannot do both jobs, and a
/// threshold asked to do both ends up tuned to sit just under whichever
/// program's cliff was last measured.
#[derive(Default)]
pub(super) struct InlineBudget {
    /// Percent of the baseline the inliner may add on top of it, or `None` for
    /// a level that does not bound it.
    growth: Option<u32>,
    /// Unit size the first round saw. Anchoring here rather than on the current
    /// size is what makes the budget finite: the loop runs many rounds, and a
    /// cap re-read from a grown unit would ratchet.
    baseline: Option<usize>,
    /// Keyed by callee, so a candidate turned down in several rounds is reported
    /// once, at its latest price. By `FuncId` rather than by name: two
    /// same-named callees in different modules are two candidates, not one.
    declined: IndexMap<FuncId, Declined>,
}

/// The callees [`Verdict::hold`] keeps un-spliced-into, carried across rounds.
///
/// A hold bets on constants a later round brings. A loop that converged with
/// the hold still in place brings none, so [`Self::release`] settles the bet
/// and lets the function receive inlining like any other.
///
/// A call the compile-time engine may still fold to its value is the same bet,
/// placed on one call rather than a whole function: `deferred` holds the
/// callers that left one in place, and the release splices what survived.
#[derive(Default)]
pub(super) struct InlineHolds {
    held: IndexSet<FuncId>,
    deferred: IndexSet<FuncId>,
    released: bool,
}

impl InlineHolds {
    /// Record this round's verdict on `id`. A held function is skipped as a
    /// caller but still marked seen, so a hold that lapses on its own — a
    /// callee's price moved without touching this function's revision — has to
    /// re-dirty it, or it would receive nothing to the end of the loop.
    fn settle(&mut self, id: FuncId, hold: bool, gate: &mut FunctionGate) {
        if hold && !self.released {
            self.held.insert(id);
        } else if self.held.swap_remove(&id) {
            gate.mark_changed(id);
        }
    }

    /// Release every hold, marking those functions for another round. The
    /// drain and the [`Self::settle`] guard leave the set empty for good, so
    /// the call after the reopened run converges is the loop's exit.
    pub(super) fn release(&mut self, gate: &mut FunctionGate) -> bool {
        if self.held.is_empty() && self.deferred.is_empty() {
            return false;
        }
        self.released = true;
        for id in self.held.drain(..).chain(self.deferred.drain(..)) {
            gate.mark_changed(id);
        }
        true
    }

    /// Record whether this round's visit to `caller` left a call to the
    /// compile-time engine.
    fn settle_deferral(&mut self, caller: FuncId, deferred: bool) {
        // A deferral after the release would reopen the loop on every
        // convergence.
        assert!(
            !(deferred && self.released),
            "a released loop defers no call"
        );
        if deferred {
            self.deferred.insert(caller);
        } else {
            self.deferred.swap_remove(&caller);
        }
    }

    /// What a run stopped before the release leaves un-spliced, which nothing
    /// downstream would say.
    pub(super) fn unreleased(&self) -> Option<String> {
        match (self.held.len(), self.deferred.len()) {
            (0, 0) => None,
            (held, deferred) => Some(format!(
                "{held} function(s) still held and {deferred} caller(s) still deferring \
                 a call to the engine"
            )),
        }
    }
}

/// Below this the budget does not apply. A small package has no cliff to fall
/// off — the absolute growth is bounded by how little there is to copy — and a
/// percentage of a small baseline is too tight to inline anything at all.
const BUDGET_MIN_UNIT: usize = 4_000;

impl InlineBudget {
    pub(super) fn new(growth: Option<u32>) -> Self {
        Self {
            growth,
            ..Default::default()
        }
    }

    /// Whether the budget reads a round's prices: a cap to spend them against,
    /// or the `opt_loop` trace that reports them. Taking them walks every body
    /// in the unit, so the default — no cap, no trace — should not pay for it.
    pub(super) fn prices_read(&self) -> bool {
        self.growth.is_some() || trace::enabled("opt_loop")
    }

    /// What the inliner may still add, given the unit's size right now. Read
    /// from the live size rather than accumulated per round, so a round that
    /// over-estimated its growth — or a later pass that folded some away — hands
    /// the difference back instead of losing it.
    fn headroom(&mut self, unit_size: usize) -> Option<usize> {
        let growth = self.growth? as usize;
        let baseline = *self.baseline.get_or_insert(unit_size);
        if baseline < BUDGET_MIN_UNIT {
            return None;
        }
        Some((baseline + baseline * growth / 100).saturating_sub(unit_size))
    }

    /// Spend this round's headroom over `priced` and return the candidates it
    /// could not cover.
    ///
    /// Cheapest body first: with no profile to say which callee is hot, the
    /// ranking that is defensible is the one that buys the most inlining per
    /// unit of budget. A single-site candidate costs nothing (its body goes with
    /// the site), so it is never what runs the budget out.
    fn select(&mut self, priced: &mut [Candidate], unit_size: usize) -> IndexSet<FuncId> {
        let mut over = IndexSet::default();
        let Some(headroom) = self.headroom(unit_size) else {
            return over;
        };
        priced.sort_by_key(|c| c.size);
        let mut spent = 0usize;
        for c in priced {
            let growth = splice_growth(c.size, c.sites);
            if c.forced || spent + growth <= headroom {
                spent += growth;
                continue;
            }
            over.insert(c.id);
            self.declined.insert(
                c.id,
                Declined {
                    name: c.name.clone(),
                    hot: c.hot,
                    size: c.size,
                    sites: c.sites,
                },
            );
        }
        over
    }

    /// What the budget turned down over the whole run, largest first. Both
    /// prices are named: a `hot` far under `size` is a callee the threshold
    /// admitted on a cold-discounted price and the budget then had to pay for
    /// in full.
    pub(super) fn report(&self) -> Option<String> {
        let (growth, baseline) = (self.growth?, self.baseline?);
        let largest = self.declined.values().max_by_key(|d| d.size * d.sites)?;
        Some(format!(
            "inline: the {}% growth budget over {} declined {} candidate(s); largest `{}` (hot {}, size {} x {} sites)",
            growth,
            baseline,
            self.declined.len(),
            largest.name,
            largest.hot,
            largest.size,
            largest.sites,
        ))
    }
}

/// What splicing one callee everywhere adds to the unit: a copy per call site,
/// less the body itself, which goes with the last site that called it.
fn splice_growth(size: usize, sites: usize) -> usize {
    size * sites.saturating_sub(1)
}

/// The callees this round splices, and what the re-scan of one splice may still
/// add to it.
#[derive(Clone, Copy)]
struct Candidates<'a> {
    bodies: &'a IndexMap<FuncId, NirFunction>,
    /// Which sites of each heat splice each candidate.
    reach: &'a IndexMap<FuncId, ByHeat<Reach>>,
    heat_map: &'a HeatMap,
    /// Per candidate, the call sites a splice of it brings, its own splices'
    /// included: what a loop holding a site of it holds once the round ends.
    carried: &'a IndexMap<FuncId, IndexMap<FuncId, usize>>,
    /// Each candidate's written price at a site of each heat, net of the call
    /// site it replaces.
    net_price: &'a IndexMap<FuncId, ByHeat<Option<usize>>>,
    /// The candidates a cold site calls that are within [`COLD_GROWTH`] of the
    /// call they replace, which [`Site::Cold`] admits.
    fits_cold: &'a IndexSet<FuncId>,
    /// Per function, whether the compile-time engine may replace a call to it
    /// given constant arguments by its value ([`is_ctfe_eligible`]). Wider than
    /// [`ConstView`]'s `foldable`, which prices only a fold `mod_ref` proves
    /// pure: the engine runs a body and refuses on what it meets, so it folds
    /// callees that summary does not clear (`ctfe_bit_count.wado`'s integer
    /// formatting), and a wait on one that does not fold costs only the wait.
    ctfe_eligible: &'a [bool],
    /// Whether a call the engine may fold is still left to it: until the loop
    /// first converges ([`InlineHolds::release`]).
    fold_pending: bool,
    /// Per function, whether it is a `$value_copy$T` helper.
    value_copies: &'a [bool],
    /// Per function, whether it [moves](Merges) into its one caller.
    moved: &'a [bool],
    /// The candidates [`Verdict::awaits`] keeps waiting, each with the numeric
    /// parameters it waits on.
    awaiting: &'a IndexMap<FuncId, IndexSet<u32>>,
    /// [`Caller::opens`].
    opens: &'a [bool],
    /// Per function, [`BodyScan::spins`].
    spins: &'a [bool],
    /// What one hot splice may cost.
    hot_threshold: usize,
    /// What the re-scan of a splice may add, by the heat of the site that
    /// started it: a hot site's own callee may spend a plain cap by itself.
    rescan_cap: ByHeat<usize>,
    /// What the re-scan under way may still splice, or `None` outside one.
    rescan_left: Option<&'a Cell<usize>>,
}

impl<'a> Candidates<'a> {
    /// Spend `id`'s price at a site of `heat` from the re-scan under way, if
    /// there is one and it can pay.
    fn charge(&self, id: FuncId, heat: Heat) -> bool {
        let Some(left) = self.rescan_left else {
            return true;
        };
        let price = self.net_price[&id]
            .at(heat)
            .expect("a candidate is priced at every heat");
        if price > left.get() {
            return false;
        }
        left.set(left.get() - price);
        true
    }

    /// Inside a fresh splice: charged to the re-scan under way, or to `left`
    /// when this splice starts one.
    fn rescanning<'b>(self, left: &'b Cell<usize>) -> Candidates<'b>
    where
        'a: 'b,
    {
        Candidates {
            rescan_left: Some(self.rescan_left.unwrap_or(left)),
            ..self
        }
    }
}

/// Inline eligible functions at their call sites, recording the round in the
/// package's [`InlineLog`] where it keeps one.
///
/// `thresholds` bounds the price of a callee a call site splices, by the heat
/// a profile set on the site.
pub fn inline_functions(
    project: &mut NirPackage,
    thresholds: Thresholds,
    budget: &mut InlineBudget,
    holds: &mut InlineHolds,
    gate: &mut FunctionGate,
    descriptor_cache: &mut DescriptorCache,
    mod_ref: &mut SummaryCache,
    scans: &mut InlineScans,
    reachability: &mut ReachabilityCache,
) -> bool {
    let mut log = project.inline_log.take();
    let mut round = log.as_ref().map(|_| Round {
        threshold: thresholds.plain,
        ..Round::default()
    });
    let changed = inline_round(
        project,
        thresholds,
        budget,
        holds,
        gate,
        descriptor_cache,
        mod_ref,
        scans,
        reachability,
        log.as_ref().zip(round.as_mut()),
    );
    if let (Some(log), Some(round)) = (log.as_mut(), round) {
        log.push(round);
    }
    project.inline_log = log;
    changed
}

fn inline_round(
    project: &mut NirPackage,
    thresholds: Thresholds,
    budget: &mut InlineBudget,
    holds: &mut InlineHolds,
    gate: &mut FunctionGate,
    descriptor_cache: &mut DescriptorCache,
    mod_ref: &mut SummaryCache,
    scans: &mut InlineScans,
    reachability: &mut ReachabilityCache,
    mut record: Option<(&InlineLog, &mut Round)>,
) -> bool {
    // Function DCE runs outside the loop, so a branch pruned inside it leaves
    // functions only that branch called. Their sites would price a callee as
    // called more often than it is, which declines a splice the live program
    // would take.
    let ReachableFunctions {
        all,
        entries,
        implicit,
    } = reachable_function_positions(project, descriptor_cache, reachability, gate.exec(), []);
    let live: Vec<bool> = (0..project.functions.len())
        .map(|pos| all.contains(&pos))
        .collect();
    // Callee identity by `func_id` (descriptor table built once from the records,
    // borrow-safe), so a call site is recognized by its stamped id rather than the
    // call node's `FunctionRef`. Indexed by `func_id.index()` (== store position).
    let descriptors = descriptor_cache.descriptors(project);
    let markers = MarkerBuiltins::of(project);
    let InlineScans {
        bodies,
        read,
        cycle_cuts,
    } = scans;
    let inline_threshold = thresholds.plain;
    let heat_map = &project.heat_map;
    let scans = {
        let type_table = &*project.type_table.borrow();
        let structs = StructDecls::new(&project.structs);
        bodies.refresh(project, gate.exec(), |f| {
            scan_body(f, markers, heat_map, &structs, type_table)
        })
    };
    let sites = argument_sites(scans, &live);
    // Taken every round, unlike the prices below: a callee's only site is one
    // where its splice pays back.
    let call_sites = call_site_counts(&sites);
    let cold_functions =
        unreached_through(project, &entries, |caller| scans[caller].warm_sites.keys());
    // A function only loops reach runs once per iteration of one, so each of
    // its sites pays its call edge on every iteration, as a site in a loop does.
    // An implicit entry with calls of its own is judged by them: the runs no
    // call names are no evidence that it runs outside a loop.
    let unlooped_entries: IndexSet<usize> = entries
        .iter()
        .copied()
        .filter(|&pos| call_sites[pos] == 0 || !implicit.contains(&pos))
        .collect();
    let looped = unreached_through(project, &unlooped_entries, |caller| {
        &scans[caller].unlooped_callees
    });
    let mut merges = Merges::of(
        scans,
        &live,
        &cold_functions,
        &call_sites,
        |caller, callee| {
            let callee = project.functions[callee.index()].borrow();
            callee.body.is_some()
                && never_spliced(&callee, &project.type_table.borrow()).is_none()
                && !project.functions[caller].borrow().is_abi_bridge()
        },
    );
    let called_cold = called_cold(scans, &live, &cold_functions);
    let mut called_at = vec![ByHeat::<bool>::default(); scans.len()];
    for (caller, scan) in scans.iter().enumerate() {
        if live[caller] && !cold_functions[caller] {
            for (callee, spots) in &scan.warm_sites {
                for heat in [Heat::Cold, Heat::Hot] {
                    if spots.at(heat).any() {
                        *called_at[callee.index()].at_mut(heat) = true;
                    }
                }
            }
        }
    }
    let never: Vec<bool> = {
        let type_table = project.type_table.borrow();
        project
            .functions
            .iter()
            .map(|f| {
                let f = f.borrow();
                f.body.is_some() && never_spliced(&f, &type_table).is_some()
            })
            .collect()
    };
    // A call into a never-spliced function stays a call, so an edge into one
    // closes no cycle splicing could expand: a failed check's `!` panic path
    // that reaches the checked function again must not bar it.
    let call_graph: Vec<Vec<usize>> = scans
        .iter()
        .map(|s| {
            s.calls
                .iter()
                .map(|(c, _)| c.index())
                .filter(|&c| !never[c])
                .collect()
        })
        .collect();

    // Collect inline candidates from all modules, keyed by `FuncId` (the
    // function's store position). A call site resolves its candidate by its
    // stamped `func_id` directly, so the key is the exact callee identity — no
    // `(module, name)` lookup, no entry-point fallback, no collision between two
    // functions that happen to share a name.
    let mut inline_candidates: IndexMap<FuncId, NirFunction> = IndexMap::default();
    let mut reach: IndexMap<FuncId, ByHeat<Reach>> = IndexMap::default();
    let mut net_price: IndexMap<FuncId, ByHeat<Option<usize>>> = IndexMap::default();
    let mut fits_cold: IndexSet<FuncId> = IndexSet::default();
    let mut awaiting: IndexMap<FuncId, IndexSet<u32>> = IndexMap::default();

    // Also collect function_strings for each candidate (to update caller's
    // strings after inlining). `function_strings` is keyed by `(module, name)`;
    // map each candidate's strings onto its `FuncId` here.
    let mut candidate_strings: IndexMap<FuncId, Vec<String>> = IndexMap::default();

    // Inputs for the folded-cost second chance: which parameters arrive
    // constant everywhere, which callees the compile-time engine runs on
    // constant arguments, and which of those spin a loop while doing it.
    let const_params = constant_params(project, scans, &sites, gate.exec());
    let safepoint_calls = safepoint_calls(project, descriptors);
    let fn_effects = mod_ref.summaries(project, gate.exec()).effects;
    let ctfe_eligible: Vec<bool> = project
        .functions
        .iter()
        .map(|f| is_ctfe_eligible(&f.borrow()))
        .collect();
    let foldable: Vec<bool> = ctfe_eligible
        .iter()
        .zip(&fn_effects)
        .map(|(&eligible, e)| eligible && e.is_pure())
        .collect();
    let value_copies = project.value_copy_functions();
    let loopy: Vec<bool> = scans.iter().map(|s| s.loopy).collect();
    let spins: Vec<bool> = scans.iter().map(|s| s.spins).collect();

    // What the unit holds right now, and what each admitted candidate would add
    // to it. `Candidate::forced` marks the ones the budget may not turn down.
    // Both prices cost a walk over the whole unit per round and no level sets a
    // growth cap, so they are taken only where something reads them.
    let pricing = budget.prices_read() || record.is_some();
    let opens: Vec<bool> = project
        .functions
        .iter()
        .zip(&never)
        .zip(&ctfe_eligible)
        .map(|((f, &never), &eligible)| f.borrow().body.is_some() && (!never || eligible))
        .collect();
    let bindings = gate.exec().map(scans, single_bindings);
    let hopeful_params = hopeful_params(project, scans, &bindings, &sites, &opens);
    let mut unit_size = 0usize;
    let mut priced: Vec<Candidate> = Vec::new();

    let types = project.type_table.borrow();
    // What a call to each function costs a caller that splices it, for
    // `CostWalk::splicing`. Every price here is read as written, with calls
    // charged as ABI edges, so the table is one level of lookahead and cannot
    // recurse. It keeps `0` for a function this pass leaves alone, reading
    // `splice_barred` / `effective_threshold` so it agrees with
    // `classify_callee` on which those are, and for one whose loops run
    // [fixed counts](bounds::loops_run_fixed_counts), charged as the call it
    // is when a constant argument fixes them.
    //
    // The two disagree on one shape: this admission test reads the gross price,
    // while `classify_callee` reads the price this table produces, so a driver
    // that its own callees push over the threshold is declined there and
    // charged to its callers here. Closing that takes a second lookahead level.
    //
    // Every callee is priced this way, so a wrapper reads as the bodies it
    // splices: priced as calls, `CpuBackend::held` spliced its two callees' 55
    // into each of 400 sites of a Loam program. The thresholds are calibrated on
    // these prices, not on as-written ones.
    let exec = gate.exec().clone();
    let type_table: &TypeTable = &types;
    let functions = &project.functions;
    let no_cold_runs = RareRuns::none(markers, Rarity::Cold);
    let cold_runs: Vec<RareRuns> = exec.map_indices(functions.len(), |i| {
        let func = functions[i].borrow();
        func.body.as_ref().map_or_else(
            || RareRuns::none(markers, Rarity::Cold),
            |b| RareRuns::of(b, markers, Rarity::Cold),
        )
    });
    let as_written = |i: usize| {
        let func = functions[i].borrow();
        func.body
            .as_ref()
            .map_or(0, |b| inline_cost(b, type_table, &cold_runs[i], &[]))
    };
    // A cut bars its member from moving too, so a merge is cut at the caller,
    // which is the function left once it is made.
    cut_call_cycles(&call_graph, cycle_cuts, |i| match merges.takes[i] {
        _ if merges.moved[i] => 0,
        Some(callee) => as_written(i) + as_written(callee.index()),
        None => as_written(i),
    });
    let cycle_cuts: &IndexSet<FuncId> = cycle_cuts;
    merges.drop_cut(cycle_cuts);
    let merges = merges;
    let spliced: Vec<usize> = exec.map_indices(functions.len(), |i| {
        let func = functions[i].borrow();
        let Some(body) = func.body.as_ref() else {
            return 0;
        };
        if splice_barred(&func, cycle_cuts, type_table).is_some() || merges.takes[i].is_some() {
            return 0;
        }
        let gross = inline_cost(body, type_table, &cold_runs[i], &[]);
        let admitted = func.inline_hint == InlineHint::Always
            || (net_cost(gross, func.params().len())
                <= effective_threshold(&func, inline_threshold)
                && !bounds::loops_run_fixed_counts(body, type_table));
        if admitted { gross } else { 0 }
    });
    let logging: Option<&InlineLog> = record.as_ref().map(|(log, _)| *log);
    // A callee a named caller calls is logged under its own name too: a call
    // turned down before any site saw it leaves no site entry.
    let called_by_named: Vec<bool> = logging.map_or_else(Vec::new, |log| {
        let mut called = vec![false; functions.len()];
        for (caller, scan) in scans.iter().enumerate() {
            if live[caller] && log.wants(&functions[caller].borrow().name) {
                for (callee, _) in &scan.calls {
                    called[callee.index()] = true;
                }
            }
        }
        called
    });
    let classified = exec.map_indices(functions.len(), |i| {
        let func = functions[i].borrow();
        let runs = &cold_runs[i];
        let size = match func.body.as_ref() {
            Some(b) if pricing => inline_size(b, type_table, runs),
            _ => 0,
        };
        let view = func
            .id
            .and_then(|id| const_params.get(&id))
            .map(|params| ConstView {
                params,
                foldable: &foldable,
                loopy: &loopy,
            });
        // Each heat prices the callee at its own threshold. A hot site weighs
        // the cold code too: the plain price leaves it out, but a splice copies
        // it, and at the hot threshold that let a deserializer grow 42-fold.
        let classify = |heat: Heat| {
            classify_callee(
                &func,
                view.as_ref(),
                cycle_cuts,
                type_table,
                *thresholds.at(heat),
                match heat {
                    Heat::Hot => &no_cold_runs,
                    Heat::Cold | Heat::Plain => runs,
                },
                &foldable,
                &loopy,
                &safepoint_calls,
                &scans[i].written,
                call_sites[i],
                merges.moved[i],
                merges.takes[i].is_some(),
                &spliced,
                &hopeful_params[i],
            )
        };
        let verdict = classify(Heat::Plain);
        let verdict_at = |heat: Heat| {
            if !*called_at[i].at(heat) {
                return verdict;
            }
            classify(heat)
        };
        let verdicts = ByHeat {
            cold: verdict_at(Heat::Cold),
            plain: verdict,
            hot: verdict_at(Heat::Hot),
        };
        let reaches = verdicts.map(Verdict::reach);
        let reached = [reaches.cold, reaches.plain, reaches.hot]
            .iter()
            .any(|&r| r != Reach::Nowhere);
        let candidate = reached.then(|| {
            let body = func.body.as_ref().expect("a candidate has a body");
            let hot = verdict.hot.expect("a candidate is priced");
            let cold_net = called_cold[i].then(|| {
                let written = if pricing {
                    size
                } else {
                    inline_size(body, type_table, runs)
                };
                (
                    net_cost(written, func.params().len()),
                    scans[i].calls.is_empty() && !scans[i].calls_out,
                )
            });
            // What a site of each heat copies, which a re-scan charges.
            let nets = verdicts.map(|v| v.hot.map(|hot| net_cost(hot, func.params().len())));
            (hot, nets, cold_net, func.clone())
        });
        // A function nothing calls has nothing decided about it.
        let logged = logging
            .is_some_and(|log| call_sites[i] > 0 && (called_by_named[i] || log.wants(&func.name)));
        let entry = logged.then(|| CalleeEntry {
            name: func.name.clone(),
            module: func.module_source.clone(),
            hot: verdicts.map(|v| v.hot),
            size: func.body.as_ref().map(|_| size),
            params: func.signature.as_ref().map(|s| s.params.len()),
            sites: call_sites[i],
            basis: verdicts.map(|v| v.basis),
            over_budget: false,
        });
        (func.id, size, verdict, reaches, candidate, entry)
    });
    let mut callee_entries: Vec<(Option<FuncId>, CalleeEntry)> = Vec::new();
    for (id, size, verdict, reaches, candidate, entry) in classified {
        unit_size += size;
        if let Some(id) = id {
            holds.settle(id, verdict.hold, gate);
        }
        if let Some(entry) = entry {
            callee_entries.push((id, entry));
        }
        let Some((hot, nets, cold_net, func)) = candidate else {
            continue;
        };
        let id = id.expect("func_id assigned at lower");
        reach.insert(id, reaches);
        let string_key = (func.module_source.clone(), func.name.clone());
        // Get the strings used by this function
        if let Some(strings) = project.function_strings.get(&string_key) {
            candidate_strings.insert(id, strings.clone());
        }
        if pricing {
            priced.push(Candidate {
                id,
                name: func.name.clone(),
                hot,
                size,
                sites: call_sites[id.index()],
                forced: func.inline_hint == InlineHint::Always,
            });
        }
        net_price.insert(id, nets);
        if cold_net.is_some_and(|(net, leaf)| net == 0 || (leaf && net <= COLD_GROWTH)) {
            fits_cold.insert(id);
        }
        // Splicing a callee no bigger than its call only makes room in its
        // caller.
        if verdict.awaits && cold_net.is_none_or(|(net, _)| net != 0) {
            awaiting.insert(
                id,
                numeric_params(&func, &hopeful_params[id.index()], type_table),
            );
        }
        inline_candidates.insert(id, func);
    }
    drop(types);

    let over_budget = budget.select(&mut priced, unit_size);
    for id in &over_budget {
        inline_candidates.shift_remove(id);
        candidate_strings.shift_remove(id);
        reach.shift_remove(id);
        net_price.shift_remove(id);
        fits_cold.shift_remove(id);
    }
    if let Some((log, round)) = record.as_mut() {
        round.unit_size = Some(unit_size);
        round.held = holds
            .held
            .iter()
            .map(|id| {
                let func = project.functions[id.index()].borrow();
                (func.name.clone(), func.module_source.clone())
            })
            .filter(|(name, _)| log.wants(name))
            .collect();
        round.callees = callee_entries
            .into_iter()
            .map(|(id, entry)| CalleeEntry {
                over_budget: id.is_some_and(|id| over_budget.contains(&id)),
                ..entry
            })
            .collect();
    }

    compiler_trace!(
        "opt_loop",
        "inline: threshold={} candidates={} (unit {}, {} over budget)",
        inline_threshold,
        inline_candidates.len(),
        unit_size,
        over_budget.len()
    );

    if inline_candidates.is_empty() {
        return false;
    }

    let inline_type_table = project.type_table.borrow();
    let type_table: &TypeTable = &inline_type_table;
    let carried = carried_calls(&inline_candidates, scans);
    let functions = &project.functions;
    let held = &holds.held;
    // Only a hot price reads it, and a profile with no hot region sets none.
    let movable = if heat_map.any_hot() {
        movable(
            scans,
            |caller| live[caller] && !held.contains(&FuncId::new(caller)),
            &cold_functions,
            &looped,
            &inline_candidates,
            &reach,
            &fits_cold,
        )
    } else {
        IndexSet::default()
    };
    let fold_pending = !holds.released;
    let deferrals: Mutex<Vec<(FuncId, bool)>> = Mutex::new(Vec::new());
    let site_decisions: Mutex<Vec<(FuncId, Vec<SiteEntry>)>> = Mutex::new(Vec::new());

    let now: Vec<SweepRead> = (0..functions.len())
        .map(|i| {
            let id = FuncId::new(i);
            SweepRead {
                reach: reach.get(&id).copied().unwrap_or_default(),
                fits_cold: fits_cold.contains(&id),
                entry: if cold_functions[i] {
                    Site::Cold(ColdBy::Callers)
                } else if looped[i] {
                    Site::Loop
                } else {
                    Site::Plain
                },
            }
        })
        .collect();
    revisit_moved_reads(read, &now, scans, gate);
    *read = now;
    let read = &*read;

    // Inline at call sites. A caller splices copies of the candidates, so no
    // visit reads what another writes. Answers whether the visit left a call to
    // the engine, and what it spliced.
    let inline_into = |fid: FuncId| -> (bool, Option<Vec<FuncId>>) {
        // A dead caller's sites were priced as never running, so none is taken.
        if !live[fid.index()] || held.contains(&fid) {
            return (false, None);
        }
        let candidates = Candidates {
            bodies: &inline_candidates,
            reach: &reach,
            heat_map,
            carried: &carried,
            net_price: &net_price,
            fits_cold: &fits_cold,
            ctfe_eligible: &ctfe_eligible,
            fold_pending,
            value_copies: &value_copies,
            moved: &merges.moved,
            awaiting: &awaiting,
            opens: &opens,
            spins: &spins,
            hot_threshold: thresholds.hot,
            // A threshold's worth of threshold-sized callees: a call tree that
            // doubles per level exceeds it within a few levels. A cold site
            // splices less, but what it spliced recurses as far as a plain one.
            rescan_cap: thresholds
                .map(|threshold| threshold.max(&thresholds.plain).saturating_pow(2)),
            rescan_left: None,
        };
        let mut func = functions[fid.index()].borrow_mut();
        // Asked before the frame is taken, so a caller with nothing to splice
        // is not written.
        if !func.calls_any(|id| inline_candidates.contains_key(id)) {
            return (false, None);
        }
        // Track which functions (by `FuncId`) were inlined into this function
        let mut inlined_funcs: Vec<FuncId> = Vec::new();
        let local_count = func.local_count();
        let glue = func.is_abi_bridge();
        let func = &mut *func;
        let mut frame = CallerFrame {
            local_count,
            locals: &mut func.locals,
            address_taken: std::mem::take(&mut func.address_taken_locals),
            loop_calls: Vec::new(),
            original_exprs: func.body.as_ref().expect("checked above").exprs.len(),
            glue,
            movable: movable.contains(&fid),
            hopeful: &hopeful_params[fid.index()],
            written: &scans[fid.index()].written,
            bindings: &bindings[fid.index()],
            engine_constants: None,
            deferred: false,
            decisions: logging.map(|log| Decisions {
                log,
                caller: func.name.clone(),
                caller_module: func.module_source.clone(),
                caller_named: log.wants(&func.name),
                sites: Vec::new(),
            }),
        };
        let mut labels = InlineLabels::default();
        {
            let body = func.body.as_mut().unwrap();
            let root = body.root();
            let entry = read[fid.index()].entry;
            // The body is one iteration of the loops that reach it, so a callee
            // admitted at its only site in a loop is admitted at its only site
            // here.
            if entry == Site::Loop {
                frame.loop_calls.push(call_counts(body, root, &carried));
            }
            // Priced on this same body: only this visit writes it.
            let mut runs = SiteRuns::of(cold_runs[fid.index()].clone(), body, markers, heat_map);
            inline_calls_in_block(
                body,
                root,
                candidates,
                &mut runs,
                &mut frame,
                type_table,
                &mut inlined_funcs,
                &mut labels,
                entry,
            );
        }
        func.address_taken_locals = frame.address_taken;
        let deferred = frame.deferred;
        if let Some(decisions) = frame.decisions.filter(|d| !d.sites.is_empty()) {
            lock(&site_decisions).push((fid, decisions.sites));
        }
        if inlined_funcs.is_empty() {
            return (deferred, None);
        }
        // Only this caller's body changed (callee bodies are copied, not
        // modified), so the sweep marks just the caller. Its call-graph edges
        // shift, but stale edges only cost 1-hop propagation precision
        // (quality), not correctness.
        (deferred, Some(inlined_funcs))
    };
    // Every visit settles its caller's deferral, a visit that leaves early
    // included: a deferred call the fold has since removed leaves one.
    let spliced_into = gate.sweep_par(GatedPass::Inline, functions.len(), |fid| {
        let (deferred, spliced) = inline_into(fid);
        lock(&deferrals).push((fid, deferred));
        spliced
    });
    drop(inline_type_table);
    if let Some((_, round)) = record.as_mut() {
        let mut sites = std::mem::take(&mut *lock(&site_decisions));
        sites.sort_unstable_by_key(|&(caller, _)| caller);
        round.sites = sites.into_iter().flat_map(|(_, sites)| sites).collect();
    }
    // The sweep pushes in thread order; settle in caller order.
    let mut deferrals = std::mem::take(&mut *lock(&deferrals));
    deferrals.sort_unstable_by_key(|&(caller, _)| caller);
    for (caller, deferred) in deferrals {
        holds.settle_deferral(caller, deferred);
    }

    // Every caller's new strings, for one pass over `string_literals` rather
    // than one per caller.
    let mut new_literals: IndexSet<String> = IndexSet::default();
    for (caller, inlined_funcs) in &spliced_into {
        let (caller_module_source, func_name) = {
            let func = project.functions[caller.index()].borrow();
            (func.module_source.clone(), func.name.clone())
        };
        // Update function_strings: add strings from inlined functions to the caller
        let mut all_inlined_strings: IndexSet<String> = IndexSet::default();
        for inlined_key in inlined_funcs {
            if let Some(inlined_strings) = candidate_strings.get(inlined_key) {
                all_inlined_strings.extend(inlined_strings.iter().cloned());
            }
        }
        if all_inlined_strings.is_empty() {
            continue;
        }
        {
            let caller_strings = project
                .function_strings
                .entry((caller_module_source, func_name))
                .or_default();
            let existing: IndexSet<&str> = caller_strings.iter().map(String::as_str).collect();
            let to_add: Vec<String> = all_inlined_strings
                .iter()
                .filter(|s| !existing.contains(s.as_str()))
                .cloned()
                .collect();
            caller_strings.extend(to_add);
        }
        new_literals.extend(all_inlined_strings);
    }
    let existing_literals: IndexSet<&str> =
        project.string_literals.iter().map(String::as_str).collect();
    new_literals.retain(|s| !existing_literals.contains(s.as_str()));
    project.string_literals.extend(new_literals);
    exec.drop_all(inline_candidates);
    !spliced_into.is_empty()
}

/// The caller's local frame, which every splice extends: the locals it gains
/// and the annotations the alias analysis reads about them.
struct CallerFrame<'f> {
    local_count: u32,
    /// The caller's own, borrowed: a splice that mints none leaves them unwritten.
    locals: &'f mut Tracked<Vec<NirLocal>>,
    address_taken: IndexSet<u32>,
    /// Per enclosing loop, innermost last: how many sites in its body call
    /// each function, the ones its splices bring included.
    loop_calls: Vec<IndexMap<FuncId, usize>>,
    /// How many expressions the body held before this pass spliced into it.
    /// The arena only appends, so a call below it is one the round's site
    /// counts saw, and one above it came in with a splice.
    original_exprs: usize,
    /// The caller is an [ABI bridge](NirFunction::is_abi_bridge), whose body
    /// `const_object_globalization` and `container_sroa` skip: a callee moved
    /// into one goes without the cleanup it gets where it stands.
    glue: bool,
    /// The caller may itself be spliced this round: see [`movable`]. A hot
    /// price inside it would grow it past what its own sites admit, trading the
    /// outer call for the inner one, so its hot sites wait until it has moved
    /// into its callers.
    movable: bool,
    /// The caller's parameters some site of its own may still hand a constant.
    hopeful: &'f IndexSet<u32>,
    /// What [`Caller`] reads about the caller as the round found it. A local a
    /// splice binds is in neither, so its argument never waits.
    written: &'f IndexSet<u32>,
    bindings: &'f IndexMap<u32, Operand>,
    /// [`engine_constant_locals`] of the caller, once a site asks.
    engine_constants: Option<IndexSet<u32>>,
    /// A call was left to the compile-time engine this visit.
    deferred: bool,
    /// What the visit decides at each site, where the package keeps a log.
    decisions: Option<Decisions<'f>>,
}

/// One caller's site decisions, kept where the log wants them.
struct Decisions<'l> {
    log: &'l InlineLog,
    caller: String,
    caller_module: ModuleSource,
    /// The log wants every site of this caller.
    caller_named: bool,
    sites: Vec<SiteEntry>,
}

impl Decisions<'_> {
    fn record(
        &mut self,
        callee: &NirFunction,
        span: Span,
        site: Site,
        heat: Heat,
        refusal: Option<Refusal>,
    ) {
        if self.caller_named || self.log.wants(&callee.name) {
            self.sites.push(SiteEntry {
                caller: self.caller.clone(),
                caller_module: self.caller_module.clone(),
                callee: callee.name.clone(),
                callee_module: callee.module_source.clone(),
                span,
                site,
                heat,
                refusal,
            });
        }
    }
}

impl CallerFrame<'_> {
    /// Whether `call` is a site the round began with.
    fn original_site(&self, call: ExprId) -> bool {
        call.index() < self.original_exprs
    }

    /// Whether `callee` is called from one site of the innermost loop. Several
    /// sites of one callee in a loop are a dispatch, each running on some
    /// iterations only, so the per-iteration saving a [`Site::Loop`] price
    /// counts on is not there, while the growth is paid at every site.
    fn sole_loop_site(&self, callee: FuncId) -> bool {
        self.loop_sites(callee) <= 1
    }

    /// How many sites of the innermost loop call `callee`; `0` outside a loop.
    fn loop_sites(&self, callee: FuncId) -> usize {
        self.loop_calls
            .last()
            .and_then(|calls| calls.get(&callee).copied())
            .unwrap_or(0)
    }
}

/// How many sites under `block` call each function, counting the sites a
/// candidate's splice brings as the block's own.
fn call_counts(
    body: &Body,
    block: BlockId,
    carried: &IndexMap<FuncId, IndexMap<FuncId, usize>>,
) -> IndexMap<FuncId, usize> {
    let mut out = IndexMap::default();
    for_each_call_site(body, NodeRef::Block(block), |callee| {
        add_site(&mut out, callee, carried);
    });
    out
}

fn add_site(
    out: &mut IndexMap<FuncId, usize>,
    callee: FuncId,
    carried: &IndexMap<FuncId, IndexMap<FuncId, usize>>,
) {
    *out.entry(callee).or_default() += 1;
    for (&g, &n) in carried.get(&callee).into_iter().flatten() {
        *out.entry(g).or_default() += n;
    }
}

/// [`Candidates::carried`]: per candidate, its body's call sites with each
/// candidate among them expanded into the sites it carries in turn. No
/// candidate reaches itself: every cycle passes a cut member, which is never
/// a candidate.
fn carried_calls(
    candidates: &IndexMap<FuncId, NirFunction>,
    scans: &[BodyScan],
) -> IndexMap<FuncId, IndexMap<FuncId, usize>> {
    // A candidate is its function's body as the round's scan read it.
    let call_sites = |id: FuncId| {
        let callees: Vec<FuncId> = scans[id.index()].calls.iter().map(|(g, _)| *g).collect();
        assert!(!callees.contains(&id), "a candidate is never recursive");
        callees
    };
    let mut out: IndexMap<FuncId, IndexMap<FuncId, usize>> = IndexMap::default();
    // An explicit stack: a chain of candidates is as long as the program makes
    // it. Each entry is a candidate, its call sites, and the next site to
    // visit; it is finished once every candidate among them is.
    let mut stack: Vec<(FuncId, Vec<FuncId>, usize)> = Vec::new();
    for &root in candidates.keys() {
        if out.contains_key(&root) {
            continue;
        }
        stack.push((root, call_sites(root), 0));
        while let Some((_, callees, next)) = stack.last_mut() {
            if let Some(&g) = callees.get(*next) {
                *next += 1;
                if candidates.contains_key(&g) && !out.contains_key(&g) {
                    stack.push((g, call_sites(g), 0));
                }
                continue;
            }
            let (id, callees, _) = stack.pop().expect("the loop holds an entry");
            let mut sites = IndexMap::default();
            for g in callees {
                add_site(&mut sites, g, &out);
            }
            out.insert(id, sites);
        }
    }
    out
}

/// Inline function calls in a block, each statement processed in place. `site`
/// is the context the block's calls sit in; the block's cold run is a
/// [`Site::Cold`], its unlikely run one the profile does not heat, and a loop
/// body is a [`Site::Loop`].
fn inline_calls_in_block(
    body: &mut Body,
    block: BlockId,
    candidates: Candidates<'_>,
    runs: &mut SiteRuns,
    frame: &mut CallerFrame<'_>,
    type_table: &TypeTable,
    inlined_funcs: &mut Vec<FuncId>,
    labels: &mut InlineLabels,
    mut site: Site,
) {
    enum Shape {
        Value(ExprId),
        If(Option<ExprId>, BlockId, Option<BlockId>),
        Block(BlockId),
        Loop(BlockId),
        None,
    }
    let [cold, unlikely] = runs.starts(block);
    for (i, stmt_id) in body.blocks[block].stmts.clone().into_iter().enumerate() {
        if unlikely == Some(i) {
            site = site.entering_unlikely();
        }
        if cold == Some(i) {
            site = Site::Cold(ColdBy::Run(body.stmts[stmt_id].span));
        }
        let shape = match &body.stmts[stmt_id].kind {
            StmtKind::Let {
                value: Some(value), ..
            }
            | StmtKind::LetDestructure { value, .. }
            | StmtKind::Expr(value)
            | StmtKind::Return { value: Some(value) }
            | StmtKind::Break {
                value: Some(value), ..
            } => value.as_expr().map_or(Shape::None, Shape::Value),
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => Shape::If(condition.as_expr(), *then_block, *else_block),
            StmtKind::Loop { body: b } => Shape::Loop(*b),
            StmtKind::LabeledBlock { block: b, .. } => Shape::Block(*b),
            _ => Shape::None,
        };
        match shape {
            Shape::Value(value) => inline_calls_in_expr(
                body,
                value,
                candidates,
                runs,
                frame,
                type_table,
                inlined_funcs,
                labels,
                site,
            ),
            Shape::If(cond, tb, eb) => {
                if let Some(cond) = cond {
                    inline_calls_in_expr(
                        body,
                        cond,
                        candidates,
                        runs,
                        frame,
                        type_table,
                        inlined_funcs,
                        labels,
                        site,
                    );
                }
                inline_calls_in_block(
                    body,
                    tb,
                    candidates,
                    runs,
                    frame,
                    type_table,
                    inlined_funcs,
                    labels,
                    site,
                );
                if let Some(eb) = eb {
                    inline_calls_in_block(
                        body,
                        eb,
                        candidates,
                        runs,
                        frame,
                        type_table,
                        inlined_funcs,
                        labels,
                        site,
                    );
                }
            }
            Shape::Block(b) => inline_calls_in_block(
                body,
                b,
                candidates,
                runs,
                frame,
                type_table,
                inlined_funcs,
                labels,
                site,
            ),
            Shape::Loop(b) => {
                frame
                    .loop_calls
                    .push(call_counts(body, b, candidates.carried));
                inline_calls_in_block(
                    body,
                    b,
                    candidates,
                    runs,
                    frame,
                    type_table,
                    inlined_funcs,
                    labels,
                    site.entering_loop(),
                );
                frame.loop_calls.pop();
            }
            Shape::None => {}
        }
    }
}

/// The expression and block children of `e`, excluding patterns, in the order
/// the tree `inline_calls_in_expr` recursed (expression children first, then
/// block children — `If`/`Switch` put condition/scrutinee before their blocks,
/// so the split preserves visitation order, which drives label / local
/// numbering).
fn inline_expr_children(body: &Body, e: ExprId) -> (Vec<ExprId>, Vec<BlockId>) {
    let mut exprs = Vec::new();
    let mut blocks = Vec::new();
    // `for_each_child` yields expression children before block children for every
    // `ExprKind` (`If`/`Switch` emit condition/scrutinee ahead of their blocks),
    // so splitting into two ordered vecs preserves the exact visitation order the
    // splice's label / local numbering depends on. Pattern / statement children
    // carry no inlinable call in this walk and are skipped.
    body.for_each_child(NodeRef::Expr(e), |c| match c {
        NodeRef::Expr(x) => exprs.push(x),
        NodeRef::Block(b) => blocks.push(b),
        NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
    });
    (exprs, blocks)
}

/// Binding for a single parameter during inlining.
///
/// Each binding becomes a `Let` statement at the head of the synthesized
/// labeled block. Fields carry the information needed without requiring the
/// shared helper to know whether the call site is a free function or a method.
struct InlineBinding {
    /// The callee-frame local index of the parameter.
    callee_local_index: u32,
    /// Parameter name (kept for the synthesized binding `Let`).
    name: String,
    is_mut: bool,
    /// The `Let`'s declared type: the callee parameter's own type, since the
    /// binding stands in for that parameter.
    local_type: TypeId,
    /// The argument operand, already in the caller arena. The call node is
    /// discarded after inlining, so its argument subtrees / pool values are
    /// reused directly.
    value: Operand,
}

/// Threaded context for the callee->caller splice: how to remap the callee's
/// local indices and inner labels, and which label a `return` breaks to.
pub(super) struct InlineCtx<'a> {
    param_to_local: &'a IndexMap<u32, u32>,
    local_offset: u32,
    param_count: u32,
    label: &'a str,
    label_map: &'a IndexMap<String, String>,
    /// The heat of the site the code lands at, which bounds every call it
    /// copies.
    ceiling: Heat,
}

impl<'a> InlineCtx<'a> {
    /// The context `cold_outline` moves a region under: the first `inherited`
    /// locals keep their indices, each local in `lifted` takes the parameter
    /// slot it maps to, and everything else shifts past the new parameters.
    /// With `lifted` empty this renames nothing.
    pub(super) fn lifting(
        inherited: u32,
        lifted: &'a IndexMap<u32, u32>,
        label_map: &'a IndexMap<String, String>,
    ) -> Self {
        Self {
            param_to_local: lifted,
            local_offset: inherited + lifted.len() as u32,
            param_count: inherited,
            label: "",
            label_map,
            // The region runs as often in its own function as it did in place.
            ceiling: Heat::Hot,
        }
    }
}

impl InlineCtx<'_> {
    /// The label a `return` becomes a `break` to. `InlineCtx::lifting` carries
    /// none, since `cold_outline` moves only a region control cannot leave, and
    /// a `break ""` names no block.
    fn return_label(&self) -> String {
        assert!(
            !self.label.is_empty(),
            "[NIR] inline: a `return` reached a splice with no label to break to"
        );
        self.label.to_string()
    }

    pub(super) fn local(&self, idx: u32) -> u32 {
        remap_local_index(
            idx,
            self.param_to_local,
            self.local_offset,
            self.param_count,
        )
    }
    fn lbl(&self, l: &str) -> String {
        self.label_map
            .get(l)
            .cloned()
            .unwrap_or_else(|| l.to_string())
    }
}

/// For an argument `&mut <temporary>`, the `let mut` binding the temporary
/// to local `index` under `name`, which the argument then references instead. A reference
/// to a local is one `ref_elim` folds away and a compile-time frame can write
/// through; one to an rvalue is neither, so a `Formatter` built for one call
/// would stay an object whose fields no pass can read.
fn bind_mut_ref_temporary(
    caller: &mut Body,
    value: Operand,
    index: u32,
    name: String,
    span: Span,
) -> Option<(StmtId, NirLocal)> {
    let reference = value.as_expr()?;
    let ExprKind::Unary {
        op: NirUnaryOp::MutRef,
        expr: Operand::Expr(temporary),
    } = caller.exprs[reference].kind
    else {
        return None;
    };
    if !matches!(
        caller.exprs[temporary].kind,
        ExprKind::Call { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::VariantConstruct { .. }
    ) {
        return None;
    }
    let type_id = caller.exprs[temporary].type_id;
    let read = caller.exprs.push(ExprNode {
        kind: ExprKind::Local {
            index,
            name: name.clone(),
        },
        type_id,
        span,
    });
    caller.exprs[reference].kind = ExprKind::Unary {
        op: NirUnaryOp::MutRef,
        expr: Operand::Expr(read),
    };
    let let_id = caller.stmts.push(StmtNode {
        kind: StmtKind::Let {
            name: name.clone(),
            local_index: index,
            is_mut: true,
            type_id,
            value: Some(Operand::Expr(temporary)),
            skip_value_copy: false,
        },
        span,
    });
    Some((
        let_id,
        NirLocal {
            name,
            type_id,
            is_mut: true,
        },
    ))
}

/// Core inlining routine: builds a labeled block (in the caller arena) that
/// binds each prepared parameter value and executes the spliced callee body
/// with locals remapped into the caller's frame and `return`s converted to
/// `break label`.
fn build_inlined_labeled_block(
    caller: &mut Body,
    candidate: &NirFunction,
    callee: &Body,
    func_name: &str,
    bindings: Vec<InlineBinding>,
    call_span: Span,
    ceiling: Heat,
    frame: &mut CallerFrame<'_>,
    labels: &mut InlineLabels,
) -> ExprId {
    let label = labels.fresh(caller, func_name);

    let local_offset = frame.local_count;
    let callee_param_count = candidate.params().len() as u32;
    let callee_local_count = candidate.local_count();
    let new_locals_needed = callee_local_count.saturating_sub(callee_param_count);

    let mut block_stmts: Vec<StmtId> = Vec::with_capacity(bindings.len());
    let mut param_to_local: IndexMap<u32, u32> = IndexMap::default();
    let temp_base = local_offset + callee_param_count.max(callee_local_count);
    let mut temps: Vec<NirLocal> = Vec::new();

    for (i, binding) in bindings.into_iter().enumerate() {
        let new_local_index = local_offset + i as u32;
        let temp_index = temp_base + temps.len() as u32;
        let temp_name = inline_temp_name(&label, temps.len());
        if let Some((let_id, temp)) =
            bind_mut_ref_temporary(caller, binding.value, temp_index, temp_name, call_span)
        {
            block_stmts.push(let_id);
            temps.push(temp);
        }
        param_to_local.insert(binding.callee_local_index, new_local_index);
        frame.locals.push(NirLocal {
            name: binding.name.clone(),
            type_id: binding.local_type,
            is_mut: binding.is_mut,
        });
        frame.local_count += 1;
        let let_id = caller.stmts.push(StmtNode {
            kind: StmtKind::Let {
                name: binding.name,
                local_index: new_local_index,
                is_mut: binding.is_mut,
                type_id: binding.local_type,
                value: Some(binding.value),
                skip_value_copy: false,
            },
            span: call_span,
        });
        block_stmts.push(let_id);
    }

    let param_offset = local_offset + callee_param_count;
    frame.locals.extend(
        candidate
            .locals
            .iter()
            .skip(callee_param_count as usize)
            .cloned(),
    );
    frame.local_count += new_locals_needed;
    assert_eq!(frame.local_count, temp_base);
    for temp in temps {
        frame.address_taken.insert(frame.local_count);
        frame.locals.push(temp);
        frame.local_count += 1;
    }

    // An annotation names a local and the splice renumbers locals. Dropping one
    // lets a read of a boxed local forward past a write through the alias.
    let carry =
        |local: &u32| remap_local_index(*local, &param_to_local, param_offset, callee_param_count);
    frame
        .address_taken
        .extend(candidate.address_taken_locals.iter().map(carry));

    let mut inner_labels: IndexSet<String> = IndexSet::default();
    collect_inner_labels(callee, NodeRef::Block(callee.root()), &mut inner_labels);
    let mut label_map: IndexMap<String, String> = IndexMap::default();
    for inner_label in inner_labels {
        label_map.insert(inner_label.clone(), format!("{label}__{inner_label}"));
    }

    let ctx = InlineCtx {
        param_to_local: &param_to_local,
        local_offset: param_offset,
        param_count: callee_param_count,
        label: &label,
        label_map: &label_map,
        ceiling,
    };
    splice_block_into(caller, callee, callee.root(), &ctx, &mut block_stmts);

    let result_type = candidate.result();
    // A function body's last statement is no value, but a block's is: a unit
    // callee ending in `1;` would hand the caller an `i32` where `()` is due.
    if result_type == TypeTable::UNIT
        && let Some(&last) = block_stmts.last()
        && let StmtKind::Expr(tail) = caller.stmts[last].kind
        && ![TypeTable::UNIT, TypeTable::NEVER].contains(&caller.operand_type(tail))
    {
        let unit = Operand::Value(
            caller
                .values
                .alloc_unshared(ValueKind::Unit, TypeTable::UNIT),
        );
        block_stmts.push(caller.stmts.push(StmtNode {
            kind: StmtKind::Expr(unit),
            span: call_span,
        }));
    }
    let bid = caller.blocks.push(BlockNode {
        stmts: block_stmts,
        span: call_span,
    });
    caller.exprs.push(ExprNode {
        kind: ExprKind::LabeledBlock {
            label,
            block: bid,
            result_type,
        },
        type_id: result_type,
        span: call_span,
    })
}

/// Try to inline the call at `call_id` in `caller`, splicing the callee body in
/// place. Returns the new (labeled-block) expression id and the callee key, or
/// `None` if the call is not an inline candidate. A method binds `self` from
/// `args[0]`.
fn try_inline_call_expr(
    caller: &mut Body,
    call_id: ExprId,
    candidates: Candidates<'_>,
    frame: &mut CallerFrame<'_>,
    type_table: &TypeTable,
    labels: &mut InlineLabels,
    site: Site,
) -> Option<(ExprId, FuncId, Heat)> {
    let ExprKind::Call {
        func_id, ref args, ..
    } = caller.exprs[call_id].kind
    else {
        return None;
    };
    // The call's stamped `func_id` is the exact callee identity; look the
    // candidate up directly (no `(module, name)` resolution).
    let candidate = candidates.bodies.get(&func_id)?;
    let landing = call_heat(candidates.heat_map, &caller.exprs[call_id]);
    // A looping callee spends its time in its loop, so a splice saves one call
    // per run while copying the loop to every site. A loop calling it from
    // several sites takes the hot price only while all those copies together
    // fit one hot splice. A constant argument may fold the loop once spliced,
    // which is worth the hot price; `CostWalk::call_price` asks the same
    // question.
    let loop_copies_overrun = || {
        candidates.net_price[&func_id]
            .hot
            .is_some_and(|price| frame.loop_sites(func_id) * price > candidates.hot_threshold)
    };
    let heat = landing.plain_where(
        !site.heats()
            || frame.movable
            || (candidates.spins[func_id.index()]
                && !frame.sole_loop_site(func_id)
                && loop_copies_overrun()
                && !args
                    .iter()
                    .any(|a| is_constant_arg(caller, a.expr, &IndexSet::default()))),
    );
    let reach = *candidates.reach[&func_id].at(heat);
    let sole_site = |frame: &CallerFrame<'_>| {
        if frame.glue {
            Some(Refusal::Glue)
        } else if !frame.original_site(call_id) {
            Some(Refusal::NotTheSoleSite)
        } else {
            None
        }
    };
    // A value copy stays a call until the loop converges, so the copy elision
    // that runs after inlining finds it whole in the caller it lands in.
    let left_to_copy_elision = candidates.fold_pending && candidates.value_copies[func_id.index()];
    frame.deferred |= left_to_copy_elision;
    let refusal = left_to_copy_elision
        .then_some(Refusal::LeftToCopyElision)
        .or_else(|| match (site.admission(), reach) {
            (Site::UnlikelyPlain | Site::UnlikelyLoop, _) => {
                unreachable!("admission reads no unlikely site")
            }
            (Site::Cold(_), _) => (candidate.inline_hint != InlineHint::Always
                && !candidates.fits_cold.contains(&func_id))
            .then_some(Refusal::Cold),
            (Site::Plain | Site::Loop, Reach::Everywhere) => None,
            (Site::Loop, Reach::Sole | Reach::SoleClosure) => sole_site(frame),
            // A call the compile-time engine may run to its value is left to it
            // until the loop converges: spliced, it becomes statements
            // `let_block_flatten` lays into the caller before the fold reaches
            // them. One still standing then is one the engine could not fold.
            (Site::Plain, Reach::Sole | Reach::SoleOutsideLoops | Reach::SoleClosure) => {
                sole_site(frame).or_else(|| {
                    let left = candidates.fold_pending
                        && folds_to_constant(
                            caller,
                            Operand::Expr(call_id),
                            frame.engine_constants.get_or_insert_with(|| {
                                engine_constant_locals(
                                    caller,
                                    frame.locals,
                                    frame.bindings,
                                    candidates.ctfe_eligible,
                                )
                            }),
                            Some(candidates.ctfe_eligible),
                        );
                    frame.deferred |= left;
                    left.then_some(Refusal::LeftToEngine)
                })
            }
            (Site::Loop, Reach::SoleOutsideLoops) => Some(Refusal::InLoop),
            (Site::Loop, Reach::Loops) => {
                if frame.glue {
                    Some(Refusal::Glue)
                } else if !frame.sole_loop_site(func_id) {
                    Some(Refusal::SeveralLoopSites)
                } else {
                    None
                }
            }
            (Site::Plain, Reach::Loops) => Some(Refusal::OutsideLoop),
            (Site::Plain | Site::Loop, Reach::Nowhere) => Some(Refusal::OtherHeat),
        })
        .or_else(|| {
            // Like a call left to the engine, a wait lapses when the loop
            // converges.
            let awaits = candidates.fold_pending
                && candidates.awaiting.get(&func_id).is_some_and(|numbers| {
                    Caller {
                        body: caller,
                        written: frame.written,
                        bindings: frame.bindings,
                        opens: candidates.opens,
                    }
                    .may_still_hand_constant(call_id, numbers, frame.hopeful)
                });
            frame.deferred |= awaits;
            awaits.then_some(Refusal::AwaitingConstant)
        })
        .or_else(|| (!candidates.charge(func_id, heat)).then_some(Refusal::RescanSpent));
    let call_span = caller.exprs[call_id].span;
    if let Some(decisions) = frame.decisions.as_mut() {
        decisions.record(candidate, call_span, site, heat, refusal);
    }
    if refusal.is_some() {
        return None;
    }
    let callee = candidate.body.as_ref().expect("a candidate has a body");
    let ExprKind::Call { args, .. } = &caller.exprs[call_id].kind else {
        unreachable!("matched a Call above")
    };
    let args = args.clone();

    // Args are already in the caller arena (operands of the discarded call); bind
    // each to its param `Let` directly.
    //
    // The `Let` stands in for the parameter, so it takes the parameter's
    // declared type (`TypeId`s are package-wide after link). The argument's
    // would propagate whatever the caller recorded, including the unresolved
    // type of a synthesized default.
    let mut params = candidate.params().iter();
    let (receiver, rest) = args.split();
    let mut bindings: Vec<InlineBinding> = Vec::with_capacity(candidate.params().len());
    if let Some(receiver) = receiver {
        let self_param = params
            .next()
            .expect("a method call's callee takes its receiver first");
        let receiver_op = receiver.expr;
        // Bind the receiver to `self`. For `&mut self`, wrap it in a `MutRef` so
        // field mutations write back to the original (the receiver is then an
        // lvalue `Expr`, never a promoted constant); for `&self` / by-value pass
        // the operand directly. The binding takes the receiver's own type where
        // no wrap is needed, since the wrap is what would retype it.
        let recv_type = caller.operand_type(receiver_op);
        let (self_type_id, self_value): (TypeId, Operand) =
            if type_table.is_mut_ref(self_param.type_id) && !type_table.is_mut_ref(recv_type) {
                let mr = caller.exprs.push(ExprNode {
                    kind: ExprKind::Unary {
                        op: NirUnaryOp::MutRef,
                        expr: receiver_op,
                    },
                    type_id: self_param.type_id,
                    span: call_span,
                });
                (self_param.type_id, mr.into())
            } else {
                (recv_type, receiver_op)
            };
        bindings.push(InlineBinding {
            callee_local_index: self_param.local_index,
            name: self_param.name.clone(),
            is_mut: self_param.is_mut,
            local_type: self_type_id,
            value: self_value,
        });
    }
    bindings.extend(params.zip(rest).map(|(param, arg)| InlineBinding {
        callee_local_index: param.local_index,
        name: param.name.clone(),
        is_mut: param.is_mut,
        local_type: param.type_id,
        value: arg.expr,
    }));

    let inlined = build_inlined_labeled_block(
        caller,
        candidate,
        callee,
        &candidate.name,
        bindings,
        call_span,
        // A moved body ran only through this site, so its own counts stand.
        if candidates.moved[func_id.index()] {
            Heat::Hot
        } else {
            landing
        },
        frame,
        labels,
    );
    Some((inlined, func_id, heat))
}

/// Remap a local index from the callee frame into the caller frame.
fn remap_local_index(
    index: u32,
    param_to_local: &IndexMap<u32, u32>,
    local_offset: u32,
    param_count: u32,
) -> u32 {
    if let Some(&new_index) = param_to_local.get(&index) {
        return new_index;
    }
    if index >= param_count {
        local_offset + (index - param_count)
    } else {
        index
    }
}

/// Splice the statements of callee `block` into `out` (caller statement ids),
/// converting `return` to `break label` and flattening labeled blocks whose
/// label is never broken to (safe because all locals are uniquely remapped).
fn splice_block_into(
    caller: &mut Body,
    callee: &Body,
    block: BlockId,
    ctx: &InlineCtx,
    out: &mut Vec<StmtId>,
) {
    for sid in callee.blocks[block].stmts.clone() {
        match &callee.stmts[sid].kind {
            StmtKind::Return { value } => {
                let v = *value;
                let span = callee.stmts[sid].span;
                let value = v.map(|x| splice_operand(caller, callee, x, ctx));
                out.push(caller.stmts.push(StmtNode {
                    kind: StmtKind::Break {
                        label: Some(ctx.return_label()),
                        value,
                    },
                    span,
                }));
            }
            StmtKind::LabeledBlock {
                label: inner_label,
                block: inner,
            } => {
                let inner_label = inner_label.clone();
                let inner = *inner;
                if arena_query::has_break_to(callee, NodeRef::Block(inner), &inner_label) {
                    // The label is broken to, so the block must survive (with its
                    // label remapped); recurse converting returns inside it.
                    let span = callee.stmts[sid].span;
                    let nb = splice_block(caller, callee, inner, ctx);
                    out.push(caller.stmts.push(StmtNode {
                        kind: StmtKind::LabeledBlock {
                            label: ctx.lbl(&inner_label),
                            block: nb,
                        },
                        span,
                    }));
                } else {
                    // No break targets this label: flatten its statements into the
                    // parent (all locals are uniquely remapped, so scoping is moot).
                    splice_block_into(caller, callee, inner, ctx, out);
                }
            }
            _ => {
                let s = splice_stmt(caller, callee, sid, ctx);
                out.push(s);
            }
        }
    }
}

/// Splice a callee block into a fresh caller block id (return-converting).
fn splice_block(caller: &mut Body, callee: &Body, block: BlockId, ctx: &InlineCtx) -> BlockId {
    let span = callee.blocks[block].span;
    let mut out = Vec::new();
    splice_block_into(caller, callee, block, ctx, &mut out);
    caller.blocks.push(BlockNode { stmts: out, span })
}

pub(super) fn splice_stmt(
    caller: &mut Body,
    callee: &Body,
    sid: StmtId,
    ctx: &InlineCtx,
) -> StmtId {
    let span = callee.stmts[sid].span;
    let kind = match &callee.stmts[sid].kind {
        StmtKind::Let {
            name,
            local_index,
            is_mut,
            type_id,
            value,
            skip_value_copy,
        } => {
            let (li, v) = (*local_index, *value);
            let (name, is_mut, type_id, scv) = (name.clone(), *is_mut, *type_id, *skip_value_copy);
            StmtKind::Let {
                name,
                local_index: ctx.local(li),
                is_mut,
                type_id,
                value: v.map(|v| splice_operand(caller, callee, v, ctx)),
                skip_value_copy: scv,
            }
        }
        StmtKind::Expr(e) => StmtKind::Expr(splice_operand(caller, callee, *e, ctx)),
        StmtKind::Return { value } => {
            let v = *value;
            StmtKind::Break {
                label: Some(ctx.return_label()),
                value: v.map(|x| splice_operand(caller, callee, x, ctx)),
            }
        }
        StmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let (c, t, e) = (*condition, *then_block, *else_block);
            StmtKind::If {
                condition: splice_operand(caller, callee, c, ctx),
                then_block: splice_block(caller, callee, t, ctx),
                else_block: e.map(|b| splice_block(caller, callee, b, ctx)),
            }
        }
        StmtKind::Loop { body } => {
            let b = *body;
            StmtKind::Loop {
                body: splice_block(caller, callee, b, ctx),
            }
        }
        StmtKind::LabeledBlock { label, block } => {
            let (l, b) = (label.clone(), *block);
            StmtKind::LabeledBlock {
                label: ctx.lbl(&l),
                block: splice_block(caller, callee, b, ctx),
            }
        }
        StmtKind::Break { label, value } => {
            let (l, v) = (label.clone(), *value);
            StmtKind::Break {
                label: l.map(|x| ctx.lbl(&x)),
                value: v.map(|x| splice_operand(caller, callee, x, ctx)),
            }
        }
        StmtKind::Continue => StmtKind::Continue,
        StmtKind::LetDestructure { pattern, value } => {
            let (p, v) = (*pattern, *value);
            StmtKind::LetDestructure {
                pattern: splice_pat(caller, callee, p, ctx),
                value: splice_operand(caller, callee, v, ctx),
            }
        }
    };
    caller.stmts.push(StmtNode { kind, span })
}

fn splice_pat(caller: &mut Body, callee: &Body, pid: PatId, ctx: &InlineCtx) -> PatId {
    let span = callee.pats[pid].span;
    let kind = match &callee.pats[pid].kind {
        PatKind::Binding {
            name,
            local_index,
            type_id,
        } => PatKind::Binding {
            name: name.clone(),
            local_index: ctx.local(*local_index),
            type_id: *type_id,
        },
        PatKind::Tuple(ps, rest) => {
            let (ps, rest) = (ps.clone(), *rest);
            PatKind::Tuple(
                ps.into_iter()
                    .map(|p| splice_pat(caller, callee, p, ctx))
                    .collect(),
                rest,
            )
        }
        PatKind::Or(ps) => {
            let ps = ps.clone();
            PatKind::Or(
                ps.into_iter()
                    .map(|p| splice_pat(caller, callee, p, ctx))
                    .collect(),
            )
        }
        PatKind::Variant {
            enum_type,
            variant_name,
            case_index,
            bindings,
            payload_type,
        } => {
            let (et, vn, ci, bs, pt) = (
                *enum_type,
                variant_name.clone(),
                *case_index,
                bindings.clone(),
                *payload_type,
            );
            PatKind::Variant {
                enum_type: et,
                variant_name: vn,
                case_index: ci,
                bindings: bs
                    .into_iter()
                    .map(|p| splice_pat(caller, callee, p, ctx))
                    .collect(),
                payload_type: pt,
            }
        }
        PatKind::Struct {
            struct_type,
            fields,
            has_rest,
        } => {
            let (st, fs, hr) = (*struct_type, fields.clone(), *has_rest);
            PatKind::Struct {
                struct_type: st,
                fields: fs
                    .into_iter()
                    .map(|f| ArenaStructPatternField {
                        field_index: f.field_index,
                        pattern: splice_pat(caller, callee, f.pattern, ctx),
                    })
                    .collect(),
                has_rest: hr,
            }
        }
        PatKind::ConstantValue { expr } => {
            let e = *expr;
            PatKind::ConstantValue {
                expr: splice_operand(caller, callee, e, ctx),
            }
        }
        PatKind::Wildcard => PatKind::Wildcard,
        PatKind::Literal(l) => PatKind::Literal(l.clone()),
        PatKind::Enum {
            enum_type,
            case_name,
            case_index,
        } => PatKind::Enum {
            enum_type: *enum_type,
            case_name: case_name.clone(),
            case_index: *case_index,
        },
        PatKind::Range {
            start,
            end,
            inclusive,
            is_unsigned,
        } => PatKind::Range {
            start: *start,
            end: *end,
            inclusive: *inclusive,
            is_unsigned: *is_unsigned,
        },
    };
    caller.pats.push(PatNode { kind, span })
}

/// Splice an operand from the callee into the caller. An effectful subtree is
/// spliced as an expr; a promoted pure value is re-interned into the caller's
/// pool — `ValueId`s are pool-scoped, so the whole value tree must be
/// re-allocated against the caller's pool with its child `ValueId`s (and
/// `Opaque` source locals) remapped into the caller frame.
fn splice_operand(caller: &mut Body, callee: &Body, op: Operand, ctx: &InlineCtx) -> Operand {
    match op {
        Operand::Expr(e) => Operand::Expr(splice_expr(caller, callee, e, ctx)),
        Operand::Value(v) => Operand::Value(splice_value(caller, callee, v, ctx)),
    }
}

/// Re-allocate a callee pure value (and its whole tree) into the caller's pool.
/// `ValueId`s are pool-scoped, so every child id is recursively re-allocated and
/// an `Opaque`'s source local is remapped into the caller frame — otherwise a
/// composite value (`Binary` / `Cast` / `FieldAccess` / …) would carry child ids
/// that denote unrelated values (often a different width) in the caller's pool.
fn splice_value(caller: &mut Body, callee: &Body, v: ValueId, ctx: &InlineCtx) -> ValueId {
    let recorded_ty = callee.values.type_of(v);
    let new_kind = match callee.values.kind(v).clone() {
        ValueKind::Binary { op, lhs, rhs, ty } => ValueKind::Binary {
            op,
            lhs: splice_value(caller, callee, lhs, ctx),
            rhs: splice_value(caller, callee, rhs, ctx),
            ty,
        },
        ValueKind::Unary { op, operand, ty } => ValueKind::Unary {
            op,
            operand: splice_value(caller, callee, operand, ctx),
            ty,
        },
        ValueKind::Cast { operand, target } => ValueKind::Cast {
            operand: splice_value(caller, callee, operand, ctx),
            target,
        },
        ValueKind::Select { cond, then, else_ } => ValueKind::Select {
            cond: splice_value(caller, callee, cond, ctx),
            then: splice_value(caller, callee, then, ctx),
            else_: splice_value(caller, callee, else_, ctx),
        },
        ValueKind::LoopPhi { entry, body_iter } => ValueKind::LoopPhi {
            entry: splice_value(caller, callee, entry, ctx),
            body_iter: splice_value(caller, callee, body_iter, ctx),
        },
        ValueKind::FieldAccess {
            receiver,
            field_index,
            heap_ver,
        } => ValueKind::FieldAccess {
            receiver: splice_value(caller, callee, receiver, ctx),
            field_index,
            heap_ver,
        },
        ValueKind::Opaque(oid) => {
            let idx = callee.values.promoted_opaque_local(oid);
            let new = caller.values.fresh_opaque_local(ctx.local(idx));
            if let Some(t) = recorded_ty {
                caller.values.set_type(new, t);
            }
            return new;
        }
        leaf => leaf,
    };
    match recorded_ty {
        Some(t) => caller.values.alloc_unshared(new_kind, t),
        None => caller.values.intern(new_kind),
    }
}

fn splice_expr(caller: &mut Body, callee: &Body, id: ExprId, ctx: &InlineCtx) -> ExprId {
    let span = callee.exprs[id].span;
    let type_id = callee.exprs[id].type_id;
    let kind = match &callee.exprs[id].kind {
        ExprKind::Local { index, name } => ExprKind::Local {
            index: ctx.local(*index),
            name: name.clone(),
        },
        ExprKind::GlobalVarSet {
            module_source,
            name,
            value,
        } => {
            let (ms, n, v) = (module_source.clone(), name.clone(), *value);
            ExprKind::GlobalVarSet {
                module_source: ms,
                name: n,
                value: splice_operand(caller, callee, v, ctx),
            }
        }
        ExprKind::Binary { left, op, right } => {
            let (l, o, r) = (*left, *op, *right);
            ExprKind::Binary {
                left: splice_operand(caller, callee, l, ctx),
                op: o,
                right: splice_operand(caller, callee, r, ctx),
            }
        }
        ExprKind::Unary { op, expr } => {
            let (o, e) = (*op, *expr);
            ExprKind::Unary {
                op: o,
                expr: splice_operand(caller, callee, e, ctx),
            }
        }
        ExprKind::Assign { target, value } => {
            let (t, v) = (*target, *value);
            ExprKind::Assign {
                target: splice_expr(caller, callee, t, ctx),
                value: splice_operand(caller, callee, v, ctx),
            }
        }
        ExprKind::Cast { expr, target_type } => {
            let (e, tt) = (*expr, *target_type);
            ExprKind::Cast {
                expr: splice_operand(caller, callee, e, ctx),
                target_type: tt,
            }
        }
        ExprKind::Call {
            func_id,
            type_args,
            args,
            ceiling,
        } => ExprKind::Call {
            func_id: *func_id,
            type_args: type_args.clone(),
            args: args.rebuild(
                args.iter()
                    .map(|a| ArenaCallArg {
                        expr: splice_operand(caller, callee, a.expr, ctx),
                        is_mut: a.is_mut,
                    })
                    .collect(),
            ),
            ceiling: (*ceiling).min(ctx.ceiling),
        },
        ExprKind::CmRawCall { target, args } => {
            let (target, args) = (target.clone(), args.clone());
            ExprKind::CmRawCall {
                target,
                args: args
                    .into_iter()
                    .map(|a| splice_operand(caller, callee, a, ctx))
                    .collect(),
            }
        }
        ExprKind::FieldAccess { expr, field_index } => {
            let (e, fi) = (*expr, *field_index);
            ExprKind::FieldAccess {
                expr: splice_operand(caller, callee, e, ctx),
                field_index: fi,
            }
        }
        ExprKind::Index { expr, index } => {
            let (e, i) = (*expr, *index);
            ExprKind::Index {
                expr: splice_operand(caller, callee, e, ctx),
                index: splice_operand(caller, callee, i, ctx),
            }
        }
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            let (c, t, e) = (*condition, *then_branch, *else_branch);
            ExprKind::If {
                condition: splice_operand(caller, callee, c, ctx),
                then_branch: splice_block(caller, callee, t, ctx),
                else_branch: e.map(|b| splice_block(caller, callee, b, ctx)),
            }
        }
        ExprKind::Match { expr, arms } => {
            let e = *expr;
            let arms = arms.clone();
            ExprKind::Match {
                expr: splice_operand(caller, callee, e, ctx),
                arms: arms
                    .into_iter()
                    .map(|a| ArmData {
                        pattern: splice_pat(caller, callee, a.pattern, ctx),
                        guard: a.guard.map(|g| splice_operand(caller, callee, g, ctx)),
                        body: splice_operand(caller, callee, a.body, ctx),
                        span: a.span,
                    })
                    .collect(),
            }
        }
        ExprKind::StructLiteral {
            struct_type,
            fields,
        } => {
            let struct_type = *struct_type;
            let field_data: Vec<(Operand, u32)> =
                fields.iter().map(|f| (f.value, f.field_index)).collect();
            ExprKind::StructLiteral {
                struct_type,
                fields: field_data
                    .into_iter()
                    .map(|(value, field_index)| ArenaStructField {
                        value: splice_operand(caller, callee, value, ctx),
                        field_index,
                    })
                    .collect(),
            }
        }
        ExprKind::TupleLiteral { elements } => {
            let elements = elements.clone();
            ExprKind::TupleLiteral {
                elements: elements
                    .into_iter()
                    .map(|e| splice_operand(caller, callee, e, ctx))
                    .collect(),
            }
        }
        ExprKind::ArrayLiteral { elements } => {
            let elements = elements.clone();
            ExprKind::ArrayLiteral {
                elements: elements
                    .into_iter()
                    .map(|e| splice_operand(caller, callee, e, ctx))
                    .collect(),
            }
        }
        ExprKind::IndirectCall {
            callee: c,
            args,
            ceiling,
        } => {
            let (c, args, ceiling) = (*c, args.clone(), *ceiling);
            ExprKind::IndirectCall {
                callee: splice_operand(caller, callee, c, ctx),
                args: args
                    .into_iter()
                    .map(|a| splice_operand(caller, callee, a, ctx))
                    .collect(),
                ceiling: ceiling.min(ctx.ceiling),
            }
        }
        ExprKind::ClosureToCanonical {
            functor,
            functor_id,
            target_fn_type,
            closure_module,
        } => {
            let (f, fid, tft, cm) = (
                *functor,
                *functor_id,
                *target_fn_type,
                closure_module.clone(),
            );
            ExprKind::ClosureToCanonical {
                functor: splice_operand(caller, callee, f, ctx),
                functor_id: fid,
                target_fn_type: tft,
                closure_module: cm,
            }
        }
        ExprKind::VariantConstruct {
            variant_type,
            case_index,
            case_name,
            payload,
        } => {
            let (vt, ci, cn, p) = (*variant_type, *case_index, case_name.clone(), *payload);
            ExprKind::VariantConstruct {
                variant_type: vt,
                case_index: ci,
                case_name: cn,
                payload: splice_operand(caller, callee, p, ctx),
            }
        }
        ExprKind::EnumConstruct {
            enum_type,
            case_index,
            case_name,
        } => ExprKind::EnumConstruct {
            enum_type: *enum_type,
            case_index: *case_index,
            case_name: case_name.clone(),
        },
        ExprKind::LabeledBlock {
            label,
            block,
            result_type,
        } => {
            let (l, b, rt) = (label.clone(), *block, *result_type);
            ExprKind::LabeledBlock {
                label: ctx.lbl(&l),
                block: splice_block(caller, callee, b, ctx),
                result_type: rt,
            }
        }
        ExprKind::VariantTag { expr } => ExprKind::VariantTag {
            expr: splice_operand(caller, callee, *expr, ctx),
        },
        ExprKind::VariantTest {
            expr,
            case_index,
            case_name,
        } => {
            let (e, ci, cn) = (*expr, *case_index, case_name.clone());
            ExprKind::VariantTest {
                expr: splice_operand(caller, callee, e, ctx),
                case_index: ci,
                case_name: cn,
            }
        }
        ExprKind::VariantPayload {
            expr,
            case_index,
            payload_type,
        } => {
            let (e, ci, pt) = (*expr, *case_index, *payload_type);
            ExprKind::VariantPayload {
                expr: splice_operand(caller, callee, e, ctx),
                case_index: ci,
                payload_type: pt,
            }
        }
        ExprKind::Switch {
            scrutinee,
            min_value,
            table,
            arms,
            default,
        } => {
            let (s, mv, table, arms, d) = (
                *scrutinee,
                *min_value,
                table.clone(),
                arms.clone(),
                *default,
            );
            ExprKind::Switch {
                scrutinee: splice_operand(caller, callee, s, ctx),
                min_value: mv,
                table,
                arms: arms
                    .into_iter()
                    .map(|b| splice_block(caller, callee, b, ctx))
                    .collect(),
                default: splice_block(caller, callee, d, ctx),
            }
        }
        ExprKind::PackedArray(b) => ExprKind::PackedArray(b.clone()),
        ExprKind::Dead => ExprKind::Dead,
        ExprKind::GlobalVarGet {
            module_source,
            name,
        } => ExprKind::GlobalVarGet {
            module_source: module_source.clone(),
            name: name.clone(),
        },
    };
    caller.exprs.push(ExprNode {
        kind,
        type_id,
        span,
    })
}

/// Inline calls within an expression. A call is tried before its arguments:
/// once spliced, the re-scan of its body reaches them, so each node is walked
/// once and the whole splice stays within one re-scan cap.
fn inline_calls_in_expr(
    body: &mut Body,
    e: ExprId,
    candidates: Candidates<'_>,
    runs: &mut SiteRuns,
    frame: &mut CallerFrame<'_>,
    type_table: &TypeTable,
    inlined_funcs: &mut Vec<FuncId>,
    labels: &mut InlineLabels,
    site: Site,
) {
    if let Some((new_id, inlined_key, heat)) =
        try_inline_call_expr(body, e, candidates, frame, type_table, labels, site)
    {
        // Move the inlined labeled-block node into the call slot and null out
        // the now-dead `new_id`, so the inner block is owned by exactly one node
        // (`e`). Cloning would leave `new_id` as an orphan sharing the same
        // `BlockId`, violating the arena's one-parent-per-node invariant.
        let span = body.exprs[new_id].span;
        let moved = std::mem::replace(
            &mut body.exprs[new_id],
            ExprNode {
                kind: ExprKind::Dead,
                type_id: TypeTable::UNIT,
                span,
            },
        );
        body.exprs[e] = moved;
        if !inlined_funcs.contains(&inlined_key) {
            inlined_funcs.push(inlined_key);
        }
        runs.add_under(body, e);
        let left = Cell::new(*candidates.rescan_cap.at(heat));
        inline_calls_in_expr(
            body,
            e,
            // A moved body is no copy, so its sites are judged as the caller's.
            if candidates.moved[inlined_key.index()] {
                candidates
            } else {
                candidates.rescanning(&left)
            },
            runs,
            frame,
            type_table,
            inlined_funcs,
            labels,
            site,
        );
        return;
    }
    let (exprs, blocks) = inline_expr_children(body, e);
    for ex in exprs {
        inline_calls_in_expr(
            body,
            ex,
            candidates,
            runs,
            frame,
            type_table,
            inlined_funcs,
            labels,
            site,
        );
    }
    for b in blocks {
        inline_calls_in_block(
            body,
            b,
            candidates,
            runs,
            frame,
            type_table,
            inlined_funcs,
            labels,
            site,
        );
    }
}

#[cfg(test)]
mod cast_cost_tests {
    use super::cast_emits_instruction;
    use crate::tir::TypeId;
    use crate::type_table::TypeTable;

    fn emits(from: TypeId, to: TypeId) -> bool {
        cast_emits_instruction(&TypeTable::new(), from, to)
    }

    #[test]
    fn a_cast_within_one_wasm_shape_emits_nothing() {
        // The chain `char::eq_ignore_ascii_case` folds in: all i32, all free.
        assert!(!emits(TypeTable::CHAR, TypeTable::U32));
        assert!(!emits(TypeTable::U8, TypeTable::CHAR));
        assert!(!emits(TypeTable::BOOL, TypeTable::U32));
        assert!(!emits(TypeTable::U32, TypeTable::I32));
        assert!(!emits(TypeTable::I32, TypeTable::CHAR));
    }

    #[test]
    fn a_cast_across_wasm_shapes_emits_a_conversion() {
        assert!(emits(TypeTable::I32, TypeTable::I64));
        assert!(emits(TypeTable::I64, TypeTable::I32));
        assert!(emits(TypeTable::U32, TypeTable::F64));
        assert!(emits(TypeTable::F64, TypeTable::I32));
        assert!(emits(TypeTable::F32, TypeTable::F64));
    }

    #[test]
    fn a_narrowing_below_i32_emits_its_mask() {
        // `truncate_to_sub_i32` masks or sign-extends these even though the
        // source already sits in an i32.
        assert!(emits(TypeTable::I32, TypeTable::U8));
        assert!(emits(TypeTable::I32, TypeTable::I8));
        assert!(emits(TypeTable::CHAR, TypeTable::U16));
        assert!(emits(TypeTable::U32, TypeTable::I16));
    }

    #[test]
    fn a_shape_the_walk_cannot_read_stays_charged() {
        // Narrowing the estimate is only safe where the shape is known; `v128`
        // and the unit type are not scalars this classifies.
        assert!(emits(TypeTable::V128, TypeTable::V128));
        assert!(emits(TypeTable::UNIT, TypeTable::I32));
    }
}
