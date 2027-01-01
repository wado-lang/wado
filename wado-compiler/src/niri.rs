//! NIR Interpreter (niri): a compile-time partial evaluator over the arena
//! `Body`, reducing what it can and leaving a residual otherwise. Reduction is
//! monotone and idempotent. Each submodule answers one question — `lattice`,
//! `frame`, `rewrite`, `trackability`, `pattern`, `place`, `region`, `callee`.
//! What it can evaluate: `docs/wep-2026-04-27-nir-interpreter.md`.

use std::rc::Rc;

use crate::const_eval::Value;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::nir::{FuncCell, FuncId, NirBinaryOp, NirFunction, NirUnaryOp};
use crate::nir_arena::{
    BlockId, BlockNode, Body, ExprId, ExprKind, ExprNode, LocalSet, NodeRef, Operand, PatId,
    PatKind, StmtId, StmtKind, StmtNode,
};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::parallel::Executor;
use crate::primitive::PrimitiveType;
use crate::rarity::Mark;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::{compiler_trace, nir_arena};

/// Three-state lattice over compile-time evaluation results, ordered
/// `Unevaluated` ⊑ `Const(v)` ⊑ `NonConst` — the SCCP lattice with
/// `Unevaluated` as Bottom and `NonConst` as Top.
///
/// Three states rather than `Option<Value>`: one `None` for both "not computed
/// yet" and "known not to be a constant" cannot say whether a re-attempt would
/// succeed, which makes memoization unsound.
#[derive(Debug, Clone, PartialEq)]
pub enum Lattice {
    /// No information yet. Default for un-bound locals and for node kinds the
    /// engine does not evaluate.
    Unevaluated,
    /// Provably reduces to this value, with no trap or effect on the way: every
    /// consumer may delete the node that denotes it.
    Const(Value),
    /// Cannot be a reusable constant: a `let mut` binding, a runtime-only
    /// result, or a fold over `NonConst` operands.
    NonConst,
}

impl Lattice {
    /// The value when `Const`, else `None`. Pattern-match the variant instead
    /// where the `Unevaluated` / `NonConst` distinction matters.
    ///
    /// Owned rather than borrowed, and that is not the copy it reads as: a
    /// [`Value`] keeps its aggregate and sequence backings behind `Rc`, so the
    /// clone is a refcount bump whatever the value's size. There is no
    /// borrowing variant because there would be nothing to win by it.
    #[must_use]
    pub fn as_const(&self) -> Option<Value> {
        match self {
            Self::Const(v) => Some(v.clone()),
            Self::Unevaluated | Self::NonConst => None,
        }
    }

    /// The SCCP join over `Unevaluated ⊑ Const(v) ⊑ NonConst`, used to merge
    /// the arms of a branch whose condition is not constant.
    ///
    /// An `Unevaluated` arm contributes nothing, which is the infeasible-edge
    /// rule: it is only sound where that arm really is unreachable, so a
    /// reachable one is promoted before it gets here (see
    /// `arm_lattice_for_feasible_join`).
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unevaluated, x) | (x, Self::Unevaluated) => x,
            (Self::NonConst, _) | (_, Self::NonConst) => Self::NonConst,
            (Self::Const(a), Self::Const(b)) if a.denotes_same(&b) => Self::Const(a),
            (Self::Const(_), Self::Const(_)) => Self::NonConst,
        }
    }
}

/// The builtins the engine evaluates. An element read or write reaches NIR as
/// a call to one of these, not as an `Index` node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtfeBuiltin {
    ArrayGet,
    ArrayLen,
    ArrayNew,
    ArraySet,
    ArrayCopy,
    ArrayClonePrefix,
    /// `array_release`: reading a released slot yields an unspecified value of
    /// its type, so the interpreter may leave the elements in place.
    ArrayRelease,
    /// A rarity marker: `cold_path`, `unlikely_path` or `cold_code`.
    RarityMarker,
    Select,
    I32AsChar,
    /// `f32_is_nan` and `f64_is_nan`, IEEE's NaN test, which no operator
    /// spells under the float order.
    FloatIsNan,
    /// An `f32_ieee754_*` or `f64_ieee754_*` builtin: the comparison answered
    /// as IEEE 754 answers it rather than by the float order.
    Ieee754Comparison(NirBinaryOp),
    /// `heap_base`, carrying the address it is for this package.
    HeapBase(i32),
    /// `is_moved`: whether the place it reads holds the `null` a move wrote.
    IsMoved,
    /// `i32_clz` … `i64_popcnt`.
    BitCount(BitCount),
    /// `size_of::<T>()`, the bytes an `AnyBits` `T` takes in linear memory.
    SizeOf,
}

/// What an `i32_*` or `i64_*` bit counting builtin counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitCount {
    LeadingZeros,
    TrailingZeros,
    Ones,
}

impl BitCount {
    /// The count over `value`, a `Value::Int` of `prim`, as Wasm answers it.
    fn of(self, value: u64, prim: PrimitiveType) -> u64 {
        let width = match prim {
            PrimitiveType::I32 => 32,
            PrimitiveType::I64 => 64,
            _ => unreachable!("a bit counting builtin takes an i32 or an i64"),
        };
        // An i32 is held sign-extended; its count is over its own 32 bits.
        let bits = value & (u64::MAX >> (64 - width));
        let count = match self {
            Self::LeadingZeros => bits.leading_zeros() - (64 - width),
            Self::TrailingZeros => bits.trailing_zeros().min(width),
            Self::Ones => bits.count_ones(),
        };
        u64::from(count)
    }
}

impl CtfeBuiltin {
    /// Whether the builtin writes its first argument. A write is performed at
    /// statement position rather than folded, and only by a frame that owns
    /// the place it lands in.
    fn is_write(self) -> bool {
        match self {
            Self::ArraySet | Self::ArrayCopy => true,
            Self::ArrayGet
            | Self::ArrayLen
            | Self::ArrayNew
            | Self::ArrayClonePrefix
            | Self::ArrayRelease
            | Self::RarityMarker
            | Self::Select
            | Self::I32AsChar
            | Self::FloatIsNan
            | Self::Ieee754Comparison(_)
            | Self::HeapBase(_)
            | Self::IsMoved
            | Self::BitCount(_)
            | Self::SizeOf => false,
        }
    }
}

/// Which sequence builtin each callee id is, for the ids that are one.
pub type CtfeBuiltinMap = IndexMap<CalleeKey, CtfeBuiltin>;

/// Identity of a module-scope global, as `ExprKind::GlobalVarGet` names one.
pub type GlobalKey = (ModuleSource, String);

/// Lattice values for module-scope globals, built once per pass by reducing
/// each non-`mut` global's initializer. A mutable global is recorded
/// [`Lattice::NonConst`]; an absent key reads as [`Lattice::Unevaluated`], the
/// same convention as an un-bound local.
pub type GlobalEnv = IndexMap<GlobalKey, Lattice>;

/// Globals whose every read is the tail of a `{ G = v; G }` block, so folding a
/// region carrying one deletes the store and the only read it serves together.
///
/// A property, not a count: inlining copies the pair, so two sites are as safe
/// as one, and a global read anywhere else would be left reading `null`.
pub type MaterializingGlobals = IndexSet<GlobalKey>;

/// Known constant field values of module-scope globals, keyed by global then
/// field index. It knows fields no initializer shows — such as the length body
/// globalization records for a hoisted sequence.
pub type GlobalFieldEnv = IndexMap<GlobalKey, IndexMap<u32, Value>>;

/// Ceiling on total CTFE work, charged per call entry, statement, and loop
/// iteration. Reset per function so what one function spends cannot decide
/// whether the next one folds, and given back by a run that is abandoned, up to
/// [`MAX_REFUNDED_STEPS`].
pub const DEFAULT_STEP_BUDGET: u32 = 10_000;

/// Ceiling on the steps a function's abandoned runs are given back. Without it
/// a body of many loops, each too long to finish, spends a whole budget on
/// every one.
pub const MAX_REFUNDED_STEPS: u32 = 4 * DEFAULT_STEP_BUDGET;

mod callee;
mod frame;
mod lattice;
mod pattern;
mod place;
mod region;
mod rewrite;
mod shapes;
mod sharers;
mod trackability;

pub use callee::{Callee, CalleeKey, CalleeMap};
use pattern::PatternMatch;
pub use region::RegionRefusal;
pub(crate) use rewrite::guard_declares_locals;
pub use shapes::AggregateShapes;
pub(crate) use sharers::{ObjectSharers, Objects};
use trackability::{ArenaReads, ArenaReadsKey, Trackability};

/// Commit sink for niri's body rewrites, so one set of rewrites serves two
/// backends: [`BodySink`] over a throwaway CTFE body, and the optimize layer's
/// `EngineSink`, which keeps the real body's maps coherent.
pub trait EditSink {
    fn body(&self) -> &Body;
    /// Whether an edit through this sink reaches the program. A scratch body is
    /// read for the value it computes and then dropped, so what is written over
    /// it is never run and no rewrite there can be observed.
    fn edits_the_program(&self) -> bool;
    /// Whether something outside `e` may name one of `locals`: `false` only
    /// where nothing does. It spares a long body a walk at each fold.
    fn may_name_outside(&self, e: ExprId, locals: &IndexSet<u32>) -> bool;
    /// Replace `e`'s kind. The new kind's children must already be parented to
    /// `e` (literals have none); use [`EditSink::become_expr`] to move an
    /// existing node's content into `e`.
    fn replace_kind(&mut self, e: ExprId, kind: ExprKind);
    /// Promote `e` to the folded pure scalar `value`, reporting whether the edit
    /// was applied. An aggregate is declined — the
    /// pool models scalars only — as is every value on the scratch backend,
    /// whose reads recompute through the lattice and need no write-back.
    fn replace_with_value(&mut self, e: ExprId, value: Value) -> bool;
    /// Intern a constant into the function's value pool and return it as an
    /// operand. A scalar has no literal-node form, so a synthesized one in an
    /// operand position goes through the pool.
    fn const_operand(&mut self, kind: ValueKind, type_id: TypeId) -> Operand;
    /// Make `dst` take `src`'s content (`dst` becomes `src`).
    fn become_expr(&mut self, dst: ExprId, src: ExprId);
    /// Redirect `e`'s slot to a value already in the pool, reporting whether the
    /// edit was applied. [`EditSink::become_expr`]'s counterpart for a rewrite
    /// whose surviving operand is promoted and so has no node to move; declined
    /// on the scratch backend, which writes nothing back.
    fn redirect_to_value(&mut self, e: ExprId, v: ValueId) -> bool;
    fn alloc_expr(&mut self, kind: ExprKind, type_id: TypeId, span: Span) -> ExprId;
    fn alloc_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId;
    fn alloc_block(&mut self, stmts: Vec<StmtId>, span: Span) -> BlockId;
    fn set_block_stmts(&mut self, block: BlockId, stmts: Vec<StmtId>);
}

/// In-place [`EditSink`] over a raw `Body`. Used for CTFE scratch reduction,
/// where the body is discarded after the value is read, so duplicated child
/// references and stale parent links do not matter.
pub struct BodySink<'a> {
    pub body: &'a mut Body,
}

impl EditSink for BodySink<'_> {
    fn body(&self) -> &Body {
        self.body
    }
    fn edits_the_program(&self) -> bool {
        false
    }
    fn may_name_outside(&self, _e: ExprId, _locals: &IndexSet<u32>) -> bool {
        true
    }
    fn replace_kind(&mut self, e: ExprId, kind: ExprKind) {
        self.body.exprs[e].kind = kind;
    }
    fn replace_with_value(&mut self, _e: ExprId, _value: Value) -> bool {
        false
    }
    fn const_operand(&mut self, kind: ValueKind, type_id: TypeId) -> Operand {
        Operand::Value(self.body.values.alloc_unshared(kind, type_id))
    }
    fn become_expr(&mut self, dst: ExprId, src: ExprId) {
        let node = self.body.exprs[src].clone();
        self.body.exprs[dst] = node;
    }
    fn redirect_to_value(&mut self, _e: ExprId, _v: ValueId) -> bool {
        false
    }
    fn alloc_expr(&mut self, kind: ExprKind, type_id: TypeId, span: Span) -> ExprId {
        self.body.exprs.push(ExprNode {
            kind,
            type_id,
            span,
        })
    }
    fn alloc_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
        self.body.stmts.push(StmtNode { kind, span })
    }
    fn alloc_block(&mut self, stmts: Vec<StmtId>, span: Span) -> BlockId {
        self.body.blocks.push(BlockNode { stmts, span })
    }
    fn set_block_stmts(&mut self, block: BlockId, stmts: Vec<StmtId>) {
        self.body.blocks[block].stmts = stmts;
    }
}

/// The [`CalleeMap`] over every function in `project` a compile-time frame can
/// run. Its handles alias `project.functions`, so rebuilding it every optimizer
/// iteration costs only refcount bumps, except for the functions `frozen`
/// picks: a sweep about to rewrite those reads them as they stand now, from a
/// copy taken on `exec`'s threads (WEP: Parallel Optimizer).
pub(crate) fn build_callee_map(
    project: &NirPackage,
    exec: &Executor,
    frozen: impl Fn(FuncId) -> bool + Sync + Send,
) -> CalleeMap {
    let entries = exec.filter_map(&project.functions, |func_rc| {
        let func = func_rc.borrow();
        if !is_ctfe_runnable(&func) {
            return None;
        }
        let id = func.id?;
        let handle = if frozen(id) {
            FuncCell::new(func.clone())
        } else {
            func_rc.clone()
        };
        drop(func);
        Some((id, Callee::new(handle)))
    });
    entries.into_iter().collect()
}

/// Which callee ids are the builtins the engine evaluates.
pub(crate) fn build_ctfe_builtin_map(project: &NirPackage) -> CtfeBuiltinMap {
    let mut map = CtfeBuiltinMap::default();
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        let Some(id) = func.id else {
            continue;
        };
        let Some(intrinsic) = func.intrinsic() else {
            continue;
        };
        let builtin = match intrinsic {
            Intrinsic::ArrayGetValue => CtfeBuiltin::ArrayGet,
            Intrinsic::ArrayLen => CtfeBuiltin::ArrayLen,
            Intrinsic::ArrayNew => CtfeBuiltin::ArrayNew,
            Intrinsic::ArraySet => CtfeBuiltin::ArraySet,
            Intrinsic::ArrayCopy | Intrinsic::ArrayMove => CtfeBuiltin::ArrayCopy,
            Intrinsic::ArrayClonePrefix => CtfeBuiltin::ArrayClonePrefix,
            Intrinsic::ArrayRelease => CtfeBuiltin::ArrayRelease,
            _ if Mark::of_intrinsic(intrinsic).is_some() => CtfeBuiltin::RarityMarker,
            Intrinsic::Select => CtfeBuiltin::Select,
            Intrinsic::I32AsChar => CtfeBuiltin::I32AsChar,
            Intrinsic::F32IsNan | Intrinsic::F64IsNan => CtfeBuiltin::FloatIsNan,
            Intrinsic::HeapBase => CtfeBuiltin::HeapBase(project.heap_base()),
            Intrinsic::SizeOf => CtfeBuiltin::SizeOf,
            Intrinsic::IsMoved => CtfeBuiltin::IsMoved,
            Intrinsic::I32Clz | Intrinsic::I64Clz => CtfeBuiltin::BitCount(BitCount::LeadingZeros),
            Intrinsic::I32Ctz | Intrinsic::I64Ctz => CtfeBuiltin::BitCount(BitCount::TrailingZeros),
            Intrinsic::I32Popcnt | Intrinsic::I64Popcnt => CtfeBuiltin::BitCount(BitCount::Ones),
            Intrinsic::F32Ieee754Eq | Intrinsic::F64Ieee754Eq => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::Eq)
            }
            Intrinsic::F32Ieee754Ne | Intrinsic::F64Ieee754Ne => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::NotEq)
            }
            Intrinsic::F32Ieee754Lt | Intrinsic::F64Ieee754Lt => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::Lt)
            }
            Intrinsic::F32Ieee754Le | Intrinsic::F64Ieee754Le => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::LtEq)
            }
            Intrinsic::F32Ieee754Gt | Intrinsic::F64Ieee754Gt => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::Gt)
            }
            Intrinsic::F32Ieee754Ge | Intrinsic::F64Ieee754Ge => {
                CtfeBuiltin::Ieee754Comparison(NirBinaryOp::GtEq)
            }
            _ => continue,
        };
        map.insert(id, builtin);
    }
    map
}

/// Whether a compile-time frame can run `func`'s body: pure, and concrete —
/// `type_params` and `impl_type_params` empty, since CTFE runs after
/// monomorphization.
///
/// Neither `inline_hint` nor retention is consulted: where a body is placed
/// says nothing about compile-time knowability, and a retaining callee still
/// runs for the writes it performs — `run_call` refuses only its result.
#[must_use]
pub fn is_ctfe_runnable(func: &NirFunction) -> bool {
    func.effects.is_empty()
        && func.body.is_some()
        && !func.is_cm_binding
        && !func.is_cm_export
        && !func.is_async
        && func.task_return_type.is_none()
        && func.type_params.is_empty()
        && func.impl_type_params.is_empty()
}

/// Whether `func`'s call can be replaced by the value it computes: runnable,
/// and producing a value at all.
///
/// Strictly stronger than [`is_ctfe_runnable`], which the [`CalleeMap`] gates
/// on: a frame runs a unit callee for the writes it performs, so requiring a
/// value there would refuse work the frame does. This is what a caller asks
/// when it wants to hold the result.
///
/// Retention is not consulted, for the reason [`is_ctfe_runnable`] gives. What
/// a retaining callee threatens is a result that embeds the retained
/// reference, and the frame tests for that before it runs one.
#[must_use]
pub fn is_ctfe_eligible(func: &NirFunction) -> bool {
    is_ctfe_runnable(func) && func.result() != TypeTable::UNIT
}

/// The globals stored in one place and read only under it. One derivation for
/// the fold and the remark alike, which must agree on what a store means.
#[must_use]
pub fn materializing_globals(project: &NirPackage, exec: &Executor) -> MaterializingGlobals {
    enum Step {
        Enter(NodeRef),
        /// Leave the blocks claimed since the enclosing set was this deep.
        Leave(usize),
    }

    /// One body's claims, in the order its walk made them, and the globals it
    /// mentions outside a claim.
    #[derive(Default)]
    struct Found {
        claimed: Vec<GlobalKey>,
        loose: Vec<GlobalKey>,
    }

    let visit = |body: &Body| {
        let mut found = Found::default();
        let mut enclosing: Vec<GlobalKey> = Vec::new();
        let mut stack = vec![Step::Enter(NodeRef::Block(body.root()))];
        while let Some(step) = stack.pop() {
            let node = match step {
                Step::Leave(depth) => {
                    enclosing.truncate(depth);
                    continue;
                }
                Step::Enter(node) => node,
            };
            if let NodeRef::Block(b) = node {
                let stored = region::materialized_globals(body, b);
                if !stored.is_empty() {
                    stack.push(Step::Leave(enclosing.len()));
                    for key in stored {
                        // A second store under a block that already claims the
                        // key stores it twice over: the inner one could leave
                        // with its own block while the outer block's readers
                        // stay, and read the first store's value.
                        if enclosing.contains(&key) {
                            found.loose.push(key.clone());
                        }
                        found.claimed.push(key.clone());
                        enclosing.push(key);
                    }
                }
            }
            // A mention of some *other* global inside a claiming block is a
            // plain read, so the claim says nothing about it.
            if let NodeRef::Expr(e) = node
                && let Some(key) = region::global_mention(body, e)
                && !enclosing.contains(&key)
            {
                found.loose.push(key);
            }
            body.for_each_child(node, |c| stack.push(Step::Enter(c)));
        }
        found
    };
    let per_function = exec.map(&project.functions, |func_rc| {
        func_rc
            .borrow()
            .body
            .as_ref()
            .map(visit)
            .unwrap_or_default()
    });
    let per_global = project
        .globals
        .iter()
        .filter_map(|global| Some(visit(global.init.declared()?.body())));
    let mut claimed = MaterializingGlobals::default();
    let mut loose: IndexSet<GlobalKey> = IndexSet::default();
    for found in per_function.into_iter().chain(per_global) {
        claimed.extend(found.claimed);
        loose.extend(found.loose);
    }
    claimed.retain(|key| !loose.contains(key));
    claimed
}

/// A region-shaped block and what a frame would need to run it. Reaching no
/// outer local and meeting no refusal means it denotes a constant, whether or
/// not the engine reached one.
pub struct RegionQuery {
    pub expr: ExprId,
    /// Reads a local declared outside the block, so it is not a constant at all.
    pub reads_outer: bool,
    /// Writes one, which marks it as part of a larger region rather than one of
    /// its own.
    pub writes_outer: bool,
    pub refusal: Option<RegionRefusal>,
    /// The callees no frame could run, so a reporter can tell one whose result
    /// the run decides from one the engine merely lacks.
    pub unrunnable_callees: Vec<FuncId>,
}

/// Every region-shaped block in `body`, in walk order, for a caller reporting on
/// regions rather than running them. It asks what the fold asks, so a remark
/// never decides region shape for itself.
#[must_use]
pub fn region_queries(
    body: &Body,
    callees: &CalleeMap,
    ctfe_builtins: &CtfeBuiltinMap,
    materializing: &MaterializingGlobals,
    type_table: &TypeTable,
) -> Vec<RegionQuery> {
    let facts = ProgramFacts {
        callees: Some(callees),
        ctfe_builtins: Some(ctfe_builtins),
        globals: None,
        global_fields: None,
        materializing: Some(materializing),
        shapes: None,
    };
    let mut out = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(e) = node
            && let Some((block, _)) = region::region_shape(body, e, type_table)
        {
            let needs = region::region_needs(body, block, facts, type_table);
            out.push(RegionQuery {
                expr: e,
                reads_outer: !needs.free_reads.is_empty(),
                writes_outer: !needs.outer_writes.is_empty(),
                refusal: needs.refusal,
                unrunnable_callees: needs.unrunnable_callees,
            });
        }
    });
    out
}

/// Everything the engine knows about the body it is walking, which is
/// per-function, so entering a body means replacing the whole group and leaving
/// one means putting it back. Grouped rather than swapped field by field: a
/// compile-time frame exchanges all of it at once, and a member restored out of
/// step with its siblings would let one body read another's locals.
///
/// Most of it is keyed by local index; the two memos at the end are keyed by
/// `ExprId`, and both belong to the body those ids index — which is what makes
/// swapping the group wholesale the only sound way to enter a frame.
#[derive(Default)]
struct FrameState {
    /// Lattice values for the `let`-bound locals of the body being walked. An
    /// absent local reads as [`Lattice::Unevaluated`].
    env: IndexMap<u32, Lattice>,
    /// Locals a `let` bound to `&GLOBAL`, with the statement that bound each
    /// one so a read through the alias can re-derive the fact rather than
    /// trust it. Nothing about a body identifies it across an in-place fold —
    /// the arena grows as nodes are interned — so the witness is the binding
    /// itself, which a different body does not carry at that id.
    ref_global_aliases: IndexMap<u32, (StmtId, GlobalKey)>,
    /// Locals a frame's `let` bound to a reference to a local place, resolved
    /// to that place — flattened at record time, so a chain never
    /// needs chasing. Reads through one project the place's current value and
    /// writes land in it, which is what keeps a reference from copying its
    /// referent.
    /// Populated only during frame execution; empty everywhere else.
    place_aliases: IndexMap<u32, (u32, Vec<u32>)>,
    /// The place each array alias ([`place::is_array_place`]) was bound over.
    /// A store replacing the array there leaves the local holding the old one,
    /// which the frame has no value for: the alias leaves
    /// [`Self::place_aliases`] until a reload binds the local to the place again.
    array_aliases: IndexMap<u32, (u32, Vec<u32>)>,
    /// Fields a frame's `let` bound to a `&mut` over a local place, keyed by the
    /// local and the path to the field, and resolved as [`Self::place_aliases`]
    /// are. The aggregate holds a placeholder there, so neither the field nor
    /// anything enclosing it reads as a value; a read or a write through the
    /// field reaches the place.
    place_fields: IndexMap<(u32, Vec<u32>), (u32, Vec<u32>)>,
    /// Locals this frame bound to a reference, mapped to the local the referent
    /// lives in — `&mut xs[i]` reduces to a reference to an accessor result, which
    /// still names `xs` — or `None` where it resolved to nothing nameable.
    ref_roots: IndexMap<u32, Option<u32>>,
    /// The body's [`aggregate_safe_locals`] — the only locals that may bind an
    /// aggregate constant. An unpopulated set refuses every aggregate binding.
    aggregate_locals: LocalSet,
    /// The body's unshared locals — the ones whose single read may be written
    /// over with a literal, nothing else reaching the object it yields.
    unshared_locals: LocalSet,
    /// Locals a compile-time frame cannot track — see [`clobbered_locals`].
    /// Empty outside a frame.
    ctfe_clobbered: LocalSet,
    /// The body's [`Trackability::const_views`] — the locals naming storage
    /// nothing writes, so a value read off one can outlive the read.
    const_views: LocalSet,
    /// The body's [`Trackability::unwritten`]: storage nothing writes after its
    /// one binding.
    unwritten: LocalSet,
    /// See [`Interpreter::shared_by`].
    shared_writes: IndexMap<NodeRef, Vec<u32>>,
    alias_classes: AliasClasses,
    /// What this frame folded a node to, read back by
    /// [`Interpreter::expr_to_lattice`]. Load-bearing on both backends: the
    /// scratch body promotes nothing, and on a real body the committing rewrite
    /// consumes the node that produced the value, so an enclosing fold has
    /// nowhere else to read it. Cleared wherever the environment restarts.
    scratch_folds: IndexMap<ExprId, Value>,
    /// Regions writing no outer local whose run this frame already attempted
    /// and abandoned. A seed's value is fixed for the frame's flow, so a failed
    /// run stays failed and re-running it would re-pay the body copy at every
    /// visit. A region writing an outer local starts from what that local holds
    /// on entry, which is not fixed, so its failure is not recorded. Cleared
    /// with [`Self::scratch_folds`] wherever the environment restarts.
    ///
    /// Unlike [`Self::scratch_folds`] this records no value, so it is kept on
    /// the real body too: the worst an entry left over from a rewritten node
    /// can cost is a fold nobody attempts.
    region_misses: IndexSet<ExprId>,
    /// What a materializing store bound in this frame, read back by the
    /// `GlobalVarGet` it was emitted for. Per frame, like every other binding
    /// here: the store and its reader are one block, so neither outlives the
    /// frame that ran them.
    materialized: IndexMap<GlobalKey, Value>,
    /// See [`Trackability::reassigned`]. Read when a `let mut` binds a reference,
    /// to tell a binding that can be displaced from one that cannot.
    reassigned: LocalSet,
    /// Pairs of places a store left holding one handle on an array or a
    /// struct (`Interpreter::names_shared_object`): the frame holds
    /// each by value, so a write landing on one leaves the other stale. The
    /// write unbinds the other's local. Rebinding a local ends its pairs, see
    /// [`FrameState::retire_twins`].
    handle_twins: Vec<[(u32, Vec<u32>); 2]>,
    /// The locals bound from outside the frame: a call's parameters, a region's
    /// free reads. A shared handle one holds is the caller's too, which no
    /// write-back carries, so a write reaching it through a twin is refused.
    seeded: IndexSet<u32>,
}

/// What the engine knows beyond the body in front of it. Every field is
/// optional and every absence costs folds rather than correctness: no callee map
/// leaves a `Call` [`Lattice::Unevaluated`], no global env leaves a
/// `GlobalVarGet` so, and so on. The compiler runs the engine both with the
/// program-wide view and with only what running a call needs.
#[derive(Default, Clone, Copy)]
pub(crate) struct ProgramFacts<'a> {
    pub(crate) callees: Option<&'a CalleeMap>,
    pub(crate) ctfe_builtins: Option<&'a CtfeBuiltinMap>,
    globals: Option<&'a GlobalEnv>,
    global_fields: Option<&'a GlobalFieldEnv>,
    materializing: Option<&'a MaterializingGlobals>,
    shapes: Option<&'a AggregateShapes>,
}

impl ProgramFacts<'_> {
    /// Whether a store to this global materializes a value for its own reader.
    /// Without the fact installed, no store does — absence costs folds, not
    /// correctness.
    pub(crate) fn materializes(&self, key: &GlobalKey) -> bool {
        self.materializing.is_some_and(|m| m.contains(key))
    }

    /// Whether this global holds one value the whole program through — declared
    /// immutable, and neither written nor handed to a writer. Without the fact
    /// installed, none does.
    pub(crate) fn global_is_const(&self, key: &GlobalKey) -> bool {
        self.globals
            .is_some_and(|g| matches!(g.get(key), Some(Lattice::Const(_))))
    }

    /// The builtin a call to `func_id` performs, if the engine knows it.
    pub(crate) fn builtin(&self, func_id: &FuncId) -> Option<CtfeBuiltin> {
        self.ctfe_builtins.and_then(|m| m.get(func_id)).copied()
    }
}

/// Partial evaluator over the arena `Body`.
pub struct Interpreter<'a> {
    type_table: &'a TypeTable,
    frame: FrameState,
    facts: ProgramFacts<'a>,
    /// Hard ceiling on CTFE work before bailing. On zero, further attempts
    /// return `Unevaluated`.
    step_budget: u32,
    /// What is left of [`MAX_REFUNDED_STEPS`].
    refundable_steps: u32,
    /// How many runs are in progress, one inside another.
    run_depth: u32,
    /// The callees whose bodies the engine is currently evaluating, in entry
    /// order. A `Call` to a key already on the stack reports `Unevaluated`
    /// immediately, so direct (`f → f`) and indirect (`f → g → f`) recursion
    /// terminate without consuming budget. The `RefCell` borrow guard cannot
    /// serve this role, since it permits concurrent immutable borrows.
    call_stack: Vec<CalleeKey>,
    /// Runs this walk abandoned. A run is a function of these three alone — a
    /// frame starts empty and the rest is fixed for the pass — so a failed one
    /// stays failed, and re-running it re-pays a whole-body copy for the same
    /// refusal. A run inside another that ended for want of steps is left out:
    /// it had only what the outer one left it.
    call_misses: Vec<CallMiss>,
    /// [`ArenaReads::of`] the bodies trackability last read, by
    /// [`ArenaReads::key`], which a frame's copy of a body shares with its
    /// source until the run writes it. Installing either fact `ArenaReads::of`
    /// reads clears it.
    arena_reads: Vec<(ArenaReadsKey, Rc<ArenaReads>)>,
}

/// Ceiling on remembered [`Interpreter::arena_reads`]; the list is scanned
/// linearly. Dropping one costs a recomputation, never an answer.
const MAX_ARENA_READS: usize = 8;

struct CallMiss {
    callee: CalleeKey,
    may_write: bool,
    args: Vec<Value>,
}

/// Ceiling on remembered misses; the list is scanned linearly. Dropping one
/// costs a re-run, never an answer.
const MAX_CALL_MISSES: usize = 64;

fn let_ref_global(body: &Body, stmt: &StmtKind) -> Option<(u32, GlobalKey)> {
    let StmtKind::Let {
        local_index,
        value: Some(value),
        is_mut,
        ..
    } = stmt
    else {
        return None;
    };
    if *is_mut {
        return None;
    }
    let ve = value.as_expr()?;
    let ExprKind::Unary {
        op: NirUnaryOp::Ref,
        expr,
    } = &body.exprs[ve].kind
    else {
        return None;
    };
    let ge = expr.as_expr()?;
    let ExprKind::GlobalVarGet {
        module_source,
        name,
    } = &body.exprs[ge].kind
    else {
        return None;
    };
    Some((*local_index, (module_source.clone(), name.clone())))
}

/// What running a call left behind: the value it returned, and what each `&mut`
/// parameter holds at return, paired with the caller place it belongs in.
struct CallRun {
    result: Lattice,
    writes: Vec<(u32, Vec<u32>, Value)>,
}

impl<'a> Interpreter<'a> {
    #[must_use]
    pub fn new(type_table: &'a TypeTable) -> Self {
        Self {
            type_table,
            frame: FrameState::default(),
            facts: ProgramFacts::default(),
            step_budget: DEFAULT_STEP_BUDGET,
            refundable_steps: MAX_REFUNDED_STEPS,
            run_depth: 0,
            call_stack: Vec::new(),
            call_misses: Vec::new(),
            arena_reads: Vec::new(),
        }
    }

    /// Least recently used first out: a scratch copy a run has written is
    /// never asked for again, and must not push out a callee asked for on
    /// every call.
    fn arena_reads(&mut self, body: &Body) -> Rc<ArenaReads> {
        let key = ArenaReads::key(body);
        let entry = if let Some(at) = self.arena_reads.iter().position(|(k, _)| *k == key) {
            self.arena_reads.remove(at)
        } else {
            if self.arena_reads.len() == MAX_ARENA_READS {
                self.arena_reads.remove(0);
            }
            let reads = ArenaReads::of(body, self.facts.callees, self.facts.ctfe_builtins);
            (key, Rc::new(reads))
        };
        let reads = Rc::clone(&entry.1);
        self.arena_reads.push(entry);
        reads
    }

    #[must_use]
    pub fn type_table(&self) -> &'a TypeTable {
        self.type_table
    }

    fn call_missed(&self, callee: CalleeKey, may_write: bool, args: &[Value]) -> bool {
        self.call_misses
            .iter()
            .any(|miss| miss.callee == callee && miss.may_write == may_write && miss.args == args)
    }

    fn record_call_miss(&mut self, callee: CalleeKey, may_write: bool, args: Vec<Value>) {
        if self.call_misses.len() < MAX_CALL_MISSES {
            self.call_misses.push(CallMiss {
                callee,
                may_write,
                args,
            });
        }
    }

    /// Install the [`CalleeMap`]. Without it, every `Call` node remains
    /// [`Lattice::Unevaluated`] — the engine has no body to look up.
    pub fn with_callees(&mut self, callees: &'a CalleeMap) -> &mut Self {
        self.facts.callees = Some(callees);
        self.arena_reads.clear();
        self
    }

    /// Install the sequence-builtin lookup. Without it, an element or length
    /// read stays opaque.
    pub fn with_ctfe_builtins(&mut self, ctfe_builtins: &'a CtfeBuiltinMap) -> &mut Self {
        self.facts.ctfe_builtins = Some(ctfe_builtins);
        self.arena_reads.clear();
        self
    }

    /// Install the [`GlobalEnv`]. Without it, every `GlobalVarGet` node remains
    /// [`Lattice::Unevaluated`] — the engine has no initializer lattice to look
    /// up.
    pub fn with_globals(&mut self, globals: &'a GlobalEnv) -> &mut Self {
        self.facts.globals = Some(globals);
        self
    }

    /// Install the [`MaterializingGlobals`] set. Without it, a region carrying
    /// any global store is refused.
    pub fn with_materializing_globals(
        &mut self,
        materializing: &'a MaterializingGlobals,
    ) -> &mut Self {
        self.facts.materializing = Some(materializing);
        self
    }

    /// Install the declaration shapes. Without them, a struct or variant
    /// constant stays in the engine — writing one back needs field names and
    /// case indices the value does not carry.
    pub fn with_shapes(&mut self, shapes: &'a AggregateShapes) -> &mut Self {
        self.facts.shapes = Some(shapes);
        self
    }

    /// Install the [`GlobalFieldEnv`]. Without this,
    /// `FieldAccess(GlobalVarGet(_), _)` stays [`Lattice::Unevaluated`].
    /// Mirrors [`with_globals`](Self::with_globals).
    pub fn with_global_fields(&mut self, global_fields: &'a GlobalFieldEnv) -> &mut Self {
        self.facts.global_fields = Some(global_fields);
        self
    }

    /// Bind a block's leading `let`s into the frame, so the tail reads them as
    /// the constants they are. A global initializer arrives this way once its
    /// constructor is inlined (`elements = […]; List { repr: elements, … }`).
    ///
    /// Recording the aliasing analysis first is what lets [`Self::bind_local`]
    /// keep an unaliased `elements = […]` rather than demote it.
    pub fn bind_block_lets(&mut self, body: &nir_arena::Body, block: BlockId) {
        let stmts = body.blocks[block].stmts.clone();
        let Some((_, lets)) = stmts.split_last() else {
            return;
        };
        self.record_aggregate_locals(body);
        for stmt in lets {
            let StmtKind::Let {
                local_index, value, ..
            } = &body.stmts[*stmt].kind
            else {
                return;
            };
            self.enter_store(NodeRef::Stmt(*stmt));
            let lattice = match *value {
                Some(value) => self.operand_to_lattice(body, value),
                None => Lattice::Unevaluated,
            };
            self.bind_local(*local_index, lattice);
        }
    }

    /// Override the per-pass CTFE step budget (default
    /// [`DEFAULT_STEP_BUDGET`]).
    pub fn set_step_budget(&mut self, budget: u32) -> &mut Self {
        self.step_budget = budget;
        self
    }

    /// Install `state`, handing back what it displaced. Every per-local fact
    /// moves together, so there is no window in which one body's locals are
    /// read against another's — which is what a compile-time frame needs, and
    /// what makes leaving one a single statement that cannot be skipped.
    fn swap_frame(&mut self, state: FrameState) -> FrameState {
        std::mem::replace(&mut self.frame, state)
    }

    fn global_field(&self, key: &GlobalKey, field_index: u32) -> Lattice {
        self.facts
            .global_fields
            .and_then(|m| m.get(key))
            .and_then(|m| m.get(&field_index))
            .cloned()
            .map_or(Lattice::Unevaluated, Lattice::Const)
    }

    pub fn record_alias_classes(&mut self, classes: AliasClasses) {
        self.frame.alias_classes = classes;
    }

    /// Record which of `body`'s locals may bind an aggregate constant, and which
    /// ones nothing beyond their single read reaches. The driving visitor calls
    /// this once per function, next to [`Self::record_ref_global_aliases`].
    pub fn record_aggregate_locals(&mut self, body: &Body) {
        self.record_aggregate_locals_where(body, &|_| true);
    }

    /// [`Self::record_aggregate_locals`], where `calls_write` says whether some
    /// call of `body` may write an object that a value of a type reaches.
    pub fn record_aggregate_locals_where(
        &mut self,
        body: &Body,
        calls_write: &dyn Fn(TypeId) -> bool,
    ) {
        let arena = self.arena_reads(body);
        let track =
            Trackability::outside_frame(body, self.facts, &arena, self.type_table, calls_write);
        self.frame.aggregate_locals = track.aggregate_locals;
        self.frame.unshared_locals = track.unshared;
        self.frame.const_views = track.const_views;
        self.frame.unwritten = track.unwritten;
        self.frame.shared_writes = track.shared_writes.by_store;
    }

    /// The locals `store` leaves sharing an object that something writes under
    /// another of their names. What is known of one ends as the store starts:
    /// spelled out in the stored value, it would be an object of its own.
    pub fn shared_by(&self, store: NodeRef) -> &[u32] {
        self.frame
            .shared_writes
            .get(&store)
            .map_or(&[], Vec::as_slice)
    }

    /// Drop what is known of [`Self::shared_by`]. The walk calls this as it
    /// enters each `let` and assignment.
    pub fn enter_store(&mut self, store: NodeRef) {
        for local in self.shared_by(store).to_vec() {
            self.invalidate_held_object(local);
        }
    }

    /// Record which locals a `let` bound to `&GLOBAL`.
    ///
    /// An index more than one binder names keeps none, since nothing here orders
    /// two binders against each other. Pattern bindings count, since index reuse
    /// across a `let` and a match arm is real.
    pub fn record_ref_global_aliases(&mut self, body: &Body) {
        let mut aliases = IndexMap::default();
        let mut seen: IndexSet<u32> = IndexSet::default();
        let mut rebound: IndexSet<u32> = IndexSet::default();
        body.for_each_reachable_node(|node| {
            let bound = match node {
                NodeRef::Stmt(s) => {
                    let kind = &body.stmts[s].kind;
                    if let Some((local, key)) = let_ref_global(body, kind) {
                        aliases.insert(local, (s, key));
                    }
                    let StmtKind::Let { local_index, .. } = kind else {
                        return;
                    };
                    *local_index
                }
                NodeRef::Pat(p) => {
                    let PatKind::Binding { local_index, .. } = &body.pats[p].kind else {
                        return;
                    };
                    *local_index
                }
                NodeRef::Expr(_) | NodeRef::Block(_) => return,
            };
            if !seen.insert(bound) {
                rebound.insert(bound);
            }
        });
        aliases.retain(|local, _| !rebound.contains(local));
        self.frame.ref_global_aliases = aliases;
    }

    /// Record a lattice value for a `let`-bound local: [`Lattice::Const`] for an
    /// immutable binding whose RHS reduced, [`Lattice::NonConst`] for `let mut`
    /// or an RHS that did not, and for an aggregate
    /// [`Self::record_aggregate_locals`] could not prove unaliased. The binding
    /// displaces any place alias the index held, and never restores it.
    pub fn bind_local(&mut self, index: u32, lattice: Lattice) {
        self.frame.place_aliases.swap_remove(&index);
        self.frame.array_aliases.swap_remove(&index);
        self.frame.retire_twins(|root, _| root == index);
        self.frame.seeded.swap_remove(&index);
        self.frame.replace_place(index, &[]);
        self.frame
            .place_fields
            .retain(|(root, _), _| *root != index);
        let unbacked_aggregate = matches!(&lattice, Lattice::Const(v) if !v.is_scalar())
            && !self.frame.aggregate_locals.contains(index);
        let lattice = if unbacked_aggregate {
            compiler_trace!(
                "region_seed",
                "local {index} binds an aggregate the frame cannot track"
            );
            Lattice::NonConst
        } else {
            lattice
        };
        self.frame.env.insert(index, lattice);
    }

    /// The locals a match arm's pattern binds, with the values they take under
    /// a constant `scrutinee`. Empty unless the pattern definitely matches — an
    /// undecided pattern binds nothing knowable.
    #[must_use]
    pub fn arm_bindings(&self, body: &Body, scrutinee: Operand, pattern: PatId) -> PatBindings {
        let Lattice::Const(value) = self.operand_to_lattice(body, scrutinee) else {
            return PatBindings::new();
        };
        let mut binds = PatBindings::new();
        match self.pattern_matches(body, &value, pattern, &mut binds) {
            PatternMatch::Yes => binds,
            PatternMatch::No | PatternMatch::Unknown => PatBindings::new(),
        }
    }

    /// Install `binds` for the walk of one match arm. Pass the returned scope
    /// to [`Self::leave_arm`] to put the environment back.
    pub fn enter_arm(&mut self, binds: &PatBindings) -> ArmScope {
        let scope = ArmScope(
            binds
                .iter()
                .map(|(index, _)| (*index, self.frame.env.get(index).cloned()))
                .collect(),
        );
        for (index, value) in binds {
            self.bind_local(*index, Lattice::Const(value.clone()));
        }
        scope
    }

    /// The guard's value with `binds` in scope. The walker already reduced the
    /// guard there, so this is a read; scoping it again keeps the read from
    /// resolving a binding's index against whatever holds it outside the arm.
    fn guard_under_bindings(
        &mut self,
        body: &Body,
        guard: Operand,
        binds: &PatBindings,
    ) -> Option<bool> {
        let scope = self.enter_arm(binds);
        let value = self.operand_to_lattice(body, guard).as_const();
        self.leave_arm(scope);
        value.and_then(|v| v.as_bool())
    }

    pub fn leave_arm(&mut self, scope: ArmScope) {
        for (index, previous) in scope.0 {
            match previous {
                Some(lattice) => self.frame.env.insert(index, lattice),
                None => self.frame.env.swap_remove(&index),
            };
        }
    }

    /// Mark a local as definitely non-constant from this point on, as an
    /// `x = expr` assignment makes it. The new value is not tracked; only the
    /// prior binding is dropped.
    pub fn invalidate_local(&mut self, index: u32) {
        self.frame.env.insert(index, Lattice::NonConst);
    }

    /// Drop what a store into the object `local` names makes stale: the frame
    /// tracks values per local, not per object, so every local naming it loses
    /// its aggregate. A scalar in another local is that local's own copy, which
    /// the store does not reach.
    pub fn invalidate_object(&mut self, local: u32) {
        self.invalidate_local(local);
        for member in self.frame.alias_classes.members(local).to_vec() {
            self.invalidate_held_object(member);
        }
    }

    /// Drop what is known of the object `local` holds. A scalar, or the marker
    /// a move leaves, is no object.
    pub fn invalidate_held_object(&mut self, local: u32) {
        let holds_scalar = matches!(
            self.frame.env.get(&local),
            Some(Lattice::Const(value)) if value.is_scalar()
        );
        if !holds_scalar {
            self.invalidate_local(local);
        }
    }

    /// Drop what the frame holds for the storage `place` writes into.
    pub fn invalidate_place(&mut self, body: &Body, place: Operand) {
        let Some((root, _)) = self.frame_place_of(body, place) else {
            // A place no frame root names — through a call result, a global —
            // may still be reachable from a tracked local.
            self.invalidate_every_local();
            return;
        };
        // A write through a reference lands in its referent. `frame_place_of`
        // re-roots a reference taken over a place the frame can spell; `ref_roots`
        // names the local for one taken over an accessor result.
        if place::place_of(body, place).is_some_and(|(raw, _)| raw == root)
            && place_roots_at_reference(body, place, self.type_table)
        {
            match self.frame.ref_roots.get(&root).copied() {
                Some(Some(target)) => {
                    self.invalidate_object(target);
                    return;
                }
                Some(None) => {
                    self.invalidate_every_local();
                    return;
                }
                // A reference the frame never saw bound points outside it — a
                // parameter above all — so no tracked local holds its referent.
                None => {}
            }
        }
        self.invalidate_object(root);
    }

    /// Record the local holding what `index` refers to, clearing the entry
    /// where the binding is not a reference.
    pub fn record_ref_root(&mut self, index: u32, root: RefRoot) {
        match root {
            RefRoot::NotARef => self.frame.ref_roots.swap_remove(&index),
            RefRoot::Unrooted => self.frame.ref_roots.insert(index, None),
            RefRoot::Local(target) => self.frame.ref_roots.insert(index, Some(target)),
        };
    }

    /// Drop every tracked value: a write whose destination the frame cannot
    /// name may have landed in any of them.
    fn invalidate_every_local(&mut self) {
        for lattice in self.frame.env.values_mut() {
            *lattice = Lattice::NonConst;
        }
    }
}

/// The local holding what a `let` binding refers to, as
/// [`Interpreter::record_ref_root`] reads it. Also a lattice: two answers that
/// differ join to `Unrooted`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RefRoot {
    NotARef,
    /// A reference whose referent no tracked local holds.
    Unrooted,
    Local(u32),
}

/// Whether the place chain bottoms out at a reference — a write through it
/// reaches the referent, not the handle.
fn place_roots_at_reference(body: &Body, place: Operand, type_table: &TypeTable) -> bool {
    let Some(mut e) = place.as_expr() else {
        return false;
    };
    loop {
        match &body.exprs[e].kind {
            ExprKind::FieldAccess { expr: inner, .. }
            | ExprKind::Index { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::VariantPayload { expr: inner, .. }
            | ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
                expr: inner,
            } => match inner.as_expr() {
                Some(next) => e = next,
                None => return false,
            },
            _ => {
                return type_table.is_reference(body.exprs[e].type_id);
            }
        }
    }
}

/// Locals that may name one another's storage.
#[derive(Default, Clone, Debug)]
pub struct AliasClasses {
    root_of: IndexMap<u32, u32>,
    members_of: IndexMap<u32, Vec<u32>>,
}

impl AliasClasses {
    #[must_use]
    pub fn new(root_of: IndexMap<u32, u32>, members_of: IndexMap<u32, Vec<u32>>) -> Self {
        Self {
            root_of,
            members_of,
        }
    }

    /// The locals sharing `local`'s storage, itself included. Empty for a local
    /// no copy aliases.
    #[must_use]
    pub fn members(&self, local: u32) -> &[u32] {
        self.root_of
            .get(&local)
            .and_then(|root| self.members_of.get(root))
            .map_or(&[], Vec::as_slice)
    }
}

/// The locals a matched pattern binds, paired with the scrutinee sub-values
/// they take.
pub type PatBindings = Vec<(u32, Value)>;

/// The environment entries [`Interpreter::enter_arm`] displaced, restored by
/// [`Interpreter::leave_arm`].
pub struct ArmScope(Vec<(u32, Option<Lattice>)>);

#[cfg(test)]
mod tests {
    use super::{NirFunction, is_ctfe_eligible};
    use crate::module_source::ModuleSource;
    use crate::nir::{FunctionRef, NirParam, NirSignature};
    use crate::nir_arena::Body;
    use crate::token::Span;
    use crate::type_table::TypeTable;

    /// A runnable body-less-shaped callee made runnable: a value to return, and
    /// a parameter it keeps.
    fn retaining(returns: bool) -> NirFunction {
        let mut func = NirFunction::extern_stub(&FunctionRef {
            module_source: ModuleSource::default(),
            name: "keep".to_string(),
            monomorph_info: None,
            method_info: None,
        });
        func.body = Some(Body::empty());
        func.retains = vec!["p".to_string()];
        let param = NirParam::declared(
            "p".to_string(),
            TypeTable::I32,
            0,
            false,
            Span::default(),
            &TypeTable::new(),
        );
        func.signature = Some(NirSignature {
            params: vec![param],
            return_type: if returns {
                TypeTable::I32
            } else {
                TypeTable::UNIT
            },
        });
        func
    }

    #[test]
    fn retention_does_not_decide_ctfe_eligibility() {
        assert!(is_ctfe_eligible(&retaining(true)));
    }

    #[test]
    fn a_unit_callee_is_still_not_ctfe_eligible() {
        assert!(!is_ctfe_eligible(&retaining(false)));
    }
}
