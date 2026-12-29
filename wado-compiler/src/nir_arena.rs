//! NIR skeleton arena (Layer 1): a per-function body whose nodes live in
//! [`NodeMap`]s keyed by typed ids and reference their children by id, giving
//! the rewrite engine handles that survive in-place edits. This module owns the
//! representation, traversal, and cloning; the parent map, use index and edit
//! API sit on [`crate::nir_engine::Engine`]. See WEP 2026-06-05.

use std::cell::Cell;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use cranelift_entity::{EntityRef, entity_impl};

use crate::call_args::CallArgs;
use crate::canonical::CmCallTarget;
use crate::const_eval::{MAX_SEQ_ELEMENTS, Value, truncate_int};
use crate::hashmap;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::minted_name;
use crate::nir::{FuncId, NirBinaryOp, NirLiteralPattern, NirLocal, NirUnaryOp};
use crate::nir_value_graph::{ValueId, ValueKind, ValuePool};
use crate::nir_visitor::NirRefVisitor;
use crate::node_map::NodeMap;
use crate::pgo::Heat;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

/// An operand position in the skeleton — an expression's value, after operand
/// promotion. It is either a pure value living in the
/// function's [`ValuePool`] (literals, `Binary`, pure `Unary`, `Cast`, and the
/// `Local` / `FieldAccess` reads the graph resolves to a value), or an effectful
/// / control subtree kept in the skeleton (`Call`, allocation literals,
/// `If` / `Match` / `Block` value positions). Pure values no longer
/// occupy `ExprId` slots; the slot holds their `ValueId` directly.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Operand {
    /// A pure value in the function's [`ValuePool`].
    Value(ValueId),
    /// An effectful or control subtree kept in the skeleton.
    Expr(ExprId),
}

impl Operand {
    /// The skeleton subtree, if this operand is one. `None` for a promoted
    /// pure value (which has no `ExprId`).
    #[inline]
    pub fn as_expr(self) -> Option<ExprId> {
        match self {
            Operand::Expr(e) => Some(e),
            Operand::Value(_) => None,
        }
    }

    /// The promoted pure value, if this operand is one.
    #[inline]
    pub fn as_value(self) -> Option<ValueId> {
        match self {
            Operand::Value(v) => Some(v),
            Operand::Expr(_) => None,
        }
    }
}

impl From<ExprId> for Operand {
    #[inline]
    fn from(e: ExprId) -> Self {
        Operand::Expr(e)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExprId(u32);
entity_impl!(ExprId, "expr");

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StmtId(u32);
entity_impl!(StmtId, "stmt");

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(u32);
entity_impl!(BlockId, "block");

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PatId(u32);
entity_impl!(PatId, "pat");

/// A uniform handle to any arena node, used by the rewrite engine's worklist
/// and parent map. See `docs/wep-2026-06-05-nir-optimizer-architecture.md`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum NodeRef {
    Expr(ExprId),
    Stmt(StmtId),
    Block(BlockId),
    Pat(PatId),
}

/// A child slot of an arena node: an operand position — which may hold a
/// promoted value carrying no skeleton id — or a structural / non-operand id
/// child. [`Body::for_each_child`] and [`Body::for_each_operand`] are both
/// filters over this, so neither can miss a slot the other sees.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Operand(Operand),
    Node(NodeRef),
}

// As for `TirExpr`: a variant that grows the node is boxed instead.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ExprNode>() <= 128);

/// An expression node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExprNode {
    pub kind: ExprKind,
    pub type_id: TypeId,
    pub span: Span,
}

/// A statement node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StmtNode {
    pub kind: StmtKind,
    pub span: Span,
}

/// A block node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockNode {
    pub stmts: Vec<StmtId>,
    pub span: Span,
}

/// A pattern node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PatNode {
    pub kind: PatKind,
    pub span: Span,
}

/// A call argument with its parameter mutability flag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArenaCallArg {
    pub expr: Operand,
    pub is_mut: bool,
}

/// A struct-literal field.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArenaStructField {
    pub name: String,
    pub value: Operand,
    pub field_index: u32,
}

/// A match arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArmData {
    pub pattern: PatId,
    pub guard: Option<Operand>,
    pub body: Operand,
    pub span: Span,
}

/// A struct destructuring field.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArenaStructPatternField {
    pub field_name: String,
    pub field_index: u32,
    pub pattern: PatId,
}

/// A constant array given as the little-endian bytes of its elements.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackedData {
    pub bytes: Vec<u8>,
    pub elem: PrimitiveType,
}

impl PackedData {
    pub fn new(bytes: Vec<u8>, elem: PrimitiveType) -> Self {
        let width = elem
            .data_width()
            .unwrap_or_else(|| panic!("`{}` has no data width", elem.as_str()));
        assert!(
            bytes.len().is_multiple_of(width),
            "packed data is whole `{}` elements",
            elem.as_str()
        );
        Self { bytes, elem }
    }

    /// The bytes of a `u8` array, which is what a string or byte buffer holds.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        (self.elem == PrimitiveType::U8).then_some(self.bytes.as_slice())
    }

    pub fn len(&self) -> usize {
        self.bytes.len() / self.width()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn width(&self) -> usize {
        self.elem.data_width().expect("checked at construction")
    }

    /// The array as a compile-time sequence of `type_id`. `None` past
    /// [`MAX_SEQ_ELEMENTS`], and where an element is a NaN a `Value` cannot carry.
    pub fn to_value(&self, type_id: TypeId) -> Option<Value> {
        if self.len() > MAX_SEQ_ELEMENTS {
            return None;
        }
        let elements = self
            .element_bits()
            .map(|bits| self.element(bits))
            .collect::<Option<Vec<_>>>()?;
        Value::seq(type_id, elements)
    }

    /// Each element's bits, zero-extended.
    pub fn element_bits(&self) -> impl Iterator<Item = u64> + '_ {
        self.bytes.chunks_exact(self.width()).map(|chunk| {
            let mut raw = [0u8; 8];
            raw[..chunk.len()].copy_from_slice(chunk);
            u64::from_le_bytes(raw)
        })
    }

    /// The array `elements` spell, the inverse of [`Self::to_value`]. `None`
    /// where one is not a value of `elem`.
    pub fn from_values(elements: &[Value], elem: PrimitiveType) -> Option<Self> {
        let width = elem
            .data_width()
            .expect("a packed element has a data width");
        let mut bytes = Vec::with_capacity(elements.len() * width);
        for element in elements {
            let bits = match *element {
                Value::Int { value, prim } if prim == elem => value,
                Value::Float { value, prim } if prim == elem => match prim {
                    PrimitiveType::F32 => u64::from((value as f32).to_bits()),
                    PrimitiveType::F64 => value.to_bits(),
                    _ => unreachable!("a half is held as its bits"),
                },
                _ => return None,
            };
            bytes.extend_from_slice(&bits.to_le_bytes()[..width]);
        }
        Some(Self::new(bytes, elem))
    }

    fn element(&self, bits: u64) -> Option<Value> {
        let prim = self.elem;
        match prim {
            // A read keeps a NaN's bits exactly, and widening an f32 NaN to the
            // f64 a `Value` holds may quiet it.
            PrimitiveType::F32 => {
                let value = f32::from_bits(bits as u32);
                (!value.is_nan()).then(|| Value::Float {
                    value: f64::from(value),
                    prim,
                })
            }
            PrimitiveType::F64 => Some(Value::Float {
                value: f64::from_bits(bits),
                prim,
            }),
            _ => Some(Value::Int {
                value: truncate_int(bits, prim),
                prim,
            }),
        }
    }
}

/// Expression kinds: leaf data is stored inline, children by id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExprKind {
    /// Tombstone for an orphaned node: `become_expr` and the various
    /// move-out rewrites leave the vacated `ExprId` slot here. A `Dead` node
    /// has no parent and no children, so no analysis walk reaches it; it is
    /// reclaimed by DCE. (Distinct from the unit value, which is a pooled
    /// `ValueKind::Unit` operand.)
    Dead,
    PackedArray(PackedData),
    Local {
        index: u32,
        name: String,
    },
    GlobalVarGet {
        module_source: ModuleSource,
        name: String,
    },
    GlobalVarSet {
        module_source: ModuleSource,
        name: String,
        value: Operand,
    },
    Binary {
        left: Operand,
        op: NirBinaryOp,
        right: Operand,
    },
    Unary {
        op: NirUnaryOp,
        expr: Operand,
    },
    Assign {
        target: ExprId,
        value: Operand,
    },
    Cast {
        expr: Operand,
        target_type: TypeId,
    },
    Call {
        /// The sole callee reference: the canonical [`FuncId`](crate::nir::FuncId),
        /// stamped at `lower` ("born resolved"), non-optional so a call is never
        /// transiently unresolved. The callee's name / module / monomorph / method
        /// identity lives only in the function record at this id (`store[id]`); the
        /// call node carries no `FunctionRef`.
        func_id: FuncId,
        type_args: Vec<TypeId>,
        /// Arguments in the callee's parameter order, carried down from
        /// [`crate::tir::TirExprKind::Call`] with the receiver's meaning intact.
        args: CallArgs<ArenaCallArg>,
        /// The hottest a profile may price this call: the coolest site a splice
        /// carried it through, since the call's span still names the region it
        /// was written in. [`Heat::Hot`] where no splice lowered it.
        ceiling: Heat,
    },
    CmRawCall {
        target: Box<CmCallTarget>,
        args: Vec<Operand>,
    },
    FieldAccess {
        expr: Operand,
        field_index: u32,
        field_name: String,
    },
    Index {
        expr: Operand,
        index: Operand,
    },
    If {
        condition: Operand,
        then_branch: BlockId,
        else_branch: Option<BlockId>,
    },
    Match {
        expr: Operand,
        arms: Vec<ArmData>,
    },
    StructLiteral {
        struct_type: TypeId,
        fields: Vec<ArenaStructField>,
    },
    TupleLiteral {
        elements: Vec<Operand>,
    },
    ArrayLiteral {
        elements: Vec<Operand>,
    },
    IndirectCall {
        callee: Operand,
        args: Vec<Operand>,
        /// The [`ExprKind::Call::ceiling`] the call takes once it is direct.
        ceiling: Heat,
    },
    ClosureToCanonical {
        functor: Operand,
        functor_id: u32,
        target_fn_type: TypeId,
        closure_module: ModuleSource,
    },
    /// A case built with its payload. A case without one is a promoted
    /// [`ValueKind::UnitCase`].
    VariantConstruct {
        variant_type: TypeId,
        case_index: u32,
        case_name: String,
        payload: Operand,
    },
    EnumConstruct {
        enum_type: TypeId,
        case_index: u32,
        case_name: String,
    },
    /// NIR's only block expression. A block a `break` never names carries a
    /// label all the same — see [`ExprKind::plain_block`] — so every block in
    /// the IR is one a dump, a trace or a pass can say the name of.
    ///
    /// `result_type` is the block's own contract — the type every `break LABEL:`
    /// and the trailing statement agree on — not the type of the position the
    /// node sits in, which is what the `ExprNode` carries.
    LabeledBlock {
        label: String,
        block: BlockId,
        result_type: TypeId,
    },
    VariantTag {
        expr: Operand,
    },
    VariantTest {
        expr: Operand,
        case_index: u32,
        case_name: String,
    },
    VariantPayload {
        expr: Operand,
        case_index: u32,
        payload_type: TypeId,
    },
    Switch {
        scrutinee: Operand,
        min_value: i64,
        /// Per value from `min_value`, the index into `arms` it dispatches to;
        /// `None` goes to `default`. Many values share one arm body.
        table: Vec<Option<usize>>,
        arms: Vec<BlockId>,
        default: BlockId,
    },
}

impl ExprKind {
    /// A block no `break` names. `what` says which construct put the block
    /// there — the caller is the only one who knows — and the block id makes
    /// the label unique within the body; [`minted_name`] spells it.
    ///
    /// A serial alone would name the block without saying anything about it,
    /// which is what an unlabeled block already did.
    #[must_use]
    pub fn plain_block(block: BlockId, result_type: TypeId, what: &str) -> Self {
        Self::LabeledBlock {
            label: minted_name(what, block.index()),
            block,
            result_type,
        }
    }

    /// A call no splice has carried yet.
    #[must_use]
    pub fn call(func_id: FuncId, type_args: Vec<TypeId>, args: CallArgs<ArenaCallArg>) -> Self {
        ExprKind::Call {
            func_id,
            type_args,
            args,
            ceiling: Heat::Hot,
        }
    }

    /// An indirect call no splice has carried yet.
    #[must_use]
    pub fn indirect_call(callee: Operand, args: Vec<Operand>) -> Self {
        ExprKind::IndirectCall {
            callee,
            args,
            ceiling: Heat::Hot,
        }
    }

    /// A call's ceiling, for the call a pass rebuilds it into.
    #[must_use]
    pub fn ceiling(&self) -> Heat {
        match self {
            ExprKind::Call { ceiling, .. } | ExprKind::IndirectCall { ceiling, .. } => *ceiling,
            other => unreachable!("only a call carries a ceiling, not {other:?}"),
        }
    }

    /// This call, rebuilt from one that carried `ceiling`.
    #[must_use]
    pub fn under(mut self, ceiling: Heat) -> Self {
        let ExprKind::Call { ceiling: own, .. } = &mut self else {
            unreachable!("only a direct call is rebuilt under a ceiling");
        };
        *own = ceiling;
        self
    }

    /// Build `recv.m(args)`: the receiver heads the argument list, carrying the
    /// callee's `self` mutability as its own `is_mut`.
    pub fn method_call(
        func_id: FuncId,
        receiver: Operand,
        receiver_is_mut: bool,
        args: Vec<ArenaCallArg>,
    ) -> Self {
        let receiver = ArenaCallArg {
            expr: receiver,
            is_mut: receiver_is_mut,
        };
        Self::call(func_id, Vec::new(), CallArgs::method(receiver, args))
    }

    /// An instance-method call viewed as receiver plus the arguments after it.
    /// `None` for a free call.
    ///
    /// The split is a view, not storage: the node keeps one argument list in the
    /// callee's parameter order, so a pass that treats every argument alike
    /// (traversal, substitution, operand rewriting) matches `Call` directly and
    /// never needs this.
    pub fn as_method_call(&self) -> Option<(Operand, FuncId, &[ArenaCallArg])> {
        let ExprKind::Call { func_id, args, .. } = self else {
            return None;
        };
        let (Some(receiver), rest) = args.split() else {
            return None;
        };
        Some((receiver.expr, *func_id, rest))
    }
}

impl CallArgs<ArenaCallArg> {
    /// Each argument with whether the callee may reach the caller's storage
    /// through it: a `mut` argument does, and the receiver does as
    /// `receiver_reaches` says. A walk that does not ask the callee passes
    /// `true`, since a receiver reaches the caller's storage whatever `self`
    /// mode its callee declares.
    pub fn with_storage_reach(
        &self,
        receiver_reaches: bool,
    ) -> impl Iterator<Item = (&ArenaCallArg, bool)> {
        let (receiver, rest) = self.split();
        let receiver = receiver.map(|r| (r, receiver_reaches));
        receiver
            .into_iter()
            .chain(rest.iter().map(|a| (a, a.is_mut)))
    }
}

/// Statement kinds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StmtKind {
    Let {
        name: String,
        local_index: u32,
        is_mut: bool,
        type_id: TypeId,
        /// `None` declares the local without a value, as `let x: T;` does:
        /// the statement writes nothing, so the slot holds `T`'s Wasm default
        /// on first entry and what it last held on a later one.
        value: Option<Operand>,
        skip_value_copy: bool,
    },
    Expr(Operand),
    Return {
        value: Option<Operand>,
    },
    If {
        condition: Operand,
        then_block: BlockId,
        else_block: Option<BlockId>,
    },
    Loop {
        body: BlockId,
    },
    Break {
        label: Option<String>,
        value: Option<Operand>,
    },
    Continue,
    LabeledBlock {
        label: String,
        block: BlockId,
    },
    LetDestructure {
        pattern: PatId,
        value: Operand,
    },
}

impl StmtKind {
    /// Whether the statement transfers control away: `return`, `break` or
    /// `continue`.
    pub fn is_jump(&self) -> bool {
        matches!(
            self,
            StmtKind::Return { .. } | StmtKind::Break { .. } | StmtKind::Continue
        )
    }

    /// The operand the statement evaluates before it does anything else. A
    /// loop's body runs again, so nothing in it is first.
    pub fn leading_operand(&self) -> Option<Operand> {
        match self {
            StmtKind::LetDestructure { value, .. }
            | StmtKind::Expr(value)
            | StmtKind::If {
                condition: value, ..
            } => Some(*value),
            StmtKind::Let { value, .. }
            | StmtKind::Return { value }
            | StmtKind::Break { value, .. } => *value,
            StmtKind::Loop { .. } | StmtKind::Continue | StmtKind::LabeledBlock { .. } => None,
        }
    }
}

/// Pattern kinds. Leaf payloads (`NirLiteralPattern`, range bounds) are
/// stored inline; nested patterns and the `ConstantValue` expression are ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PatKind {
    Wildcard,
    Binding {
        name: String,
        local_index: u32,
        type_id: TypeId,
    },
    Literal(NirLiteralPattern),
    Tuple(Vec<PatId>, bool),
    Variant {
        enum_type: TypeId,
        variant_name: String,
        /// Which case of `enum_type` this matches, resolved at elaboration. No
        /// consumer re-derives it from `variant_name`.
        case_index: u32,
        bindings: Vec<PatId>,
        payload_type: TypeId,
    },
    Enum {
        enum_type: TypeId,
        case_name: String,
        case_index: u32,
    },
    Struct {
        struct_type: TypeId,
        fields: Vec<ArenaStructPatternField>,
        has_rest: bool,
    },
    Or(Vec<PatId>),
    ConstantValue {
        expr: Operand,
    },
    Range {
        start: i128,
        end: i128,
        inclusive: bool,
        is_unsigned: bool,
    },
}

/// A dense set of the local indices a [`Body`] declares.
///
/// Local indices are dense within a body (`0..locals.len()`), so this is the
/// membership-only companion to `IndexSet<u32>`, without its allocation and
/// hashing. Worth having because the analyses rebuild one per function on
/// every optimizer iteration.
#[derive(Default, Clone, Debug)]
pub struct LocalSet {
    words: Vec<u64>,
}

impl LocalSet {
    /// An empty set pre-sized to hold `locals` indices without regrowing.
    #[must_use]
    pub fn with_capacity(locals: usize) -> Self {
        Self {
            words: vec![0; locals.div_ceil(64)],
        }
    }

    fn slot(index: u32) -> (usize, u64) {
        ((index / 64) as usize, 1u64 << (index % 64))
    }

    /// Insert `index`, returning `true` if it was not already present.
    pub fn insert(&mut self, index: u32) -> bool {
        let (word, mask) = Self::slot(index);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let newly = self.words[word] & mask == 0;
        self.words[word] |= mask;
        newly
    }

    /// Whether `index` is a member.
    #[must_use]
    pub fn contains(&self, index: u32) -> bool {
        let (word, mask) = Self::slot(index);
        self.words.get(word).is_some_and(|w| w & mask != 0)
    }

    /// The members `other` does not hold.
    #[must_use]
    pub fn without(mut self, other: &Self) -> Self {
        for (word, gone) in self.words.iter_mut().zip(&other.words) {
            *word &= !gone;
        }
        self
    }

    /// Iterate members in ascending index order.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(wi, &word)| {
            (0..64u32)
                .filter(move |&b| word & (1u64 << b) != 0)
                .map(move |b| wi as u32 * 64 + b)
        })
    }
}

/// A value whose [`Self::version`] changes on every mutable borrow, so a memo
/// keyed on it notices every edit without anyone reporting one (WEP: Parallel
/// Optimizer). A clone shares the value until either side writes it, so a
/// sweep's copy of a function costs only the parts a visit then rewrites.
#[derive(Debug)]
pub struct Tracked<T> {
    value: Arc<T>,
    /// Drawn afresh by every construction and clone, so a value put in place
    /// of another never carries its epoch.
    epoch: u64,
    /// The mutable borrows taken since.
    edits: u64,
    /// The version the contents were last written at, which a clone keeps.
    contents: (u64, u64),
}

/// The first epoch no thread has reserved.
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// How many epochs a thread reserves at once, so drawing one rarely touches
/// the shared counter.
const EPOCH_BLOCK: u64 = 1024;

thread_local! {
    /// This thread's reserved epochs, as the next one and the end of the block.
    static EPOCHS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn next_epoch() -> u64 {
    EPOCHS.with(|epochs| {
        let (mut next, mut end) = epochs.get();
        if next == end {
            next = NEXT_EPOCH.fetch_add(EPOCH_BLOCK, AtomicOrdering::Relaxed);
            end = next + EPOCH_BLOCK;
        }
        epochs.set((next + 1, end));
        next
    })
}

impl<T> Tracked<T> {
    /// `value`, under an epoch of its own.
    #[must_use]
    pub fn new(value: T) -> Self {
        let epoch = next_epoch();
        Self {
            value: Arc::new(value),
            epoch,
            edits: 0,
            contents: (epoch, 0),
        }
    }

    /// Different after any mutable borrow, and on any value put in its place.
    pub fn version(&self) -> (u64, u64) {
        (self.epoch, self.edits)
    }

    /// Equal on two values only while they hold the same contents: a clone
    /// answers what its source does until either is borrowed mutably. A memo
    /// of what the contents alone decide keys on it, so a scratch copy hits
    /// what its source computed.
    pub fn contents(&self) -> (u64, u64) {
        self.contents
    }
}

impl<T> Clone for Tracked<T> {
    fn clone(&self) -> Self {
        Self {
            value: Arc::clone(&self.value),
            epoch: next_epoch(),
            edits: 0,
            contents: self.contents,
        }
    }
}

impl<T> std::ops::Deref for Tracked<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Clone> std::ops::DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.edits += 1;
        self.contents = self.version();
        Arc::make_mut(&mut self.value)
    }
}

impl<A, T: FromIterator<A>> FromIterator<A> for Tracked<T> {
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Self::new(iter.into_iter().collect())
    }
}

impl<T> Tracked<T>
where
    for<'a> &'a T: IntoIterator,
{
    /// Iterate the value, as `&value` does.
    pub fn iter(&self) -> <&T as IntoIterator>::IntoIter {
        self.value.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Tracked<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.value.into_iter()
    }
}

/// A NIR body in arena form: one [`NodeMap`] per node category, a `root`
/// block, and the function-level facts later passes read beside the arena.
/// Every part is [`Tracked`], so [`Self::version`] changes on any edit.
#[derive(Debug, Clone)]
pub struct Body {
    pub exprs: Tracked<NodeMap<ExprId, ExprNode>>,
    pub stmts: Tracked<NodeMap<StmtId, StmtNode>>,
    pub blocks: Tracked<NodeMap<BlockId, BlockNode>>,
    pub pats: Tracked<NodeMap<PatId, PatNode>>,
    root: Tracked<BlockId>,
    pub locals: Tracked<Vec<NirLocal>>,
    pub address_taken_locals: Tracked<IndexSet<u32>>,
    /// The pure-value pool every [`Operand::Value`] indexes. Maintained in
    /// place; never re-derived from the skeleton.
    pub values: Tracked<ValuePool>,
}

impl Body {
    /// The root block.
    pub fn root(&self) -> BlockId {
        *self.root
    }

    /// Make `root` the root block.
    pub fn set_root(&mut self, root: BlockId) {
        *self.root = root;
    }

    /// Give each named local's `Opaque` leaf its new type. A pass that re-types
    /// locals owes this: extraction names a `FieldAccess` field by that type.
    /// Borrows the pool mutably only for a leaf whose type moves, since a
    /// mutable borrow counts as an edit.
    pub fn retype_locals(&mut self, types: &[(u32, TypeId)]) {
        let retypes = self.values.local_retypes(types);
        if retypes.is_empty() {
            return;
        }
        let values = &mut *self.values;
        for (id, ty) in retypes {
            values.set_type(id, ty);
        }
    }

    /// Push `block` and make it the root.
    pub fn push_root(&mut self, block: BlockNode) {
        let root = self.blocks.push(block);
        self.set_root(root);
    }

    /// Its parts' versions: different after any edit, by any route, since a
    /// part's edit count only grows and a part put in place of another carries
    /// an epoch of its own.
    pub fn version(&self) -> [(u64, u64); 8] {
        [
            self.exprs.version(),
            self.stmts.version(),
            self.blocks.version(),
            self.pats.version(),
            self.root.version(),
            self.locals.version(),
            self.address_taken_locals.version(),
            self.values.version(),
        ]
    }

    /// The type of an operand: the expr's `type_id` for `Operand::Expr`, or the
    /// promoted value's recorded source type for `Operand::Value` (WEP: operand
    /// promotion). Panics if a promoted value has no recorded type (a builder
    /// bug — every promotion records one).
    pub fn operand_type(&self, op: Operand) -> TypeId {
        match op {
            Operand::Expr(e) => self.exprs[e].type_id,
            Operand::Value(v) => self
                .values
                .type_of(v)
                .expect("promoted operand has no recorded type"),
        }
    }

    /// Detach `stmts` from every block they appear in. A full scan is
    /// load-bearing: an early exit that stops after N removals can leave one
    /// behind in a later block, which then double-lists once a new block also
    /// claims it.
    pub fn detach_stmts(&mut self, stmts: &[StmtId]) {
        if stmts.is_empty() {
            return;
        }
        let set: IndexSet<StmtId> = stmts.iter().copied().collect();
        for bid in self.blocks.keys_with_orphans().collect::<Vec<_>>() {
            self.blocks[bid].stmts.retain(|s| !set.contains(s));
        }
    }

    /// The case `value` builds, with its payload: a variant built in place, or a
    /// promoted payload-less case.
    pub fn built_case(&self, value: Operand) -> Option<(u32, Option<Operand>)> {
        match value {
            Operand::Value(v) => match self.values.kind(v) {
                ValueKind::UnitCase { case_index, .. } => Some((*case_index, None)),
                _ => None,
            },
            Operand::Expr(e) => match &self.exprs[e].kind {
                ExprKind::VariantConstruct {
                    case_index,
                    payload,
                    ..
                } => Some((*case_index, Some(*payload))),
                _ => None,
            },
        }
    }

    /// The local a bare skeleton `Local` operand reads, with its node. `None` for
    /// a promoted value or anything else.
    pub fn local_read(&self, op: Operand) -> Option<(u32, ExprId)> {
        let expr = op.as_expr()?;
        match &self.exprs[expr].kind {
            ExprKind::Local { index, .. } => Some((*index, expr)),
            _ => None,
        }
    }

    /// The local `&x` / `&mut x` refers to, with the node reading it. `None`
    /// for anything else.
    pub fn referenced_local(&self, op: Operand) -> Option<(u32, ExprId)> {
        let ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } = &self.exprs[op.as_expr()?].kind
        else {
            return None;
        };
        self.local_read(*inner)
    }

    /// The local a chain of field reads over it (`x.f.g`), or `x` itself,
    /// starts from.
    pub fn field_chain_root(&self, mut e: ExprId) -> Option<u32> {
        loop {
            match self.exprs[e].kind {
                ExprKind::FieldAccess {
                    expr: Operand::Expr(inner),
                    ..
                } => e = inner,
                ExprKind::Local { index, .. } => return Some(index),
                _ => return None,
            }
        }
    }

    /// The local `s` binds to a place without the value copy, and the local the
    /// place's chain starts from: the binding names the object in that place,
    /// so a write through it is a write to the place. The place may be another
    /// such local, as `load_reuse` leaves a second binding of one field.
    pub fn interior_binding(&self, s: StmtId) -> Option<(u32, u32)> {
        let StmtKind::Let {
            local_index,
            value: Some(Operand::Expr(value)),
            skip_value_copy: true,
            ..
        } = self.stmts[s].kind
        else {
            return None;
        };
        Some((local_index, self.field_chain_root(value)?))
    }

    /// The storage a `&` reference names, where that is storage a `&` alone
    /// reaches: a literal, or a global. `&G.repr` answers the `G` as much as
    /// `&G` does. Whether *that* global holds one value is the caller's
    /// question, and only the caller knows the program.
    pub fn shared_ref_root(&self, op: Operand) -> Option<ExprId> {
        let ExprKind::Unary {
            op: NirUnaryOp::Ref,
            expr: inner,
        } = &self.exprs[self.strip_casts(op.as_expr()?)].kind
        else {
            return None;
        };
        self.referent_root(*inner)
    }

    fn referent_root(&self, op: Operand) -> Option<ExprId> {
        let e = op.as_expr()?;
        match &self.exprs[e].kind {
            ExprKind::GlobalVarGet { .. } | ExprKind::PackedArray(_) => Some(e),
            ExprKind::FieldAccess { expr: inner, .. }
            | ExprKind::Index { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::Deref,
                expr: inner,
            } => self.referent_root(*inner),
            // The `{ G = v; G }` a globalized constant is read through.
            ExprKind::LabeledBlock { .. } => self
                .block_yield(e)
                .and_then(|tail| self.referent_root(tail)),
            _ => None,
        }
    }

    /// What a cast chain names, a cast naming the same storage as its operand.
    pub fn strip_casts(&self, e: ExprId) -> ExprId {
        let mut e = e;
        while let ExprKind::Cast { expr: inner, .. } = &self.exprs[e].kind {
            let Some(inner) = inner.as_expr() else {
                return e;
            };
            e = inner;
        }
        e
    }

    /// Whether `pat` matches every value of its type.
    pub fn pattern_is_catch_all(&self, pat: PatId) -> bool {
        match &self.pats[pat].kind {
            PatKind::Wildcard | PatKind::Binding { .. } => true,
            PatKind::Or(alts) => alts.iter().any(|&p| self.pattern_is_catch_all(p)),
            PatKind::Tuple(elems, _) => elems.iter().all(|&p| self.pattern_is_catch_all(p)),
            PatKind::Struct { fields, .. } => {
                fields.iter().all(|f| self.pattern_is_catch_all(f.pattern))
            }
            PatKind::Literal(_)
            | PatKind::Variant { .. }
            | PatKind::Enum { .. }
            | PatKind::ConstantValue { .. }
            | PatKind::Range { .. } => false,
        }
    }

    /// The raw integer bit pattern of a constant-int `Operand::Value`. `None` for
    /// an `Operand::Expr` or any non-int-constant operand. Width-agnostic (no type
    /// filter): callers that only need the value (capacities, zero-tests) avoid
    /// threading a `TypeTable`.
    pub fn operand_const_int(&self, op: Operand) -> Option<u64> {
        match self.values.kind(op.as_value()?) {
            ValueKind::Int(value, _) => Some(*value),
            _ => None,
        }
    }

    pub fn operand_const_bool(&self, op: Operand) -> Option<bool> {
        self.values.kind(op.as_value()?).as_bool()
    }

    /// The scalar value of a constant-char `Operand::Value`. `None` for an
    /// `Operand::Expr` or any non-char-constant operand.
    pub fn operand_const_char(&self, op: Operand) -> Option<char> {
        self.values.kind(op.as_value()?).as_char()
    }

    /// An empty body: no nodes and a placeholder `root` (set by the caller once
    /// the root block is built). Used by `lower::translate` as the canonical
    /// builder it pushes nodes into, and as a scratch arena for passes that
    /// build a working body of their own.
    pub fn empty() -> Self {
        Self {
            exprs: Tracked::new(NodeMap::new()),
            stmts: Tracked::new(NodeMap::new()),
            blocks: Tracked::new(NodeMap::new()),
            pats: Tracked::new(NodeMap::new()),
            root: Tracked::new(BlockId::from_u32(0)),
            locals: Tracked::new(Vec::new()),
            address_taken_locals: Tracked::new(IndexSet::default()),
            values: Tracked::new(ValuePool::new()),
        }
    }

    /// A working copy of the node maps and `root` only — the function-level
    /// metadata (`locals`, the alias sets) is dropped, not cloned. For scratch
    /// use that mutates the nodes but never reads that metadata, e.g. niri's
    /// CTFE evaluator. Node ids are preserved, so ids from `self` stay valid.
    pub fn nodes_only_clone(&self) -> Self {
        Self {
            exprs: self.exprs.clone(),
            stmts: self.stmts.clone(),
            blocks: self.blocks.clone(),
            pats: self.pats.clone(),
            root: self.root.clone(),
            locals: Tracked::new(Vec::new()),
            address_taken_locals: Tracked::new(IndexSet::default()),
            values: self.values.clone(),
        }
    }

    /// Build a global-initializer-shaped body: one fresh expression node of
    /// `kind`, wrapped in a root block holding a single `Expr` statement.
    pub fn wrapping_expr(kind: ExprKind, type_id: TypeId, span: Span) -> Self {
        let mut body = Self::empty();
        let e = body.exprs.push(ExprNode {
            kind,
            type_id,
            span,
        });
        let s = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(e)),
            span,
        });
        body.push_root(BlockNode {
            stmts: vec![s],
            span,
        });
        body
    }

    /// Like [`Body::wrapping_expr`] but the sole statement is a promoted pure
    /// value ([`Operand::Value`]) interned into the body's own pool. Used to
    /// build a single-value global initializer (e.g. a `Null` placeholder)
    /// directly in graph form, without a pure `ExprKind`.
    pub fn wrapping_value(kind: ValueKind, type_id: TypeId, span: Span) -> Self {
        let mut body = Self::empty();
        let v = body.values.alloc_unshared(kind, type_id);
        let s = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Value(v)),
            span,
        });
        body.push_root(BlockNode {
            stmts: vec![s],
            span,
        });
        body
    }

    /// The value operand of a body that wraps a single expression — the form
    /// global initializers take, whose root block holds exactly one `Expr`
    /// statement. Panics if the body is not in that shape.
    pub fn sole_expr(&self) -> Operand {
        let block = &self.blocks[*self.root];
        assert_eq!(
            block.stmts.len(),
            1,
            "expr-wrapper body must hold exactly one statement"
        );
        match self.stmts[block.stmts[0]].kind {
            StmtKind::Expr(op) => op,
            _ => panic!("expr-wrapper body statement must be an Expr"),
        }
    }
}

/// A NIR expression stored as an arena [`Body`] whose root block holds exactly
/// one `Expr` statement — how a single-expression position such as a global
/// initializer is represented, so the engine and arena passes handle it like any
/// body. The newtype localizes that invariant: established at construction, read
/// through `expr()`, and preserved by `body_mut()`.
#[derive(Debug, Clone)]
pub struct ExprBody {
    body: Body,
}

impl ExprBody {
    /// Wrap a `Body` that is already in single-`Expr`-statement form.
    pub fn from_body(body: Body) -> Self {
        debug_assert_eq!(
            body.blocks[*body.root].stmts.len(),
            1,
            "ExprBody requires a single-statement root block"
        );
        Self { body }
    }

    /// Build an `ExprBody` from a single fresh expression node of `kind`.
    pub fn wrapping(kind: ExprKind, type_id: TypeId, span: Span) -> Self {
        Self {
            body: Body::wrapping_expr(kind, type_id, span),
        }
    }

    /// Build an `ExprBody` whose sole statement is a promoted pure value (see
    /// [`Body::wrapping_value`]).
    pub fn wrapping_value(kind: ValueKind, type_id: TypeId, span: Span) -> Self {
        Self {
            body: Body::wrapping_value(kind, type_id, span),
        }
    }

    /// The wrapped value operand.
    pub fn expr(&self) -> Operand {
        self.body.sole_expr()
    }

    /// The underlying `Body` (for read-only arena traversal / lattice eval).
    pub fn body(&self) -> &Body {
        &self.body
    }

    /// The underlying `Body` for in-place rewrites (engine runs, call-site
    /// rewriting). Callers must preserve the single-`Expr`-statement root.
    pub fn body_mut(&mut self) -> &mut Body {
        &mut self.body
    }
}

/// Arena -> tree lowering.
impl Body {
    /// Deep-copy the expression subtree rooted at `id` into fresh arena nodes,
    /// returning the new root. The arena is a tree (one parent per node), so a
    /// rewrite that needs two references to one subtree must clone it rather
    /// than alias the id. Passes not running under the rewrite engine clone
    /// through `Body`.
    pub fn clone_expr(&mut self, id: ExprId) -> ExprId {
        SubtreeCopy::clone_expr(self, id)
    }

    /// Take a node's content, leaving the slot `Dead` so every id pointing at it
    /// stays valid. The arena half of a node move — a caller holding an index
    /// (the rewrite engine's use index) layers its own bookkeeping on top.
    pub fn take_expr(&mut self, id: ExprId) -> ExprNode {
        let type_id = self.exprs[id].type_id;
        let span = self.exprs[id].span;
        std::mem::replace(
            &mut self.exprs[id],
            ExprNode {
                kind: ExprKind::Dead,
                type_id,
                span,
            },
        )
    }

    /// Deep-copy a block subtree into fresh arena nodes, returning the new
    /// block id. The block-level counterpart of [`Body::clone_expr`].
    pub fn clone_block(&mut self, id: BlockId) -> BlockId {
        SubtreeCopy::clone_block(self, id)
    }
}

/// The live tree of `from`, copied into arenas that hold nothing else.
struct LiveCopy<'a> {
    from: &'a Body,
    exprs: NodeMap<ExprId, ExprNode>,
    stmts: NodeMap<StmtId, StmtNode>,
    blocks: NodeMap<BlockId, BlockNode>,
    pats: NodeMap<PatId, PatNode>,
}

impl SubtreeCopy for LiveCopy<'_> {
    fn arena(&self) -> &Body {
        self.from
    }

    fn push_expr(&mut self, node: ExprNode) -> ExprId {
        self.exprs.push(node)
    }

    fn push_stmt(&mut self, node: StmtNode) -> StmtId {
        self.stmts.push(node)
    }

    fn push_pat(&mut self, node: PatNode) -> PatId {
        self.pats.push(node)
    }

    fn push_block(&mut self, node: BlockNode) -> BlockId {
        self.blocks.push(node)
    }
}

impl Body {
    /// Give back what the arenas hold beyond the live tree. Every node may get
    /// a new id, so no caller may hold one across this.
    pub fn compact(&mut self) {
        let [
            mut live_exprs,
            mut live_stmts,
            mut live_blocks,
            mut live_pats,
        ] = [0; 4];
        self.for_each_reachable_node(|node| match node {
            NodeRef::Expr(_) => live_exprs += 1,
            NodeRef::Stmt(_) => live_stmts += 1,
            NodeRef::Block(_) => live_blocks += 1,
            NodeRef::Pat(_) => live_pats += 1,
        });
        let live = live_exprs + live_stmts + live_blocks + live_pats;
        let held = self.exprs.len() + self.stmts.len() + self.blocks.len() + self.pats.len();
        // The copy allocates; a few orphans do not pay for it.
        if held <= live + live / 4 {
            return;
        }
        let mut copy = LiveCopy {
            from: self,
            exprs: NodeMap::with_capacity(live_exprs),
            stmts: NodeMap::with_capacity(live_stmts),
            blocks: NodeMap::with_capacity(live_blocks),
            pats: NodeMap::with_capacity(live_pats),
        };
        let root = copy.clone_block(self.root());
        let LiveCopy {
            from: _,
            exprs,
            stmts,
            blocks,
            pats,
        } = copy;
        self.exprs = Tracked::new(exprs);
        self.stmts = Tracked::new(stmts);
        self.blocks = Tracked::new(blocks);
        self.pats = Tracked::new(pats);
        self.set_root(root);
    }
}

impl SubtreeCopy for Body {
    fn arena(&self) -> &Body {
        self
    }

    fn push_expr(&mut self, node: ExprNode) -> ExprId {
        self.exprs.push(node)
    }

    fn push_stmt(&mut self, node: StmtNode) -> StmtId {
        self.stmts.push(node)
    }

    fn push_pat(&mut self, node: PatNode) -> PatId {
        self.pats.push(node)
    }

    fn push_block(&mut self, node: BlockNode) -> BlockId {
        self.blocks.push(node)
    }
}

/// A deep copy of an arena subtree: where it reads the nodes, where each copy
/// goes, and which locals it renames on the way. [`Body`] pushes the copies
/// as they are; the rewrite engine also registers each in its parent map and
/// use index.
pub trait SubtreeCopy {
    fn arena(&self) -> &Body;
    fn push_expr(&mut self, node: ExprNode) -> ExprId;
    fn push_stmt(&mut self, node: StmtNode) -> StmtId;
    fn push_pat(&mut self, node: PatNode) -> PatId;
    fn push_block(&mut self, node: BlockNode) -> BlockId;

    /// `local` and its name as the copy spells them.
    fn renamed(&self, local: u32, name: String) -> (u32, String) {
        (local, name)
    }

    fn clone_expr(&mut self, id: ExprId) -> ExprId {
        let node = self.arena().exprs[id].clone();
        let kind = self.clone_expr_kind(node.kind);
        self.push_expr(ExprNode { kind, ..node })
    }

    /// Deep-copy an operand. A promoted pure value is shared (the same pool
    /// backs the clone, so its `ValueId` stays valid); an effectful subtree is
    /// cloned into fresh nodes.
    fn clone_operand(&mut self, op: Operand) -> Operand {
        match op {
            Operand::Value(v) => Operand::Value(v),
            Operand::Expr(e) => Operand::Expr(self.clone_expr(e)),
        }
    }

    fn clone_block(&mut self, id: BlockId) -> BlockId {
        let node = self.arena().blocks[id].clone();
        let stmts = node.stmts.iter().map(|s| self.clone_stmt(*s)).collect();
        self.push_block(BlockNode { stmts, ..node })
    }

    fn clone_stmt(&mut self, id: StmtId) -> StmtId {
        let node = self.arena().stmts[id].clone();
        let kind = self.clone_stmt_kind(node.kind);
        self.push_stmt(StmtNode { kind, ..node })
    }

    fn clone_pat(&mut self, id: PatId) -> PatId {
        let node = self.arena().pats[id].clone();
        let kind = self.clone_pat_kind(node.kind);
        self.push_pat(PatNode { kind, ..node })
    }

    fn clone_expr_kind(&mut self, kind: ExprKind) -> ExprKind {
        match kind {
            ExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } => ExprKind::GlobalVarSet {
                module_source,
                name,
                value: self.clone_operand(value),
            },
            ExprKind::Binary { left, op, right } => ExprKind::Binary {
                left: self.clone_operand(left),
                op,
                right: self.clone_operand(right),
            },
            ExprKind::Unary { op, expr } => ExprKind::Unary {
                op,
                expr: self.clone_operand(expr),
            },
            ExprKind::Assign { target, value } => ExprKind::Assign {
                target: self.clone_expr(target),
                value: self.clone_operand(value),
            },
            ExprKind::Cast { expr, target_type } => ExprKind::Cast {
                expr: self.clone_operand(expr),
                target_type,
            },
            ExprKind::Call {
                func_id,
                type_args,
                args,
                ceiling,
            } => ExprKind::Call {
                func_id,
                type_args,
                args: args.map(|a| ArenaCallArg {
                    expr: self.clone_operand(a.expr),
                    is_mut: a.is_mut,
                }),
                ceiling,
            },
            ExprKind::CmRawCall { target, args } => ExprKind::CmRawCall {
                target,
                args: args.into_iter().map(|a| self.clone_operand(a)).collect(),
            },
            ExprKind::FieldAccess {
                expr,
                field_index,
                field_name,
            } => ExprKind::FieldAccess {
                expr: self.clone_operand(expr),
                field_index,
                field_name,
            },
            ExprKind::Index { expr, index } => ExprKind::Index {
                expr: self.clone_operand(expr),
                index: self.clone_operand(index),
            },
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => ExprKind::If {
                condition: self.clone_operand(condition),
                then_branch: self.clone_block(then_branch),
                else_branch: else_branch.map(|b| self.clone_block(b)),
            },
            ExprKind::Match { expr, arms } => ExprKind::Match {
                expr: self.clone_operand(expr),
                arms: arms
                    .into_iter()
                    .map(|a| ArmData {
                        pattern: self.clone_pat(a.pattern),
                        guard: a.guard.map(|g| self.clone_operand(g)),
                        body: self.clone_operand(a.body),
                        span: a.span,
                    })
                    .collect(),
            },
            ExprKind::StructLiteral {
                struct_type,
                fields,
            } => ExprKind::StructLiteral {
                struct_type,
                fields: fields
                    .into_iter()
                    .map(|f| ArenaStructField {
                        name: f.name,
                        value: self.clone_operand(f.value),
                        field_index: f.field_index,
                    })
                    .collect(),
            },
            ExprKind::TupleLiteral { elements } => ExprKind::TupleLiteral {
                elements: elements
                    .into_iter()
                    .map(|e| self.clone_operand(e))
                    .collect(),
            },
            ExprKind::ArrayLiteral { elements } => ExprKind::ArrayLiteral {
                elements: elements
                    .into_iter()
                    .map(|e| self.clone_operand(e))
                    .collect(),
            },
            ExprKind::IndirectCall {
                callee,
                args,
                ceiling,
            } => ExprKind::IndirectCall {
                callee: self.clone_operand(callee),
                args: args.into_iter().map(|a| self.clone_operand(a)).collect(),
                ceiling,
            },
            ExprKind::ClosureToCanonical {
                functor,
                functor_id,
                target_fn_type,
                closure_module,
            } => ExprKind::ClosureToCanonical {
                functor: self.clone_operand(functor),
                functor_id,
                target_fn_type,
                closure_module,
            },
            ExprKind::VariantConstruct {
                variant_type,
                case_index,
                case_name,
                payload,
            } => ExprKind::VariantConstruct {
                variant_type,
                case_index,
                case_name,
                payload: self.clone_operand(payload),
            },
            ExprKind::LabeledBlock {
                label,
                block,
                result_type,
            } => ExprKind::LabeledBlock {
                label,
                block: self.clone_block(block),
                result_type,
            },
            ExprKind::VariantTag { expr } => ExprKind::VariantTag {
                expr: self.clone_operand(expr),
            },
            ExprKind::VariantTest {
                expr,
                case_index,
                case_name,
            } => ExprKind::VariantTest {
                expr: self.clone_operand(expr),
                case_index,
                case_name,
            },
            ExprKind::VariantPayload {
                expr,
                case_index,
                payload_type,
            } => ExprKind::VariantPayload {
                expr: self.clone_operand(expr),
                case_index,
                payload_type,
            },
            ExprKind::Switch {
                scrutinee,
                min_value,
                table,
                arms,
                default,
            } => ExprKind::Switch {
                scrutinee: self.clone_operand(scrutinee),
                min_value,
                table,
                arms: arms.into_iter().map(|a| self.clone_block(a)).collect(),
                default: self.clone_block(default),
            },
            ExprKind::Local { index, name } => {
                let (index, name) = self.renamed(index, name);
                ExprKind::Local { index, name }
            }
            // Leaves carry no id children.
            leaf => leaf,
        }
    }

    fn clone_stmt_kind(&mut self, kind: StmtKind) -> StmtKind {
        match kind {
            StmtKind::Let {
                name,
                local_index,
                is_mut,
                type_id,
                value,
                skip_value_copy,
            } => {
                let (local_index, name) = self.renamed(local_index, name);
                StmtKind::Let {
                    name,
                    local_index,
                    is_mut,
                    type_id,
                    value: value.map(|o| self.clone_operand(o)),
                    skip_value_copy,
                }
            }
            StmtKind::Expr(e) => StmtKind::Expr(self.clone_operand(e)),
            StmtKind::Return { value } => StmtKind::Return {
                value: value.map(|o| self.clone_operand(o)),
            },
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => StmtKind::If {
                condition: self.clone_operand(condition),
                then_block: self.clone_block(then_block),
                else_block: else_block.map(|b| self.clone_block(b)),
            },
            StmtKind::Loop { body } => StmtKind::Loop {
                body: self.clone_block(body),
            },
            StmtKind::Break { label, value } => StmtKind::Break {
                label,
                value: value.map(|o| self.clone_operand(o)),
            },
            StmtKind::Continue => StmtKind::Continue,
            StmtKind::LabeledBlock { label, block } => StmtKind::LabeledBlock {
                label,
                block: self.clone_block(block),
            },
            StmtKind::LetDestructure { pattern, value } => StmtKind::LetDestructure {
                pattern: self.clone_pat(pattern),
                value: self.clone_operand(value),
            },
        }
    }

    fn clone_pat_kind(&mut self, kind: PatKind) -> PatKind {
        match kind {
            PatKind::Tuple(ps, rest) => {
                PatKind::Tuple(ps.into_iter().map(|p| self.clone_pat(p)).collect(), rest)
            }
            PatKind::Or(ps) => PatKind::Or(ps.into_iter().map(|p| self.clone_pat(p)).collect()),
            PatKind::Variant {
                enum_type,
                variant_name,
                case_index,
                bindings,
                payload_type,
            } => PatKind::Variant {
                enum_type,
                variant_name,
                case_index,
                bindings: bindings.into_iter().map(|p| self.clone_pat(p)).collect(),
                payload_type,
            },
            PatKind::Struct {
                struct_type,
                fields,
                has_rest,
            } => PatKind::Struct {
                struct_type,
                fields: fields
                    .into_iter()
                    .map(|f| ArenaStructPatternField {
                        field_name: f.field_name,
                        field_index: f.field_index,
                        pattern: self.clone_pat(f.pattern),
                    })
                    .collect(),
                has_rest,
            },
            PatKind::ConstantValue { expr } => PatKind::ConstantValue {
                expr: self.clone_operand(expr),
            },
            PatKind::Binding {
                name,
                local_index,
                type_id,
            } => {
                let (local_index, name) = self.renamed(local_index, name);
                PatKind::Binding {
                    name,
                    local_index,
                    type_id,
                }
            }
            // Leaves carry no id children.
            leaf => leaf,
        }
    }
}

/// Structural navigation used by the rewrite engine (parent map + worklist).
impl Body {
    /// Every local with a live `&local` / `&mut local`. The canonical
    /// `address_taken_locals` goes stale once `inline` / `ref_elim` copy
    /// reference nodes, so alias-sensitive consumers union this in.
    pub fn collect_address_taken_locals(&self, out: &mut hashmap::IndexSet<u32>) {
        self.for_each_reachable_node(|node| {
            if let NodeRef::Expr(id) = node
                && let ExprKind::Unary {
                    op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                    expr: inner,
                } = &self.exprs[id].kind
                && let Some(inner) = inner.as_expr()
                && let ExprKind::Local { index, .. } = &self.exprs[inner].kind
            {
                out.insert(*index);
            }
        });
    }

    /// Invoke `f` on `root` and every node beneath it, parents before children.
    /// A promoted operand names no node, so the skeleton is all a walk reaches.
    pub fn for_each_node_under(&self, root: NodeRef, mut f: impl FnMut(NodeRef)) {
        self.walk_nodes_under::<()>(root, |node| {
            f(node);
            ControlFlow::Continue(true)
        });
    }

    /// The first value `f` gives for `root` or a node beneath it, parents before
    /// children. `None` when it gives one for none of them.
    pub fn find_in_nodes_under<T>(
        &self,
        root: NodeRef,
        mut f: impl FnMut(NodeRef) -> Option<T>,
    ) -> Option<T> {
        self.walk_nodes_under(root, |node| match f(node) {
            Some(found) => ControlFlow::Break(found),
            None => ControlFlow::Continue(true),
        })
    }

    /// Walk `root` and the nodes beneath it, parents before children. `f`
    /// answers `Continue(true)` to descend into a node's children,
    /// `Continue(false)` to skip them, or `Break(value)` to stop the walk.
    ///
    /// Siblings come in source order. A walk that edits the body as it goes, or
    /// that descends into some children of a node and not others, keeps its own
    /// loop: `f` holds `&Body` and cannot mutate through it, and `Continue`
    /// chooses for all of a node's children at once.
    ///
    /// Recursion depth is the body's nesting depth, which every other walk in
    /// this module already recurses to.
    pub fn walk_nodes_under<T>(
        &self,
        root: NodeRef,
        mut f: impl FnMut(NodeRef) -> ControlFlow<T, bool>,
    ) -> Option<T> {
        match self.walk_node(root, &mut f) {
            ControlFlow::Break(found) => Some(found),
            ControlFlow::Continue(()) => None,
        }
    }

    fn walk_node<T>(
        &self,
        node: NodeRef,
        f: &mut impl FnMut(NodeRef) -> ControlFlow<T, bool>,
    ) -> ControlFlow<T, ()> {
        match f(node) {
            ControlFlow::Break(found) => return ControlFlow::Break(found),
            ControlFlow::Continue(false) => return ControlFlow::Continue(()),
            ControlFlow::Continue(true) => {}
        }
        // `for_each_child` cannot stop early, so a break is carried out in a
        // flag; the siblings after it cost one check each and no descent.
        let mut broke = None;
        self.for_each_child(node, |c| {
            if broke.is_none()
                && let ControlFlow::Break(found) = self.walk_node(c, f)
            {
                broke = Some(found);
            }
        });
        match broke {
            Some(found) => ControlFlow::Break(found),
            None => ControlFlow::Continue(()),
        }
    }

    /// Whether any call in the arena, live or orphaned, names a function
    /// `callee` picks. A superset of the live calls, so `false` lets a rewrite
    /// of such calls skip the body without borrowing it mutably.
    pub fn calls_any(&self, callee: impl Fn(&FuncId) -> bool) -> bool {
        self.exprs.iter_with_orphans().any(
            |(_, node)| matches!(&node.kind, ExprKind::Call { func_id, .. } if callee(func_id)),
        )
    }

    /// Invoke `f` on every node reachable from [`Body::root`], parents before
    /// children. A pass drops a node by leaving it in its arena, so this walk
    /// is what distinguishes live from orphaned.
    ///
    /// A body still under construction has no root block; there every arena
    /// slot counts as live, since nothing has been spliced into a tree yet.
    pub fn for_each_reachable_node(&self, mut f: impl FnMut(NodeRef)) {
        if self.blocks.is_empty() {
            for e in self.exprs.keys_with_orphans() {
                f(NodeRef::Expr(e));
            }
            for s in self.stmts.keys_with_orphans() {
                f(NodeRef::Stmt(s));
            }
            for p in self.pats.keys_with_orphans() {
                f(NodeRef::Pat(p));
            }
            return;
        }
        self.for_each_node_under(NodeRef::Block(*self.root), f);
    }

    /// The distinct promoted values the reachable skeleton carries, and how many
    /// operand slots hold each. The one node walk behind both censuses below,
    /// which differ only in how they accumulate over it.
    ///
    /// Scoped to *reachable* operands: the pool is append-only, so seeding from
    /// it would keep alive the locals of reads that folded away long ago.
    fn reachable_operand_values(&self) -> hashmap::IndexMap<ValueId, usize> {
        let mut slots: hashmap::IndexMap<ValueId, usize> = hashmap::IndexMap::default();
        self.for_each_reachable_node(|node| {
            self.for_each_operand(node, |op| {
                if let Some(v) = op.as_value() {
                    *slots.entry(v).or_default() += 1;
                }
            });
        });
        slots
    }

    /// Every local a reachable promoted operand reads, unioned into `out`.
    /// A promoted read has no skeleton node, so a pass deciding a local is
    /// unused must add this to its use census.
    ///
    /// One `seen` set spans every value, so the DAG is walked once however many
    /// operands share a subtree.
    pub fn promoted_local_reads(&self, out: &mut IndexSet<u32>) {
        let mut seen = IndexSet::default();
        for &v in self.reachable_operand_values().keys() {
            self.values.collect_opaque_locals_seen(v, &mut seen, out);
        }
    }

    /// Every local index that is *read* — every `Local` mention except the
    /// bare-`Local` target of an `Assign` (a write). `&local` / `&mut local`,
    /// `local.field = …`, and every value-position `Local` count as reads.
    pub fn collect_local_reads(&self, out: &mut IndexSet<u32>) {
        self.collect_local_reads_node(NodeRef::Block(*self.root), out);
    }

    fn collect_local_reads_node(&self, node: NodeRef, out: &mut IndexSet<u32>) {
        if let NodeRef::Expr(id) = node {
            match &self.exprs[id].kind {
                ExprKind::Local { index, .. } => {
                    out.insert(*index);
                    return;
                }
                ExprKind::Assign { target, value } => {
                    let (target, value) = (*target, *value);
                    // The bare-`Local` target is a write, not a read; nested
                    // write places (`a.field`, `a[i]`) and the assigned value
                    // are reads.
                    if !matches!(&self.exprs[target].kind, ExprKind::Local { .. }) {
                        self.collect_local_reads_node(NodeRef::Expr(target), out);
                    }
                    if let Some(ve) = value.as_expr() {
                        self.collect_local_reads_node(NodeRef::Expr(ve), out);
                    }
                    return;
                }
                _ => {}
            }
        }
        self.for_each_child(node, |c| self.collect_local_reads_node(c, out));
    }

    /// The first of `locals` that still has a reachable read, in the skeleton or
    /// the value pool — the check a rewrite that deletes a binding runs against
    /// itself.
    ///
    /// One census for the whole batch, since each half costs a body walk. Read
    /// off the arena, not the engine's use index and memo, which are what the
    /// rewrite decided on — so this can still catch them drifting.
    pub fn surviving_read(&self, locals: &[u32]) -> Option<u32> {
        if locals.is_empty() {
            return None;
        }
        let mut reads = IndexSet::default();
        self.collect_local_reads(&mut reads);
        self.promoted_local_reads(&mut reads);
        locals.iter().copied().find(|l| reads.contains(l))
    }

    /// [`Body::promoted_local_reads`] as a per-local tally, for a gate comparing
    /// a whole-body count against a scoped one. Attribution is per value, so
    /// unlike the union above a shared subtree is walked once per value that
    /// reaches it.
    pub fn promoted_read_counts(&self) -> hashmap::IndexMap<u32, usize> {
        let mut counts: hashmap::IndexMap<u32, usize> = hashmap::IndexMap::default();
        let mut leaves = IndexSet::default();
        for (&v, &slots) in &self.reachable_operand_values() {
            leaves.clear();
            self.values.collect_opaque_locals(v, &mut leaves);
            for &idx in &leaves {
                *counts.entry(idx).or_default() += slots;
            }
        }
        counts
    }

    /// Invoke `f` on every operand slot of `node`, in source order — the mutable
    /// twin of [`Body::for_each_operand`]. Non-operand `ExprId` slots and
    /// structural children are skipped. A `&mut` walk cannot filter the shared
    /// `Slot` one, so the match is restated here; a debug assertion compares
    /// the two slot counts on every call.
    pub fn for_each_operand_mut(&mut self, node: NodeRef, mut f: impl FnMut(&mut Operand)) {
        #[cfg(debug_assertions)]
        let expected = {
            let mut n = 0usize;
            self.for_each_operand(node, |_| n += 1);
            n
        };
        #[cfg(debug_assertions)]
        let mut seen = 0usize;
        #[cfg(debug_assertions)]
        let mut f = |o: &mut Operand| {
            seen += 1;
            f(o);
        };
        self.for_each_operand_mut_inner(node, &mut f);
        #[cfg(debug_assertions)]
        assert_eq!(
            seen, expected,
            "operand slots of {node:?} disagree between `for_each_operand` and \
             `for_each_operand_mut`"
        );
    }

    fn for_each_operand_mut_inner(&mut self, node: NodeRef, f: &mut impl FnMut(&mut Operand)) {
        match node {
            NodeRef::Block(_) => {}
            NodeRef::Pat(p) => {
                if let PatKind::ConstantValue { expr } = &mut self.pats[p].kind {
                    f(expr);
                }
            }
            NodeRef::Stmt(s) => match &mut self.stmts[s].kind {
                StmtKind::Expr(value) | StmtKind::LetDestructure { value, .. } => f(value),
                StmtKind::Let { value, .. }
                | StmtKind::Return { value }
                | StmtKind::Break { value, .. } => {
                    if let Some(o) = value {
                        f(o);
                    }
                }
                StmtKind::If { condition, .. } => f(condition),
                StmtKind::Loop { .. } | StmtKind::Continue | StmtKind::LabeledBlock { .. } => {}
            },
            NodeRef::Expr(e) => match &mut self.exprs[e].kind {
                ExprKind::GlobalVarSet { value, .. } => f(value),
                ExprKind::Binary { left, right, .. } => {
                    f(left);
                    f(right);
                }
                ExprKind::Unary { expr, .. }
                | ExprKind::Cast { expr, .. }
                | ExprKind::FieldAccess { expr, .. }
                | ExprKind::VariantTag { expr }
                | ExprKind::VariantTest { expr, .. }
                | ExprKind::VariantPayload { expr, .. }
                | ExprKind::Assign { value: expr, .. } => f(expr),
                ExprKind::Index { expr, index } => {
                    f(expr);
                    f(index);
                }
                ExprKind::Call { args, .. } => {
                    for a in args {
                        f(&mut a.expr);
                    }
                }
                ExprKind::CmRawCall { args, .. } => {
                    for a in args {
                        f(a);
                    }
                }
                ExprKind::If { condition, .. } => f(condition),
                ExprKind::Match { expr, arms } => {
                    f(expr);
                    for arm in arms {
                        if let Some(g) = &mut arm.guard {
                            f(g);
                        }
                        f(&mut arm.body);
                    }
                }
                ExprKind::StructLiteral { fields, .. } => {
                    for fld in fields {
                        f(&mut fld.value);
                    }
                }
                ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                    for el in elements {
                        f(el);
                    }
                }
                ExprKind::IndirectCall { callee, args, .. } => {
                    f(callee);
                    for a in args {
                        f(a);
                    }
                }
                ExprKind::ClosureToCanonical { functor, .. } => f(functor),
                ExprKind::VariantConstruct { payload, .. } => f(payload),
                ExprKind::Switch { scrutinee, .. } => f(scrutinee),
                ExprKind::PackedArray(_)
                | ExprKind::Dead
                | ExprKind::Local { .. }
                | ExprKind::GlobalVarGet { .. }
                | ExprKind::EnumConstruct { .. }
                | ExprKind::LabeledBlock { .. } => {}
            },
        }
    }

    /// Replace one operand slot of `node` holding `Operand::Value(from)` with
    /// `new`, returning whether a slot changed. One slot per call, so a caller
    /// planting an expression mints a fresh node for each rather than hanging
    /// one id under two parents; loop until it returns `false`.
    pub fn replace_value_operand_once(
        &mut self,
        node: NodeRef,
        from: ValueId,
        new: Operand,
    ) -> bool {
        let mut done = false;
        self.for_each_operand_mut(node, |o| {
            if !done && *o == Operand::Value(from) {
                *o = new;
                done = true;
            }
        });
        done
    }

    /// Replace every direct operand child of `node` equal to `Operand::Expr(target)`
    /// with `new`, returning whether any slot changed. Used by the engine to promote
    /// a folded subtree to an `Operand::Value` in its parent.
    pub fn replace_operand_to(&mut self, node: NodeRef, target: ExprId, new: Operand) -> bool {
        let mut changed = false;
        self.for_each_operand_mut(node, |o| {
            if *o == Operand::Expr(target) {
                *o = new;
                changed = true;
            }
        });
        changed
    }

    /// The span of any arena node, so a rewrite that mints a node in a slot can
    /// keep the position of what it replaces.
    pub fn span_of(&self, node: NodeRef) -> Span {
        match node {
            NodeRef::Expr(e) => self.exprs[e].span,
            NodeRef::Stmt(s) => self.stmts[s].span,
            NodeRef::Block(b) => self.blocks[b].span,
            NodeRef::Pat(p) => self.pats[p].span,
        }
    }

    /// Invoke `f` on every id-bearing child of `node`, in source order.
    /// Arms / fields / call args are transparent (their inline child ids are
    /// visited directly). Leaf nodes invoke `f` zero times.
    ///
    /// A promoted pure value (`Operand::Value`) has no skeleton child, so an
    /// operand slot yields one only when it holds an `Operand::Expr`; a pass
    /// whose census must also see what a promoted value reads walks
    /// [`Body::for_each_operand`] beside this.
    pub fn for_each_child(&self, node: NodeRef, mut f: impl FnMut(NodeRef)) {
        self.for_each_slot(node, &mut |slot| match slot {
            Slot::Operand(Operand::Expr(e)) => f(NodeRef::Expr(e)),
            Slot::Operand(Operand::Value(_)) => {}
            Slot::Node(child) => f(child),
        });
    }

    /// Invoke `f` on what every `break label` in `node`'s subtree carries. A
    /// nested block re-using the label takes its own breaks, so the walk stops
    /// there. `f` returns `false` to stop the walk, and so does this.
    fn walk_breaks_to(
        &self,
        node: NodeRef,
        label: &str,
        f: &mut impl FnMut(Option<Operand>) -> bool,
    ) -> bool {
        match node {
            NodeRef::Stmt(s) => match &self.stmts[s].kind {
                StmtKind::Break {
                    label: Some(l),
                    value,
                } if l == label => {
                    if !f(*value) {
                        return false;
                    }
                }
                StmtKind::LabeledBlock { label: l, .. } if l == label => return true,
                _ => {}
            },
            NodeRef::Expr(e) => {
                if let ExprKind::LabeledBlock { label: l, .. } = &self.exprs[e].kind
                    && l == label
                {
                    return true;
                }
            }
            _ => {}
        }
        let mut go = true;
        self.for_each_child(node, |c| {
            if go {
                go = self.walk_breaks_to(c, label, f);
            }
        });
        go
    }

    /// Whether some `break label` in `node`'s subtree names `label`.
    ///
    /// Every block in the IR is labeled, so this is what tells a block that
    /// merely groups statements from one a `break` can exit early.
    pub fn breaks_to(&self, node: NodeRef, label: &str) -> bool {
        !self.walk_breaks_to(node, label, &mut |_| false)
    }

    /// The value of every `break label: v` in `node`'s subtree, or `None` where
    /// one breaks to `label` without a value.
    pub fn break_values_to(&self, node: NodeRef, label: &str) -> Option<Vec<Operand>> {
        let mut values = Vec::new();
        self.walk_breaks_to(node, label, &mut |v| v.map(|v| values.push(v)).is_some())
            .then_some(values)
    }

    /// `e` as a block whose value is its tail statement — the shape a pass may
    /// look through. A `break LABEL: v` produces the block's value too, from a
    /// point the tail never reaches, so a block one names is not one of these.
    pub fn unbroken_block(&self, e: ExprId) -> Option<BlockId> {
        let ExprKind::LabeledBlock { block, label, .. } = &self.exprs[e].kind else {
            return None;
        };
        (!self.breaks_to(NodeRef::Block(*block), label)).then_some(*block)
    }

    /// Whether `node` binds `local` — a `let` or a pattern binding. A node, not
    /// its subtree: what walks it is the caller's own walk.
    pub fn binds_local(&self, node: NodeRef, local: u32) -> bool {
        self.bound_local(node) == Some(local)
    }

    /// The local `node` declares: a `let`'s or a binding pattern's.
    pub fn bound_local(&self, node: NodeRef) -> Option<u32> {
        match node {
            NodeRef::Stmt(id) => {
                if let StmtKind::Let { local_index, .. } = &self.stmts[id].kind {
                    Some(*local_index)
                } else {
                    None
                }
            }
            NodeRef::Pat(id) => {
                if let PatKind::Binding { local_index, .. } = &self.pats[id].kind {
                    Some(*local_index)
                } else {
                    None
                }
            }
            NodeRef::Expr(_) | NodeRef::Block(_) => None,
        }
    }

    /// Whether `s` takes control elsewhere, so nothing after it runs.
    pub fn terminates(&self, s: StmtId) -> bool {
        matches!(
            self.stmts[s].kind,
            StmtKind::Break { .. } | StmtKind::Return { .. } | StmtKind::Continue
        )
    }

    /// Whether `block` can reach its end and produce a value there.
    pub fn falls_through(&self, block: BlockId) -> bool {
        !self.blocks[block]
            .stmts
            .last()
            .is_some_and(|&s| self.terminates(s) || self.loops_forever(s))
    }

    /// Whether `s` is a `loop` no unlabeled `break` leaves, so only a jump past
    /// it ends it. A nested loop takes its own unlabeled breaks.
    pub fn loops_forever(&self, s: StmtId) -> bool {
        struct Search(bool);
        impl NirRefVisitor for Search {
            fn visit_node(&mut self, body: &Body, node: NodeRef) {
                if let NodeRef::Stmt(s) = node {
                    match body.stmts[s].kind {
                        StmtKind::Loop { .. } => return,
                        StmtKind::Break { label: None, .. } => self.0 = true,
                        _ => {}
                    }
                }
                self.walk_node(body, node);
            }
        }
        let StmtKind::Loop { body } = self.stmts[s].kind else {
            return false;
        };
        let mut search = Search(false);
        search.visit_node(self, NodeRef::Block(body));
        !search.0
    }

    /// Whether `block`, jumping nowhere on the way, ends in a call typed `!`
    /// (a failed check's panic), which traps or runs forever: nothing after it
    /// runs, so nothing it reads or writes is seen by what follows.
    pub fn ends_unseen(&self, block: BlockId, types: &TypeTable) -> bool {
        let ends_in_never = self.blocks[block].stmts.last().is_some_and(|&last| {
            matches!(&self.stmts[last].kind, StmtKind::Expr(op)
                if op.as_expr().is_some_and(|e| types.is_never(self.exprs[e].type_id)))
        });
        ends_in_never
            && self
                .find_in_nodes_under(NodeRef::Block(block), |node| match node {
                    NodeRef::Stmt(inner) => self.terminates(inner).then_some(()),
                    NodeRef::Expr(_) | NodeRef::Block(_) | NodeRef::Pat(_) => None,
                })
                .is_none()
    }

    /// Every point that produces the value of the labeled block at `e`: what
    /// each `break LABEL:` carries — `None` for a value-less one — and the
    /// trailing statement where control can reach it. `None` for anything but a
    /// labeled block.
    ///
    /// A nested block re-using the label takes its own breaks, so the walk stops
    /// there, as [`Body::breaks_to`] does.
    pub fn block_exits(&self, e: ExprId) -> Option<Vec<Option<Operand>>> {
        let ExprKind::LabeledBlock { label, block, .. } = &self.exprs[e].kind else {
            return None;
        };
        let mut out = Vec::new();
        self.walk_breaks_to(NodeRef::Block(*block), label, &mut |v| {
            out.push(v);
            true
        });
        // An `Expr` tail is never a terminator, so reaching it is the same
        // question as it being there.
        if let Some(v) = self.block_tail(*block) {
            out.push(Some(v));
        }
        Some(out)
    }

    /// The local an argument hands over whole: one it reads, bare or as the
    /// promoted value standing for such a read, or references with `&`.
    pub fn argument_local(&self, op: Operand) -> Option<u32> {
        match op {
            Operand::Expr(e) => match self.exprs[e].kind {
                ExprKind::Local { index, .. } => Some(index),
                ExprKind::Unary {
                    op: NirUnaryOp::Ref,
                    expr,
                } => self.argument_local(expr),
                _ => None,
            },
            Operand::Value(v) => match self.values.kind(v) {
                ValueKind::Opaque(oid) => Some(self.values.promoted_opaque_local(*oid)),
                _ => None,
            },
        }
    }

    /// Hands `leaf` each expression `e`'s value can be, by the path that runs:
    /// `e` itself, or through an `if`, a `match` or a `switch` the value of
    /// each arm, and through a labeled block each `break` value and its tail.
    /// A pool value is no expression and is left out.
    pub fn for_each_value_leaf(&self, e: ExprId, leaf: &mut dyn FnMut(ExprId)) {
        let of_operand = |op: Option<Operand>, leaf: &mut dyn FnMut(ExprId)| {
            if let Some(Operand::Expr(e)) = op {
                self.for_each_value_leaf(e, leaf);
            }
        };
        match &self.exprs[e].kind {
            ExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                of_operand(self.block_tail(*then_branch), leaf);
                of_operand(else_branch.and_then(|b| self.block_tail(b)), leaf);
            }
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    of_operand(Some(arm.body), leaf);
                }
            }
            ExprKind::Switch { arms, default, .. } => {
                for &arm in arms.iter().chain([default]) {
                    of_operand(self.block_tail(arm), leaf);
                }
            }
            ExprKind::LabeledBlock { .. } => {
                for exit in self.block_exits(e).into_iter().flatten() {
                    of_operand(exit, leaf);
                }
            }
            _ => leaf(e),
        }
    }

    /// The operand of `block`'s last statement, where that statement is an `Expr`.
    pub fn block_tail(&self, block: BlockId) -> Option<Operand> {
        match self.stmts[*self.blocks[block].stmts.last()?].kind {
            StmtKind::Expr(op) => Some(op),
            _ => None,
        }
    }

    /// The one operand `e` yields, or `None` where more than one point produces
    /// its value and no single operand names it.
    pub fn block_yield(&self, e: ExprId) -> Option<Operand> {
        match self.block_exits(e)?.as_slice() {
            [Some(one)] => Some(*one),
            _ => None,
        }
    }

    /// Whether some step of the place `e`, its root included, may name storage
    /// rather than hold a value ([`TypeTable::is_reference`]): what it
    /// reaches the frame need not own. Past a step that is no place, every step
    /// might be.
    pub fn place_crosses_reference(&self, e: ExprId, types: &TypeTable) -> bool {
        let mut cur = e;
        loop {
            if types.is_spelled_reference(self.exprs[cur].type_id) {
                return true;
            }
            let inner = match &self.exprs[cur].kind {
                ExprKind::Local { .. } => return false,
                ExprKind::Unary { expr: inner, .. }
                | ExprKind::Cast { expr: inner, .. }
                | ExprKind::FieldAccess { expr: inner, .. }
                | ExprKind::VariantPayload { expr: inner, .. }
                | ExprKind::Index { expr: inner, .. } => Some(*inner),
                _ => self.block_yield(cur),
            };
            match inner.and_then(Operand::as_expr) {
                Some(inner) => cur = inner,
                None => return true,
            }
        }
    }

    /// Invoke `f` on every operand slot of `node`, in source order — including
    /// a promoted [`Operand::Value`], which [`Body::for_each_child`] drops for
    /// want of a skeleton node. Non-operand id slots (`Assign::target`) and
    /// structural children (blocks, patterns) are not operands and are skipped.
    ///
    /// This and [`Body::for_each_child`] filter one description of the node
    /// structure (`Slot`), so a variant added to the arena cannot be seen by
    /// one and missed by the other.
    pub fn for_each_operand(&self, node: NodeRef, mut f: impl FnMut(Operand)) {
        self.for_each_slot(node, &mut |slot| {
            if let Slot::Operand(o) = slot {
                f(o);
            }
        });
    }

    /// The node's shape, in source order: every operand slot and every
    /// structural / non-operand id child. The two shared walks above filter
    /// this; [`Body::for_each_operand_mut`] is the one restatement, and is
    /// checked against it.
    fn for_each_slot(&self, node: NodeRef, f: &mut impl FnMut(Slot)) {
        match node {
            NodeRef::Block(b) => {
                for s in &self.blocks[b].stmts {
                    f(Slot::Node(NodeRef::Stmt(*s)));
                }
            }
            NodeRef::Stmt(s) => match &self.stmts[s].kind {
                StmtKind::Expr(e) => f(Slot::Operand(*e)),
                StmtKind::Let { value, .. } | StmtKind::Return { value } => {
                    if let Some(o) = value {
                        f(Slot::Operand(*o));
                    }
                }
                StmtKind::If {
                    condition,
                    then_block,
                    else_block,
                } => {
                    f(Slot::Operand(*condition));
                    f(Slot::Node(NodeRef::Block(*then_block)));
                    if let Some(b) = else_block {
                        f(Slot::Node(NodeRef::Block(*b)));
                    }
                }
                StmtKind::Loop { body } => f(Slot::Node(NodeRef::Block(*body))),
                StmtKind::Break { value, .. } => {
                    if let Some(o) = value {
                        f(Slot::Operand(*o));
                    }
                }
                StmtKind::Continue => {}
                StmtKind::LabeledBlock { block, .. } => f(Slot::Node(NodeRef::Block(*block))),
                StmtKind::LetDestructure { pattern, value, .. } => {
                    f(Slot::Node(NodeRef::Pat(*pattern)));
                    f(Slot::Operand(*value));
                }
            },
            NodeRef::Pat(p) => match &self.pats[p].kind {
                PatKind::Wildcard
                | PatKind::Binding { .. }
                | PatKind::Literal(_)
                | PatKind::Enum { .. }
                | PatKind::Range { .. } => {}
                PatKind::Tuple(ps, _) | PatKind::Or(ps) => {
                    for p in ps {
                        f(Slot::Node(NodeRef::Pat(*p)));
                    }
                }
                PatKind::Variant { bindings, .. } => {
                    for p in bindings {
                        f(Slot::Node(NodeRef::Pat(*p)));
                    }
                }
                PatKind::Struct { fields, .. } => {
                    for fld in fields {
                        f(Slot::Node(NodeRef::Pat(fld.pattern)));
                    }
                }
                PatKind::ConstantValue { expr } => f(Slot::Operand(*expr)),
            },
            NodeRef::Expr(e) => match &self.exprs[e].kind {
                ExprKind::PackedArray(_)
                | ExprKind::Dead
                | ExprKind::Local { .. }
                | ExprKind::GlobalVarGet { .. }
                | ExprKind::EnumConstruct { .. } => {}
                ExprKind::GlobalVarSet { value, .. } => f(Slot::Operand(*value)),
                ExprKind::Binary { left, right, .. } => {
                    f(Slot::Operand(*left));
                    f(Slot::Operand(*right));
                }
                ExprKind::Unary { expr, .. }
                | ExprKind::Cast { expr, .. }
                | ExprKind::FieldAccess { expr, .. }
                | ExprKind::VariantTag { expr }
                | ExprKind::VariantTest { expr, .. }
                | ExprKind::VariantPayload { expr, .. } => f(Slot::Operand(*expr)),
                ExprKind::Assign { target, value } => {
                    f(Slot::Node(NodeRef::Expr(*target)));
                    f(Slot::Operand(*value));
                }
                ExprKind::Index { expr, index } => {
                    f(Slot::Operand(*expr));
                    f(Slot::Operand(*index));
                }
                ExprKind::Call { args, .. } => {
                    for a in args {
                        f(Slot::Operand(a.expr));
                    }
                }
                ExprKind::CmRawCall { args, .. } => {
                    for a in args {
                        f(Slot::Operand(*a));
                    }
                }
                ExprKind::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    f(Slot::Operand(*condition));
                    f(Slot::Node(NodeRef::Block(*then_branch)));
                    if let Some(b) = else_branch {
                        f(Slot::Node(NodeRef::Block(*b)));
                    }
                }
                ExprKind::Match { expr, arms } => {
                    f(Slot::Operand(*expr));
                    for arm in arms {
                        f(Slot::Node(NodeRef::Pat(arm.pattern)));
                        if let Some(g) = arm.guard {
                            f(Slot::Operand(g));
                        }
                        f(Slot::Operand(arm.body));
                    }
                }
                ExprKind::StructLiteral { fields, .. } => {
                    for fld in fields {
                        f(Slot::Operand(fld.value));
                    }
                }
                ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
                    for el in elements {
                        f(Slot::Operand(*el));
                    }
                }
                ExprKind::IndirectCall { callee, args, .. } => {
                    f(Slot::Operand(*callee));
                    for a in args {
                        f(Slot::Operand(*a));
                    }
                }
                ExprKind::ClosureToCanonical { functor, .. } => f(Slot::Operand(*functor)),
                ExprKind::VariantConstruct { payload, .. } => f(Slot::Operand(*payload)),
                ExprKind::LabeledBlock { block, .. } => f(Slot::Node(NodeRef::Block(*block))),
                ExprKind::Switch {
                    scrutinee,
                    arms,
                    default,
                    ..
                } => {
                    f(Slot::Operand(*scrutinee));
                    for a in arms {
                        f(Slot::Node(NodeRef::Block(*a)));
                    }
                    f(Slot::Node(NodeRef::Block(*default)));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expr(body: &mut Body, kind: ExprKind) -> ExprId {
        body.exprs.push(ExprNode {
            kind,
            type_id: TypeId(0),
            span: Span::default(),
        })
    }

    /// `let b = a` without the copy names the object `a` names, as a copy-free
    /// binding of `a.f` names the one in `a.f`: a write through `b` lands
    /// where `a` points.
    #[test]
    fn a_copy_free_binding_of_a_local_is_an_interior_binding() {
        let mut body = Body::empty();
        let a = expr(
            &mut body,
            ExprKind::Local {
                index: 0,
                name: "a".to_string(),
            },
        );
        let bind = |skip_value_copy| StmtNode {
            kind: StmtKind::Let {
                name: "b".to_string(),
                local_index: 1,
                is_mut: false,
                type_id: TypeId(0),
                value: Some(Operand::Expr(a)),
                skip_value_copy,
            },
            span: Span::default(),
        };
        let copy_free = body.stmts.push(bind(true));
        let copied = body.stmts.push(bind(false));
        assert_eq!(body.interior_binding(copy_free), Some((1, 0)));
        assert_eq!(body.interior_binding(copied), None);
    }

    #[test]
    fn a_clone_shares_its_contents_until_either_side_is_written() {
        let mut source = Tracked::new(vec![1]);
        let mut copy = source.clone();
        assert_eq!(copy.contents(), source.contents());
        assert_ne!(copy.version(), source.version());

        copy.push(2);
        assert_ne!(copy.contents(), source.contents());

        let mut second = source.clone();
        source.push(3);
        assert_ne!(second.contents(), source.contents());
        second.push(4);
        assert_ne!(second.contents(), source.contents());
        assert_ne!(second.contents(), copy.contents());
    }

    #[test]
    fn storage_reach_takes_the_receiver_from_its_verdict_and_the_rest_from_mut() {
        let arg = |i: usize, is_mut: bool| ArenaCallArg {
            expr: Operand::Expr(ExprId::new(i)),
            is_mut,
        };
        let args = CallArgs::method(arg(0, false), [arg(1, true), arg(2, false)]);
        let reach = |receiver_reaches| {
            args.with_storage_reach(receiver_reaches)
                .map(|(a, reaches)| (a.expr, reaches))
                .collect::<Vec<_>>()
        };
        let at = |i| Operand::Expr(ExprId::new(i));
        assert_eq!(reach(true), [(at(0), true), (at(1), true), (at(2), false)]);
        assert_eq!(
            reach(false),
            [(at(0), false), (at(1), true), (at(2), false)]
        );
    }

    /// A body whose root holds `live` statements of one local each, with
    /// `orphans` more expressions in the arena.
    fn body_with(live: u32, orphans: u32) -> Body {
        let mut body = Body::empty();
        let local = |index| ExprKind::Local {
            index,
            name: format!("l{index}"),
        };
        for index in 0..orphans {
            expr(&mut body, local(live + index));
        }
        let stmts = (0..live)
            .map(|index| {
                let e = expr(&mut body, local(index));
                body.stmts.push(StmtNode {
                    kind: StmtKind::Expr(Operand::Expr(e)),
                    span: Span::default(),
                })
            })
            .collect();
        let root = body.blocks.push(BlockNode {
            stmts,
            span: Span::default(),
        });
        body.set_root(root);
        body
    }

    #[test]
    fn compacting_keeps_the_live_tree_and_drops_the_rest() {
        let mut body = body_with(3, 5);
        body.compact();
        assert_eq!((body.exprs.len(), body.stmts.len()), (3, 3));
        let mut read = Vec::new();
        body.for_each_reachable_node(|node| {
            if let NodeRef::Expr(e) = node
                && let ExprKind::Local { index, .. } = body.exprs[e].kind
            {
                read.push(index);
            }
        });
        assert_eq!(read, [0, 1, 2]);
    }

    #[test]
    fn compacting_leaves_a_body_with_few_orphans_alone() {
        for mut body in [body_with(8, 1), body_with(1, 0)] {
            let version = body.version();
            body.compact();
            assert_eq!(body.version(), version);
        }
    }

    #[test]
    fn for_each_operand_yields_the_promoted_value_for_each_child_drops() {
        let mut body = Body::empty();
        let left = expr(
            &mut body,
            ExprKind::Local {
                index: 0,
                name: "a".to_string(),
            },
        );
        let right = body.values.canonical_local(1, TypeId(0));
        let add = expr(
            &mut body,
            ExprKind::Binary {
                left: Operand::Expr(left),
                op: NirBinaryOp::Add,
                right: Operand::Value(right),
            },
        );

        let mut children = Vec::new();
        body.for_each_child(NodeRef::Expr(add), |c| children.push(c));
        assert_eq!(children, vec![NodeRef::Expr(left)]);

        let mut operands = Vec::new();
        body.for_each_operand(NodeRef::Expr(add), |o| operands.push(o));
        assert_eq!(
            operands,
            vec![Operand::Expr(left), Operand::Value(right)],
            "operand order must match the skeleton child order"
        );
    }

    #[test]
    fn for_each_operand_skips_non_operand_id_slots() {
        let mut body = Body::empty();
        let target = expr(
            &mut body,
            ExprKind::Local {
                index: 0,
                name: "a".to_string(),
            },
        );
        let value = body.values.canonical_local(1, TypeId(0));
        let assign = expr(
            &mut body,
            ExprKind::Assign {
                target,
                value: Operand::Value(value),
            },
        );

        let mut operands = Vec::new();
        body.for_each_operand(NodeRef::Expr(assign), |o| operands.push(o));
        assert_eq!(operands, vec![Operand::Value(value)]);
    }
}
