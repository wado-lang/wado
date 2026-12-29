//! NIR Value Graph (Layer 2): a hash-consed DAG where structurally-equivalent
//! values share one [`ValueId`]. CSE is pure hash-consing, with no e-class
//! merges, so an id is stable once allocated; the skeleton arena references
//! pure operands by id and holds none itself. Built lazily per function by
//! [`crate::nir_engine::Engine::value`]. See WEP 2026-06-05.

pub mod builder;

use std::ops::ControlFlow;

use crate::const_eval::{Value, eval_binary, eval_cast, eval_unary, is_int_prim, prim_of};
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{NirBinaryOp, NirUnaryOp};
use crate::optimize::pass_dump;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;
use crate::type_table::TypeTable;

/// The kind that names `value` at `ty`: [`value_kind_to_const`]'s inverse. A
/// scalar ([`Value::is_scalar`]) unboxes; anything else is a boxed
/// [`ValueKind::Const`].
pub(crate) fn constant_kind(value: &Value, ty: TypeId) -> ValueKind {
    match value {
        Value::Int { value, .. } => ValueKind::Int(*value, ty),
        Value::Float { value, .. } => ValueKind::Float(value.to_bits(), ty),
        Value::Bool(b) => ValueKind::Bool(*b),
        Value::Char(c) => ValueKind::Char(*c),
        Value::Null => ValueKind::Null,
        Value::Unit => ValueKind::Unit,
        Value::Variant {
            type_id,
            case_index,
            payload: None,
        } => ValueKind::UnitCase {
            variant_type: *type_id,
            case_index: *case_index,
        },
        Value::Aggregate { .. } | Value::Seq { .. } | Value::Variant { .. } => {
            ValueKind::Const(ConstKey::new(value.clone()), ty)
        }
    }
}

/// The kind `null` takes at `ty`: `Option`'s `None` there, the bare reference
/// placeholder anywhere else.
pub(crate) fn null_kind(ty: TypeId, types: &TypeTable) -> ValueKind {
    match types.null_case(ty) {
        Some(case_index) => ValueKind::UnitCase {
            variant_type: ty,
            case_index,
        },
        None => ValueKind::Null,
    }
}

/// The constant a [`ValueKind`] denotes, as niri's
/// [`crate::const_eval::Value`] — the one projection between the two, which
/// everything else delegates to.
///
/// `prim` is the operand's resolved primitive type. A scalar yields `None`
/// unless `prim` is a width the evaluator's arithmetic is defined at.
pub(crate) fn value_kind_to_const(kind: &ValueKind, prim: Option<PrimitiveType>) -> Option<Value> {
    Some(match kind {
        ValueKind::Int(value, _) => {
            let prim = prim.filter(|p| is_int_prim(*p))?;
            Value::Int {
                value: *value,
                prim,
            }
        }
        ValueKind::Float(bits, _) => {
            let prim = prim.filter(|p| matches!(p, PrimitiveType::F32 | PrimitiveType::F64))?;
            Value::Float {
                value: f64::from_bits(*bits),
                prim,
            }
        }
        ValueKind::Bool(b) => Value::Bool(*b),
        ValueKind::Char(c) => Value::Char(*c),
        ValueKind::Const(key, _) => key.value().clone(),
        ValueKind::Null => Value::Null,
        ValueKind::Unit => Value::Unit,
        ValueKind::UnitCase {
            variant_type,
            case_index,
        } => Value::Variant {
            type_id: *variant_type,
            case_index: *case_index,
            payload: None,
        },
        ValueKind::Opaque(_)
        | ValueKind::Binary { .. }
        | ValueKind::Unary { .. }
        | ValueKind::Cast { .. }
        | ValueKind::Select { .. }
        | ValueKind::LoopPhi { .. }
        | ValueKind::FieldAccess { .. } => return None,
    })
}

/// Identity view of a compile-time constant, so the pool can hash-cons one.
///
/// [`crate::const_eval::Value`]'s `PartialEq` is numeric (`NaN != NaN`,
/// `+0.0 == -0.0`); a hash-cons key needs identity. Wrapping rather than giving
/// the value `Eq` keeps both honest.
#[derive(Clone, Debug)]
pub struct ConstKey(Value);

impl ConstKey {
    #[must_use]
    pub fn new(value: Value) -> Self {
        Self(value)
    }

    #[must_use]
    pub fn value(&self) -> &Value {
        &self.0
    }
}

impl PartialEq for ConstKey {
    fn eq(&self, other: &Self) -> bool {
        const_identity_eq(&self.0, &other.0)
    }
}

impl Eq for ConstKey {}

impl std::hash::Hash for ConstKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        const_identity_hash(&self.0, state);
    }
}

/// Structural equality under the identity relation: floats compare by bit
/// pattern, so `NaN` equals itself and `+0.0` differs from `-0.0`.
fn const_identity_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (
            Value::Int {
                value: av,
                prim: ap,
            },
            Value::Int {
                value: bv,
                prim: bp,
            },
        ) => av == bv && ap == bp,
        (
            Value::Float {
                value: av,
                prim: ap,
            },
            Value::Float {
                value: bv,
                prim: bp,
            },
        ) => av.to_bits() == bv.to_bits() && ap == bp,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Char(a), Value::Char(b)) => a == b,
        (Value::Null, Value::Null) | (Value::Unit, Value::Unit) => true,
        (
            Value::Aggregate {
                type_id: at,
                fields: af,
            },
            Value::Aggregate {
                type_id: bt,
                fields: bf,
            },
        ) => {
            at == bt
                && af.len() == bf.len()
                && af
                    .iter()
                    .zip(bf.iter())
                    .all(|((ai, av), (bi, bv))| ai == bi && const_identity_eq(av, bv))
        }
        (
            Value::Seq {
                type_id: at,
                elements: ae,
            },
            Value::Seq {
                type_id: bt,
                elements: be,
            },
        ) => {
            at == bt
                && ae.len() == be.len()
                && ae
                    .iter()
                    .zip(be.iter())
                    .all(|(av, bv)| const_identity_eq(av, bv))
        }
        (
            Value::Variant {
                type_id: at,
                case_index: ac,
                payload: ap,
            },
            Value::Variant {
                type_id: bt,
                case_index: bc,
                payload: bp,
            },
        ) => {
            at == bt
                && ac == bc
                && match (ap, bp) {
                    (None, None) => true,
                    (Some(a), Some(b)) => const_identity_eq(a, b),
                    (None, Some(_)) | (Some(_), None) => false,
                }
        }
        (
            Value::Int { .. }
            | Value::Float { .. }
            | Value::Bool(_)
            | Value::Char(_)
            | Value::Null
            | Value::Unit
            | Value::Aggregate { .. }
            | Value::Seq { .. }
            | Value::Variant { .. },
            _,
        ) => false,
    }
}

/// The hash matching [`const_identity_eq`].
fn const_identity_hash<H: std::hash::Hasher>(v: &Value, state: &mut H) {
    use std::hash::Hash;

    std::mem::discriminant(v).hash(state);
    match v {
        Value::Int { value, prim } => {
            value.hash(state);
            prim.hash(state);
        }
        Value::Float { value, prim } => {
            value.to_bits().hash(state);
            prim.hash(state);
        }
        Value::Bool(b) => b.hash(state),
        Value::Char(c) => c.hash(state),
        Value::Null | Value::Unit => {}
        Value::Aggregate { type_id, fields } => {
            type_id.hash(state);
            fields.len().hash(state);
            for (index, field) in fields.iter() {
                index.hash(state);
                const_identity_hash(field, state);
            }
        }
        Value::Seq { type_id, elements } => {
            type_id.hash(state);
            elements.len().hash(state);
            for element in elements.iter() {
                const_identity_hash(element, state);
            }
        }
        Value::Variant {
            type_id,
            case_index,
            payload,
        } => {
            type_id.hash(state);
            case_index.hash(state);
            match payload {
                Some(p) => const_identity_hash(p, state),
                None => 0u8.hash(state),
            }
        }
    }
}

/// Opaque handle for a pure value. Two structurally-equivalent values share
/// one `ValueId` (hash-consed). Allocated by [`ValuePool::intern`].
///
/// `ValueId`s are scoped to one [`ValuePool`] — passing an id from one pool
/// into another is a logic bug. Pools are per-function in normal use.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ValueId(u32);

impl ValueId {
    /// Raw `u32` view, mainly for debugging / dumping.
    #[inline]
    pub fn index(self) -> u32 {
        self.0
    }
}

/// Fresh anonymous value identity. Used to seed parameters, opaque loop
/// locals, and other unknowns: every `OpaqueId` is unique within one
/// [`ValuePool`], so two `ValueKind::Opaque(a)` and `ValueKind::Opaque(b)`
/// are equal iff `a == b`.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct OpaqueId(u32);

impl OpaqueId {
    /// Raw `u32` view, mainly for debugging.
    #[inline]
    pub fn index(self) -> u32 {
        self.0
    }
}

/// Heap-version tag carried by [`ValueKind::FieldAccess`]. The builder bumps
/// the version on every skeleton node that may write the heap;
/// reads at the same `(receiver, field, heap_ver)` triple share a
/// `ValueId`, automatically forwarding stored values. Granularity is
/// per-`(receiver-root, field)`; `version_of` maxes the per-slot,
/// per-local, per-field, and default generations, so `Ord` is required.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct HeapVersion(u32);

impl HeapVersion {
    /// The initial version, used at function entry / loop entry.
    pub const INITIAL: HeapVersion = HeapVersion(0);

    /// Monotonically advance to the next version.
    #[inline]
    pub fn bump(self) -> Self {
        HeapVersion(self.0 + 1)
    }

    /// Raw `u32` view, mainly for debugging.
    #[inline]
    pub fn index(self) -> u32 {
        self.0
    }
}

/// A pure-value expression. Hash-consed by structural equality.
///
/// Side-effecting nodes (`Call`, `Assign`-to-heap, …) stay in the skeleton
/// arena, which names a pure operand by
/// [`crate::nir_arena::Operand::Value`] — there is no `ExprId` → `ValueId`
/// side-table.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum ValueKind {
    // ---- Literals ----
    /// An integer constant with its source `TypeId`. The type is part of the
    /// hash-cons key so a width-erased `7: i32` and `7: i64` are distinct values
    /// (extraction reads the width from the type) — the precondition for
    /// promoting integer values into operand slots before WIR build. Construct
    /// via [`ValuePool::int_typed`]; never `Int(_, _)` directly outside the pool.
    Int(u64, TypeId),
    /// `f64` bit pattern with its source `TypeId`. Distinct NaN payloads and
    /// `+0.0` / `-0.0` are distinct values; the type distinguishes `0.0: f32`
    /// from `0.0: f64`. Algebraic rules over floats must consult numeric
    /// equality separately — runtime `==` is not this relation.
    Float(u64, TypeId),
    Bool(bool),
    Char(char),
    /// A bare reference placeholder. It builds no variant case: `Option`'s
    /// `None`, `null` in source, is a [`Self::UnitCase`].
    Null,
    Unit,
    /// A payload-less case of `variant_type`. The type is part of the
    /// hash-cons key, so the case a value builds is read off the value alone.
    UnitCase {
        variant_type: TypeId,
        case_index: u32,
    },
    /// A constant the scalar cases above cannot name: a `String`, a `List`, a
    /// struct, a variant.
    ///
    /// The scalar cases stay separate because they key on a `TypeId` where
    /// [`crate::const_eval::Value`] keys on a `PrimitiveType`, which cannot
    /// name an enum, a `flags`, or a newtype.
    ///
    /// Invariant: a constant a scalar case *can* name is never a `Const`, so
    /// one constant has one `ValueId`. [`ValuePool::constant`] decides.
    Const(ConstKey, TypeId),

    // ---- Opaque ----
    /// Anonymous unknown. Used for parameters and loop locals; a recognised
    /// induction would be a tagged form of this, which nothing wants yet.
    Opaque(OpaqueId),

    // ---- Pure arithmetic ----
    /// `lhs op rhs` with its result `TypeId`. The result type is part of the
    /// hash-cons key (like `Int` / `Float`) so the value carries its own width:
    /// extraction reads the op width from `ty` rather than a last-write
    /// `set_type`, and two structurally-equal ops at different widths never share
    /// an id. Operand widths come from each operand value's own `ty` recursively.
    Binary {
        op: NirBinaryOp,
        lhs: ValueId,
        rhs: ValueId,
        ty: TypeId,
    },
    Unary {
        op: NirUnaryOp,
        operand: ValueId,
        ty: TypeId,
    },
    Cast {
        operand: ValueId,
        target: TypeId,
    },

    // ---- Structural merge / loop recurrence ----
    /// Result of a structural If / Match / Switch endpoint:
    /// `if cond then then_v else else_v`. The builder constructs these at
    /// merge points where a local's value differs across arms.
    Select {
        cond: ValueId,
        then: ValueId,
        else_: ValueId,
    },
    /// Loop-recurrence placeholder. `entry` is the value at loop entry;
    /// `body_iter` is the value after one iteration of the loop body, kept an
    /// `Opaque` until a rule wants induction recognition.
    LoopPhi {
        entry: ValueId,
        body_iter: ValueId,
    },

    // ---- Heap-bearing reads ----
    /// `receiver.field_index` at the given heap version. `field_index`
    /// rather than `field_name` because the receiver `ValueId` already
    /// pins the type: indices that collide across types belong to
    /// distinct receivers.
    FieldAccess {
        receiver: ValueId,
        field_index: u32,
        heap_ver: HeapVersion,
    },
}

/// An operand constant by what it is and the type recorded for it: promotion
/// gives each occurrence a `ValueId` of its own, so a key comparing values
/// compares these.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ConstIdentity(OperandLiteral, Option<TypeId>);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum OperandLiteral {
    Int(u64),
    Float(u64),
    Bool(bool),
    Char(char),
    Null,
    Unit,
    UnitCase(TypeId, u32),
}

impl ValueKind {
    /// Whether this value denotes a compile-time constant. Ask, never re-list
    /// the cases at a call site.
    #[must_use]
    pub fn is_constant(&self) -> bool {
        match self {
            Self::Int(..)
            | Self::Float(..)
            | Self::Bool(_)
            | Self::Char(_)
            | Self::Null
            | Self::Unit
            | Self::UnitCase { .. }
            | Self::Const(..) => true,
            Self::Opaque(_)
            | Self::Binary { .. }
            | Self::Unary { .. }
            | Self::Cast { .. }
            | Self::Select { .. }
            | Self::LoopPhi { .. }
            | Self::FieldAccess { .. } => false,
        }
    }

    /// Whether this constant may be frozen into an operand slot: it lowers to a
    /// `const` instruction, or a payload-less case's tag alone, so a rule may
    /// duplicate it at a use site. A [`Self::Const`] aggregate may not —
    /// materialising one is an allocation `const_object_globalization` places.
    #[must_use]
    pub fn is_operand_constant(&self) -> bool {
        match self {
            Self::Int(..)
            | Self::Float(..)
            | Self::Bool(_)
            | Self::Char(_)
            | Self::Null
            | Self::Unit
            | Self::UnitCase { .. } => true,
            Self::Const(..)
            | Self::Opaque(_)
            | Self::Binary { .. }
            | Self::Unary { .. }
            | Self::Cast { .. }
            | Self::Select { .. }
            | Self::LoopPhi { .. }
            | Self::FieldAccess { .. } => false,
        }
    }

    /// The integer this value denotes, with the type it was interned under.
    #[must_use]
    pub fn as_int(&self) -> Option<(u64, TypeId)> {
        match self {
            Self::Int(value, ty) => Some((*value, *ty)),
            Self::Float(..)
            | Self::Bool(_)
            | Self::Char(_)
            | Self::Null
            | Self::Unit
            | Self::UnitCase { .. }
            | Self::Const(..)
            | Self::Opaque(_)
            | Self::Binary { .. }
            | Self::Unary { .. }
            | Self::Cast { .. }
            | Self::Select { .. }
            | Self::LoopPhi { .. }
            | Self::FieldAccess { .. } => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(..)
            | Self::Float(..)
            | Self::Char(_)
            | Self::Null
            | Self::Unit
            | Self::UnitCase { .. }
            | Self::Const(..)
            | Self::Opaque(_)
            | Self::Binary { .. }
            | Self::Unary { .. }
            | Self::Cast { .. }
            | Self::Select { .. }
            | Self::LoopPhi { .. }
            | Self::FieldAccess { .. } => None,
        }
    }

    #[must_use]
    pub fn as_char(&self) -> Option<char> {
        match self {
            Self::Char(c) => Some(*c),
            Self::Int(..)
            | Self::Float(..)
            | Self::Bool(_)
            | Self::Null
            | Self::Unit
            | Self::UnitCase { .. }
            | Self::Const(..)
            | Self::Opaque(_)
            | Self::Binary { .. }
            | Self::Unary { .. }
            | Self::Cast { .. }
            | Self::Select { .. }
            | Self::LoopPhi { .. }
            | Self::FieldAccess { .. } => None,
        }
    }
}

/// Which operand a neutral element sits on. Subtraction, division and the
/// shifts are one-sided: `x << 0` is `x`, while `0 << x` is `0` — an absorbing
/// element, which [`neutral_int`] does not claim.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Whether the integer `n`, on `side` of `op`, leaves the other operand
/// unchanged. Integers only: `x + 0.0` is `+0.0` rather than `x` when `x` is
/// `-0.0`, and `x * 1.0` would have to answer for a signalling NaN.
pub fn neutral_int(op: NirBinaryOp, n: u64, side: Side) -> bool {
    match op {
        NirBinaryOp::Add | NirBinaryOp::BitOr | NirBinaryOp::BitXor => n == 0,
        NirBinaryOp::Mul => n == 1,
        NirBinaryOp::Sub | NirBinaryOp::Shl | NirBinaryOp::Shr => side == Side::Right && n == 0,
        NirBinaryOp::Div => side == Side::Right && n == 1,
        // `x & -1` is `x` only at the operand's own width, which a pool entry
        // that recorded no type cannot supply. The rest return a bool or
        // compare, so neither operand is the result.
        NirBinaryOp::BitAnd
        | NirBinaryOp::Mod
        | NirBinaryOp::Eq
        | NirBinaryOp::NotEq
        | NirBinaryOp::Lt
        | NirBinaryOp::LtEq
        | NirBinaryOp::Gt
        | NirBinaryOp::GtEq
        | NirBinaryOp::And
        | NirBinaryOp::Or
        | NirBinaryOp::NotIdentical => false,
    }
}

/// Hash-consed pure-value pool. One instance per function. Also owns the
/// `OpaqueId` counter, so [`ValuePool::fresh_opaque`] returns a
/// pool-unique identity each call.
#[derive(Debug, Default, Clone)]
pub struct ValuePool {
    /// Allocated values, in `ValueId` order. `values[id.index() as usize]`
    /// is the kind for `id`. CSE is pure hash-consing (no e-class merges), so a
    /// `ValueId` is stable once allocated and needs no representative lookup.
    values: Vec<ValueKind>,
    /// Reverse index: kind → `ValueId`, the hash-cons memo. It holds every kind
    /// but `Opaque`: an opaque is fresh by definition, so hashing one shares
    /// nothing, and a builder mints one per escaped local at every call.
    interned: IndexMap<ValueKind, ValueId>,
    /// Per-`ValueId` source type, indexed by raw id. `ValueKind` is type-erased
    /// (an `Int(u64)` carries no width), so extraction — which materialises a
    /// promoted `Operand::Value` back to WIR once the typed `ExprNode` is gone —
    /// reads the value's type here. Populated by the builder / `lower` at
    /// creation; `None` until set.
    types: Vec<Option<TypeId>>,
    /// The local each `Opaque` reads, by `OpaqueId`, which extraction re-emits
    /// as `local.get`. `None` for an opaque with any other origin, which
    /// extraction refuses.
    opaque_locals: Vec<Option<u32>>,
    /// One stable `Opaque(Local idx)` per local, memoized so repeated requests
    /// (e.g. a loop-stability re-seed of a local's reads after maintenance
    /// dropped them) share a single identity — the precondition for matching the
    /// guard's and check's copies of an induction variable or a hoisted bound.
    canonical_locals: IndexMap<u32, ValueId>,
}

impl ValuePool {
    /// A fresh, empty pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// What each `ValueId` denotes: equal in two pools exactly where every
    /// operand reads the same value out of either.
    #[must_use]
    pub fn denotations(&self) -> (&[ValueKind], &[Option<TypeId>], &[Option<u32>]) {
        (&self.values, &self.types, &self.opaque_locals)
    }

    /// The number of distinct values allocated so far.
    #[inline]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no values have been allocated.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Hash-cons: return the `ValueId` for `kind`, allocating a fresh one if no
    /// structurally-equal value exists.
    ///
    /// `kind` is cloned only on a fresh allocation (the clone goes into the
    /// `values` vector); a repeat lookup hits the index and returns the
    /// existing id without copying.
    pub fn intern(&mut self, kind: ValueKind) -> ValueId {
        assert!(
            !matches!(kind, ValueKind::Opaque(_)),
            "an opaque is minted fresh, never interned"
        );
        if let Some(&id) = self.interned.get(&kind) {
            return id;
        }
        // A typed literal carries its width in the kind; record it so extraction
        // (which reads `type_of`) sees it without a separate `set_type` call.
        let carried_type = match &kind {
            ValueKind::Int(_, t)
            | ValueKind::Float(_, t)
            | ValueKind::Const(_, t)
            | ValueKind::Binary { ty: t, .. }
            | ValueKind::Unary { ty: t, .. }
            | ValueKind::Cast { target: t, .. }
            | ValueKind::UnitCase {
                variant_type: t, ..
            } => Some(*t),
            ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::Opaque(_)
            | ValueKind::Select { .. }
            | ValueKind::LoopPhi { .. }
            | ValueKind::FieldAccess { .. } => None,
        };
        let id = self.alloc(kind.clone(), carried_type);
        self.interned.insert(kind, id);
        id
    }

    /// A new `ValueId` for `kind`, shared with no other.
    fn alloc(&mut self, kind: ValueKind, type_id: Option<TypeId>) -> ValueId {
        let id = ValueId(self.values.len() as u32);
        self.values.push(kind);
        self.types.push(type_id);
        id
    }

    /// Record the source type of a value (its NIR `ExprNode` type before
    /// promotion). Idempotent; a later call overwrites.
    #[inline]
    pub fn set_type(&mut self, id: ValueId, type_id: TypeId) {
        assert!(
            type_id == TypeTable::UNIT || !matches!(self.values[id.0 as usize], ValueKind::Unit),
            "a unit value is never retyped, here as {type_id:?}"
        );
        self.types[id.0 as usize] = Some(type_id);
    }

    /// The recorded source type of `id`, if any.
    #[inline]
    pub fn type_of(&self, id: ValueId) -> Option<TypeId> {
        self.types[id.0 as usize]
    }

    /// Every source type recorded for a promoted operand. Used by DCE to keep a
    /// type reachable when its only use is a promoted constant (which lives here,
    /// not in an `ExprNode`).
    pub fn recorded_types(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.types.iter().filter_map(|t| *t)
    }

    /// Allocate a fresh, un-interned value carrying its use-site type. Unlike
    /// [`ValuePool::intern`] this never shares — a same-valued constant of a
    /// different type gets a distinct `ValueId`. Used by operand promotion,
    /// which runs last (values feed only extraction, never CSE) and must keep a
    /// constant's width: `ValueKind` is type-erased, so `7: i32` and `7: i64`
    /// would otherwise hash-cons to one id with one recorded type.
    pub fn alloc_unshared(&mut self, kind: ValueKind, type_id: TypeId) -> ValueId {
        self.alloc(kind, Some(type_id))
    }

    /// What the operand constant `v` is, whatever id [`Self::alloc_unshared`]
    /// gave it, or `None` for any other value.
    pub fn constant_identity(&self, v: ValueId) -> Option<ConstIdentity> {
        let literal = match *self.kind(v) {
            ValueKind::Int(n, _) => OperandLiteral::Int(n),
            ValueKind::Float(bits, _) => OperandLiteral::Float(bits),
            ValueKind::Bool(b) => OperandLiteral::Bool(b),
            ValueKind::Char(c) => OperandLiteral::Char(c),
            ValueKind::Null => OperandLiteral::Null,
            ValueKind::Unit => OperandLiteral::Unit,
            ValueKind::UnitCase {
                variant_type,
                case_index,
            } => OperandLiteral::UnitCase(variant_type, case_index),
            ValueKind::Const(..)
            | ValueKind::Opaque(_)
            | ValueKind::Binary { .. }
            | ValueKind::Unary { .. }
            | ValueKind::Cast { .. }
            | ValueKind::Select { .. }
            | ValueKind::LoopPhi { .. }
            | ValueKind::FieldAccess { .. } => return None,
        };
        Some(ConstIdentity(literal, self.type_of(v)))
    }

    /// Whether `a` and `b` are one value: one id, or two operand constants of
    /// one [`ConstIdentity`].
    pub fn same(&self, a: ValueId, b: ValueId) -> bool {
        a == b
            || self
                .constant_identity(a)
                .is_some_and(|c| Some(c) == self.constant_identity(b))
    }

    /// Name an evaluated constant, whatever its shape — the single place that
    /// chooses between an unboxed scalar kind and a boxed [`ValueKind::Const`],
    /// so `Int(7)` and `Const(Int 7)` never become two ids for one value.
    pub fn constant(&mut self, value: &Value, ty: TypeId) -> ValueId {
        self.intern(constant_kind(value, ty))
    }

    /// Allocate a fresh `Opaque` value. Each call returns a `ValueId`
    /// distinct from every prior call to `fresh_opaque` on this pool.
    pub fn fresh_opaque(&mut self) -> ValueId {
        self.mint_opaque(None)
    }

    /// Allocate a fresh `Opaque` reading local `idx`.
    pub fn fresh_opaque_local(&mut self, idx: u32) -> ValueId {
        self.mint_opaque(Some(idx))
    }

    fn mint_opaque(&mut self, local: Option<u32>) -> ValueId {
        let opaque = OpaqueId(u32::try_from(self.opaque_locals.len()).expect("opaques fit u32"));
        self.opaque_locals.push(local);
        self.alloc(ValueKind::Opaque(opaque), None)
    }

    /// The local an `Opaque` reads, if it reads one.
    #[inline]
    pub fn opaque_local(&self, opaque: OpaqueId) -> Option<u32> {
        self.opaque_locals[opaque.0 as usize]
    }

    /// The local an `Opaque` in a promoted operand reads, as every one does.
    pub fn promoted_opaque_local(&self, opaque: OpaqueId) -> u32 {
        self.opaque_local(opaque)
            .expect("a promoted Opaque must read a local")
    }

    /// A stable `Opaque(Local idx)`, the same value on every call. It is
    /// version-free, so the caller owes a single-version proof
    /// ([`crate::nir_engine::Engine::local_has_one_version`]); without one, two
    /// reads that denote different values share an id.
    ///
    /// A cached value answers only for the type it was minted at: `sroa_param`
    /// retypes the slot it scalarizes, and the extractor re-emits a read from
    /// the type stamped here.
    pub fn canonical_local(&mut self, idx: u32, ty: TypeId) -> ValueId {
        if let Some(&v) = self.canonical_locals.get(&idx)
            && self.type_of(v) == Some(ty)
        {
            return v;
        }
        let v = self.fresh_opaque_local(idx);
        self.set_type(v, ty);
        self.canonical_locals.insert(idx, v);
        v
    }

    /// Whether the value tree at `v` reads any local (an `Opaque(Local)` leaf).
    /// One that names none is context-free — it denotes the same thing at every
    /// program point.
    ///
    /// Answers without materialising the leaf set: the engine asks this of
    /// every operand it writes, and nearly all of them are constant leaves,
    /// where the question is one `match` and no allocation.
    pub fn names_a_local(&self, v: ValueId) -> bool {
        if self.child_count(v) == 0 {
            return self.is_local_opaque(v);
        }
        self.walk_opaque_locals(v, &mut IndexSet::default(), |_, _| ControlFlow::Break(()))
            .is_some()
    }

    /// Whether `v` is itself an `Opaque` reading a local.
    fn is_local_opaque(&self, v: ValueId) -> bool {
        matches!(self.kind(v), ValueKind::Opaque(oid) if self.opaque_local(*oid).is_some())
    }

    /// Collect into `out` every local index named by an `Opaque(Local)`
    /// reachable from value `v` — the locals a promoted value reads when
    /// extracted (a leaf `Opaque(Local)` is `local.get idx`). Recurses the pure
    /// value tree; a `FieldAccess` reads its receiver's locals.
    pub fn collect_opaque_locals(&self, v: ValueId, out: &mut IndexSet<u32>) {
        self.collect_opaque_locals_seen(v, &mut IndexSet::default(), out);
    }

    /// How many pure-value children `v` has — zero for a leaf. Lets a walk
    /// answer a leaf without allocating a worklist.
    fn child_count(&self, v: ValueId) -> usize {
        match self.kind(v) {
            ValueKind::Binary { .. } | ValueKind::LoopPhi { .. } => 2,
            ValueKind::Unary { .. } | ValueKind::Cast { .. } | ValueKind::FieldAccess { .. } => 1,
            ValueKind::Select { .. } => 3,
            ValueKind::Opaque(_)
            | ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Const(..) => 0,
        }
    }

    /// Walk the values reachable from `root`, invoking `f` at each `Opaque`
    /// leaf that reads a local, with that local. `Break` stops the walk and is
    /// its result.
    ///
    /// Worklist with a visited set, not recursion: an induction `LoopPhi` is
    /// self-referential (`body_iter` = `binary(phi, step)`), so a recursive walk
    /// would not terminate. The visited set bounds it at each canonical id.
    fn walk_opaque_locals<T>(
        &self,
        root: ValueId,
        seen: &mut IndexSet<ValueId>,
        mut f: impl FnMut(u32, ValueId) -> ControlFlow<T>,
    ) -> Option<T> {
        self.walk_values(root, seen, |v, kind| match kind {
            ValueKind::Opaque(oid) => {
                if let Some(idx) = self.opaque_local(*oid) {
                    f(idx, v)?;
                }
                ControlFlow::Continue(false)
            }
            _ => ControlFlow::Continue(true),
        })
    }

    /// Walk the values reachable from `root`, `visit` answering at each
    /// whether to go on into its children. `Break` stops the walk and is its
    /// result. A worklist with a visited set, as [`Self::walk_opaque_locals`] says.
    pub fn walk_values<T>(
        &self,
        root: ValueId,
        seen: &mut IndexSet<ValueId>,
        mut visit: impl FnMut(ValueId, &ValueKind) -> ControlFlow<T, bool>,
    ) -> Option<T> {
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            if !seen.insert(v) {
                continue;
            }
            match visit(v, self.kind(v)) {
                ControlFlow::Break(found) => return Some(found),
                ControlFlow::Continue(true) => self.push_value_children(v, &mut stack),
                ControlFlow::Continue(false) => {}
            }
        }
        None
    }

    /// Push the pure-value children of `v`, the edges [`Self::walk_opaque_locals`]
    /// follows. An `Opaque` is a leaf: it stands for what the graph cannot
    /// reconstruct.
    fn push_value_children(&self, v: ValueId, stack: &mut Vec<ValueId>) {
        match self.kind(v) {
            ValueKind::Binary { lhs, rhs, .. } => {
                stack.push(*lhs);
                stack.push(*rhs);
            }
            ValueKind::Unary { operand, .. } | ValueKind::Cast { operand, .. } => {
                stack.push(*operand);
            }
            ValueKind::Select { cond, then, else_ } => {
                stack.push(*cond);
                stack.push(*then);
                stack.push(*else_);
            }
            ValueKind::LoopPhi { entry, body_iter } => {
                stack.push(*entry);
                stack.push(*body_iter);
            }
            ValueKind::FieldAccess { receiver, .. } => stack.push(*receiver),
            ValueKind::Opaque(_)
            | ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Const(..) => {}
        }
    }

    /// Whether an `Opaque(Local idx)` is reachable from `v` — i.e. the promoted
    /// value reads local `idx` when extracted. The early-exit form of
    /// [`ValuePool::collect_opaque_locals`], for the "does this mention the
    /// local?" guards that decide whether a rewrite may move or drop code.
    pub fn value_reads_local(&self, v: ValueId, idx: u32) -> bool {
        if self.child_count(v) == 0 {
            return matches!(self.kind(v), ValueKind::Opaque(oid)
                if self.opaque_local(*oid) == Some(idx));
        }
        self.walk_opaque_locals(v, &mut IndexSet::default(), |local, _| {
            if local == idx {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
    }

    /// [`ValuePool::collect_opaque_locals`] carrying its visited set across
    /// calls. A census over many operands shares one `seen`, so a value the
    /// graph hash-conses into several operands is walked once: skipping it the
    /// second time loses nothing, since its locals are already in `out`.
    pub fn collect_opaque_locals_seen(
        &self,
        v: ValueId,
        seen: &mut IndexSet<ValueId>,
        out: &mut IndexSet<u32>,
    ) {
        self.for_each_opaque_local(v, seen, |idx, _| {
            out.insert(idx);
        });
    }

    /// Every `Opaque(Local)` leaf under `v`, with the leaf's own id — the one
    /// [`Self::type_of`] answers for.
    pub fn for_each_opaque_local(
        &self,
        v: ValueId,
        seen: &mut IndexSet<ValueId>,
        mut f: impl FnMut(u32, ValueId),
    ) {
        self.walk_opaque_locals::<()>(v, seen, |idx, id| {
            f(idx, id);
            ControlFlow::Continue(())
        });
    }

    /// Each `Opaque` leaf of a named local whose type is not yet that local's
    /// new one, with the new type.
    pub fn local_retypes(&self, types: &[(u32, TypeId)]) -> Vec<(ValueId, TypeId)> {
        (0..self.values.len())
            .filter_map(|i| {
                let ValueKind::Opaque(oid) = self.values[i] else {
                    return None;
                };
                let idx = self.opaque_local(oid)?;
                let &(_, ty) = types.iter().find(|(local, _)| *local == idx)?;
                let id = ValueId(i as u32);
                (self.type_of(id) != Some(ty)).then_some((id, ty))
            })
            .collect()
    }

    /// Remap every `Opaque`'s local through `remap` (old → new), which a pass
    /// renumbering a body's locals must call so a promoted `Opaque` still names
    /// the right slot. A `None` entry marks a dropped local, whose entry is
    /// cleared rather than remapped: a promoted operand still holding it then
    /// fails the NIR audit and extraction, instead of silently reading the
    /// wrong slot.
    pub fn remap_opaque_locals(&mut self, remap: &[Option<u32>]) {
        self.canonical_locals = self
            .canonical_locals
            .iter()
            .filter_map(|(&idx, &v)| remap[idx as usize].map(|new| (new, v)))
            .collect();
        for local in &mut self.opaque_locals {
            *local = local.and_then(|idx| remap[idx as usize]);
        }
    }

    /// Whether `id`'s value can be re-emitted purely from the graph and
    /// position-independent leaves: literal constants and local-reading
    /// opaques, composed by `Binary` / `Unary` / `Select`. A `Local` opaque is
    /// sound only when the local holds **one value**, so the caller rejects every
    /// index in `multi_version_locals` (`Engine::local_has_one_version`).
    pub fn value_fully_reemittable_locally(
        &mut self,
        id: ValueId,
        multi_version_locals: &IndexSet<u32>,
    ) -> bool {
        match self.kind(id).clone() {
            ValueKind::Int(_, _)
            | ValueKind::Float(_, _)
            | ValueKind::Bool(_)
            | ValueKind::Char(_) => true,
            ValueKind::Opaque(op) => self
                .opaque_local(op)
                .is_some_and(|idx| !multi_version_locals.contains(&idx)),
            // Arithmetic is width-uniform: a `Binary`/`Unary` and its operands
            // share the result type, so types stamp consistently from the
            // frozen node. `Cast` is excluded — its operand carries the *source*
            // type, unrecoverable from the type-erased value tree.
            ValueKind::Binary { lhs, rhs, .. } => {
                self.value_fully_reemittable_locally(lhs, multi_version_locals)
                    && self.value_fully_reemittable_locally(rhs, multi_version_locals)
            }
            ValueKind::Unary { operand, .. } => {
                self.value_fully_reemittable_locally(operand, multi_version_locals)
            }
            // A `Select` extracts as a value-producing `if` over its pure arms;
            // re-emittable when the condition and both arms are. The
            // duplication guard keeps a multi-use `Select` from recomputing the
            // `if` at each use.
            ValueKind::Select { cond, then, else_ } => {
                self.value_fully_reemittable_locally(cond, multi_version_locals)
                    && self.value_fully_reemittable_locally(then, multi_version_locals)
                    && self.value_fully_reemittable_locally(else_, multi_version_locals)
            }
            // `FieldAccess` is **never** inline-reemittable: re-emitting a load at
            // an arbitrary use is unsound once a pass moves the operand, and a value
            // *containing* a `FieldAccess` (e.g. `Binary(FieldAccess, x)`) must not
            // be inline-promoted either (that would re-emit the load inline). A
            // standalone `FieldAccess` promotes only via the source-point
            // materialiser, which checks the receiver's reemittability itself.
            _ => false,
        }
    }

    /// Whether re-emitting `v` would **duplicate a non-trivial computation**: a
    /// `Binary` / `Unary` sub-value reachable more than once. The extractor
    /// re-emits a value at each use, so freezing such a value recomputes it at
    /// every occurrence — worse than the `local.set` / `local.get` (and
    /// `local.tee`) the skeleton already shares. The freeze skips these (a
    /// conservative stand-in for the WEP's share-vs-duplicate cost model). Leaf
    /// duplication — `Opaque` (a `local.get`) or a constant — is cheap and
    /// allowed.
    pub fn extraction_duplicates_work(&mut self, v: ValueId) -> bool {
        let mut seen: IndexSet<ValueId> = IndexSet::default();
        self.dup_work_walk(v, &mut seen)
    }

    fn dup_work_walk(&mut self, v: ValueId, seen: &mut IndexSet<ValueId>) -> bool {
        match self.kind(v).clone() {
            ValueKind::Binary { lhs, rhs, .. } => {
                if !seen.insert(v) {
                    return true;
                }
                self.dup_work_walk(lhs, seen) || self.dup_work_walk(rhs, seen)
            }
            ValueKind::Unary { operand, .. } => {
                if !seen.insert(v) {
                    return true;
                }
                self.dup_work_walk(operand, seen)
            }
            ValueKind::Select { cond, then, else_ } => {
                if !seen.insert(v) {
                    return true;
                }
                self.dup_work_walk(cond, seen)
                    || self.dup_work_walk(then, seen)
                    || self.dup_work_walk(else_, seen)
            }
            _ => false,
        }
    }

    /// Read the kind of an allocated `ValueId`. Panics if `id` is out of
    /// range (i.e., came from a different pool).
    #[inline]
    pub fn kind(&self, id: ValueId) -> &ValueKind {
        &self.values[id.0 as usize]
    }

    /// Whether running the value tree at `v` can trap. A promoted value is pure
    /// but not necessarily total: `let _ = 1 / 0` freezes a trapping division
    /// into one. Recursive because a value tree has no skeleton nodes for a
    /// walker to descend through.
    pub fn may_trap(&self, v: ValueId) -> bool {
        match self.kind(v) {
            ValueKind::Binary { op, lhs, rhs, .. } => {
                op.may_trap() || self.may_trap(*lhs) || self.may_trap(*rhs)
            }
            ValueKind::Unary { op, operand, .. } => op.may_trap() || self.may_trap(*operand),
            ValueKind::Cast { operand, .. } => self.may_trap(*operand),
            ValueKind::Select { cond, then, else_ } => {
                self.may_trap(*cond) || self.may_trap(*then) || self.may_trap(*else_)
            }
            ValueKind::FieldAccess { .. } | ValueKind::LoopPhi { .. } => true,
            ValueKind::Int(..)
            | ValueKind::Float(..)
            | ValueKind::Bool(_)
            | ValueKind::Char(_)
            | ValueKind::Null
            | ValueKind::Unit
            | ValueKind::UnitCase { .. }
            | ValueKind::Const(..)
            | ValueKind::Opaque(_) => false,
        }
    }

    /// Intern an integer constant `value` of type `type_id`. The type is part
    /// of the hash-cons key (see [`ValueKind::Int`]), so two same-valued ints of
    /// different width are distinct values.
    #[inline]
    pub fn int_typed(&mut self, value: u64, type_id: TypeId) -> ValueId {
        self.intern(ValueKind::Int(value, type_id))
    }

    /// Build a Float value from a raw `f64` bit pattern of type `type_id`. Use
    /// this when the caller already has bit-pattern semantics in hand (e.g.
    /// carrying a NaN payload through a rewrite). For an `f64` value, prefer
    /// [`ValuePool::float`].
    #[inline]
    pub fn float_bits(&mut self, bits: u64, type_id: TypeId) -> ValueId {
        self.intern(ValueKind::Float(bits, type_id))
    }

    /// Build a Float value from an `f64` of type `type_id`. The pool keys on the
    /// bit pattern (and type), so `+0.0` and `-0.0` are distinct values, as are
    /// distinct NaN payloads, and `0.0: f32` differs from `0.0: f64`.
    #[inline]
    pub fn float(&mut self, value: f64, type_id: TypeId) -> ValueId {
        self.float_bits(value.to_bits(), type_id)
    }

    #[inline]
    pub fn bool(&mut self, value: bool) -> ValueId {
        self.intern(ValueKind::Bool(value))
    }

    #[inline]
    pub fn char(&mut self, value: char) -> ValueId {
        self.intern(ValueKind::Char(value))
    }

    #[inline]
    pub fn null(&mut self) -> ValueId {
        self.intern(ValueKind::Null)
    }

    #[inline]
    pub fn unit(&mut self) -> ValueId {
        self.intern(ValueKind::Unit)
    }

    #[inline]
    pub fn binary(&mut self, op: NirBinaryOp, lhs: ValueId, rhs: ValueId, ty: TypeId) -> ValueId {
        self.intern(ValueKind::Binary { op, lhs, rhs, ty })
    }

    #[inline]
    pub fn unary(&mut self, op: NirUnaryOp, operand: ValueId, ty: TypeId) -> ValueId {
        self.intern(ValueKind::Unary { op, operand, ty })
    }

    #[inline]
    pub fn cast(&mut self, operand: ValueId, target: TypeId) -> ValueId {
        self.intern(ValueKind::Cast { operand, target })
    }

    /// [`ValuePool::binary`], collapsed to a literal when both operands are
    /// already constants. Interning is where every producer meets, so folding
    /// here is what holds the invariant that no node in the pool is a foldable
    /// operation — a nested constant depends on it, an outer operand being the
    /// inner node. Folding needs operand widths, so a `TypeTable` is required.
    pub fn binary_folded(
        &mut self,
        op: NirBinaryOp,
        lhs: ValueId,
        rhs: ValueId,
        ty: TypeId,
        type_table: &TypeTable,
    ) -> ValueId {
        // `false || x` and `true && x` are `x`, either way round: the constant
        // side decides nothing and the other side is kept, so no evaluation is
        // dropped. `ValuePool::select` carries the same identity for the form a
        // short-circuit takes there; without it here, a promoted `false || x`
        // is a node no skeleton rule can reach and no folding removes.
        if matches!(op, NirBinaryOp::Or | NirBinaryOp::And) {
            let neutral = op == NirBinaryOp::And;
            if self.kind(lhs).as_bool() == Some(neutral) {
                return rhs;
            }
            if self.kind(rhs).as_bool() == Some(neutral) {
                return lhs;
            }
        }
        // The same argument for the integer identities, which `StrSlice::slice`
        // plants as `self.start + x` wherever a view spans a whole string. The
        // kept operand is the one whose type the operator returns, so a pool
        // entry that recorded no type still folds.
        if self
            .kind(rhs)
            .as_int()
            .is_some_and(|(n, _)| neutral_int(op, n, Side::Right))
        {
            return lhs;
        }
        if self
            .kind(lhs)
            .as_int()
            .is_some_and(|(n, _)| neutral_int(op, n, Side::Left))
        {
            return rhs;
        }
        let folded = pass_dump::decides("nir/value_pool/fold_const")
            .then(|| {
                let l = self.const_of(lhs, type_table)?;
                let r = self.const_of(rhs, type_table)?;
                eval_binary(l, op, r)
            })
            .flatten();
        match folded {
            Some(v) => self.intern_const(v, ty),
            None => self.binary(op, lhs, rhs, ty),
        }
    }

    /// [`ValuePool::unary`] with the same constant collapse as
    /// [`ValuePool::binary_folded`].
    pub fn unary_folded(
        &mut self,
        op: NirUnaryOp,
        operand: ValueId,
        ty: TypeId,
        type_table: &TypeTable,
    ) -> ValueId {
        let folded = self
            .const_of(operand, type_table)
            .and_then(|v| eval_unary(op, v));
        match folded {
            Some(v) => self.intern_const(v, ty),
            None => self.unary(op, operand, ty),
        }
    }

    /// [`ValuePool::cast`] with the same constant collapse as
    /// [`ValuePool::binary_folded`].
    pub fn cast_folded(
        &mut self,
        operand: ValueId,
        target: TypeId,
        type_table: &TypeTable,
    ) -> ValueId {
        let folded = self
            .const_of(operand, type_table)
            .and_then(|v| eval_cast(v, prim_of(target, type_table)?));
        match folded {
            Some(v) => self.intern_const(v, target),
            None => self.cast(operand, target),
        }
    }

    /// The constant a value denotes, reading its width from its own recorded
    /// type. `None` for a non-literal kind or an untyped / non-primitive value.
    pub fn const_of(&self, id: ValueId, type_table: &TypeTable) -> Option<Value> {
        let ty = self.type_of(id)?;
        value_kind_to_const(self.kind(id), prim_of(ty, type_table))
    }

    /// Intern a folded constant under `ty`. An alias for [`Self::constant`],
    /// kept for the arithmetic-folding call sites that read better naming the
    /// interning.
    pub fn intern_const(&mut self, value: Value, ty: TypeId) -> ValueId {
        self.constant(&value, ty)
    }

    pub fn select(&mut self, cond: ValueId, then: ValueId, else_: ValueId) -> ValueId {
        let (t, e, c) = (then, else_, cond);
        // A constant condition selects one arm: `Select(true, a, _) → a`,
        // `Select(false, _, b) → b`. Recovers `false || x` / `true && x` → `x`,
        // which lower to a const-condition merge under operand promotion.
        match self.kind(c) {
            ValueKind::Bool(true) => return t,
            ValueKind::Bool(false) => return e,
            _ => {}
        }
        // `Select(c, X, X) → X`: a pure-value merge whose arms are equal is that
        // value, regardless of the (side-effect-free) condition.
        if t == e {
            return t;
        }
        // `Select(c, true, false) → c`: boolean identity (`c` is already a bool
        // value). Recovers `x || false` / `x && true` → `x`, which lower to this
        // merge under operand promotion.
        if matches!(self.kind(t), ValueKind::Bool(true))
            && matches!(self.kind(e), ValueKind::Bool(false))
        {
            return cond;
        }
        self.intern(ValueKind::Select { cond, then, else_ })
    }

    #[inline]
    pub fn loop_phi(&mut self, entry: ValueId, body_iter: ValueId) -> ValueId {
        self.intern(ValueKind::LoopPhi { entry, body_iter })
    }

    /// Allocate a `LoopPhi` placeholder whose `body_iter` is initially `entry`,
    /// to be patched once the loop body's exit value is known
    /// ([`ValuePool::set_loop_phi_body_iter`]). Un-interned: an induction phi's
    /// final `body_iter` references the phi itself, so it must not hash-cons with
    /// another loop's phi by structure, and its kind is mutated after the body
    /// walk — both incompatible with the interned table.
    pub fn alloc_loop_phi(&mut self, entry: ValueId, type_id: TypeId) -> ValueId {
        self.alloc_unshared(
            ValueKind::LoopPhi {
                entry,
                body_iter: entry,
            },
            type_id,
        )
    }

    /// Patch the `body_iter` of a phi made by [`ValuePool::alloc_loop_phi`] to the
    /// loop body's exit value (which may reference `phi` itself — a sound
    /// self-reference, traversals are visited-set/stop-at-phi guarded).
    pub fn set_loop_phi_body_iter(&mut self, phi: ValueId, body_iter: ValueId) {
        let entry = match self.values[phi.0 as usize] {
            ValueKind::LoopPhi { entry, .. } => entry,
            ref k => panic!("set_loop_phi_body_iter on non-phi {k:?}"),
        };
        self.values[phi.0 as usize] = ValueKind::LoopPhi { entry, body_iter };
    }

    /// The highest [`HeapVersion`] any interned `FieldAccess` carries. A caller
    /// minting field values from a **different** version numbering — a scratch
    /// re-walk's fresh heap — starts above this, so no triple it mints can
    /// collide with one already in the pool and silently merge two loads that
    /// see different heaps.
    pub fn max_heap_version(&self) -> HeapVersion {
        self.values
            .iter()
            .filter_map(|k| match k {
                ValueKind::FieldAccess { heap_ver, .. } => Some(*heap_ver),
                _ => None,
            })
            .max()
            .unwrap_or(HeapVersion::INITIAL)
    }

    #[inline]
    pub fn field_access(
        &mut self,
        receiver: ValueId,
        field_index: u32,
        heap_ver: HeapVersion,
    ) -> ValueId {
        self.intern(ValueKind::FieldAccess {
            receiver,
            field_index,
            heap_ver,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nir::{NirBinaryOp, NirUnaryOp};
    use crate::tir::TypeId;
    use crate::type_table::TypeTable;

    // ---- Hash-cons dedup ----

    #[test]
    fn fresh_pool_is_empty() {
        let pool = ValuePool::new();
        assert_eq!(pool.len(), 0);
        assert!(pool.is_empty());
    }

    /// DAE renumbers the locals it keeps and drops the rest. An opaque reading a
    /// dropped local belongs to a value no reachable operand carries — the pool
    /// is append-only — so its entry is cleared, not remapped onto a live slot.
    #[test]
    fn remap_opaque_locals_clears_an_opaque_reading_a_dropped_local() {
        let mut pool = ValuePool::new();
        let kept = pool.canonical_local(1, TypeTable::I32);
        let dropped = pool.canonical_local(2, TypeTable::I32);
        let opaque_of = |pool: &ValuePool, v| match pool.kind(v) {
            ValueKind::Opaque(oid) => *oid,
            other => panic!("canonical_local is an Opaque, got {other:?}"),
        };
        let (kept_oid, dropped_oid) = (opaque_of(&pool, kept), opaque_of(&pool, dropped));

        pool.remap_opaque_locals(&[None, Some(0), None]);

        assert_eq!(pool.opaque_local(kept_oid), Some(0));
        assert_eq!(pool.opaque_local(dropped_oid), None);
    }

    #[test]
    fn intern_same_int_twice_returns_same_id() {
        let mut pool = ValuePool::new();
        let a = pool.int_typed(42, TypeTable::I32);
        let b = pool.int_typed(42, TypeTable::I32);
        assert_eq!(a, b);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn intern_different_ints_returns_different_ids() {
        let mut pool = ValuePool::new();
        let a = pool.int_typed(1, TypeTable::I32);
        let b = pool.int_typed(2, TypeTable::I32);
        assert_ne!(a, b);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn same_int_different_width_are_distinct_values() {
        // The width is part of the hash-cons key, so `7: i32` and `7: i64` are
        // distinct values that each carry their own recorded type — the
        // precondition for promoting integer values into operand slots before
        // WIR build (extraction reads the width from `type_of`).
        let mut pool = ValuePool::new();
        let a = pool.int_typed(7, TypeTable::I32);
        let b = pool.int_typed(7, TypeTable::I64);
        assert_ne!(a, b);
        assert_eq!(pool.type_of(a), Some(TypeTable::I32));
        assert_eq!(pool.type_of(b), Some(TypeTable::I64));
        // A repeat of the same (value, type) still dedups.
        let a2 = pool.int_typed(7, TypeTable::I32);
        assert_eq!(a, a2);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn different_kinds_with_same_payload_are_distinct() {
        let mut pool = ValuePool::new();
        let i0 = pool.int_typed(0, TypeTable::I32);
        let b_false = pool.bool(false);
        // Same numeric "0" but different ValueKind variants — distinct ids.
        assert_ne!(i0, b_false);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn bool_true_and_false_are_distinct() {
        let mut pool = ValuePool::new();
        let t = pool.bool(true);
        let f = pool.bool(false);
        assert_ne!(t, f);
    }

    #[test]
    fn null_and_unit_are_distinct_and_each_dedup() {
        let mut pool = ValuePool::new();
        let n1 = pool.null();
        let n2 = pool.null();
        let u1 = pool.unit();
        let u2 = pool.unit();
        assert_eq!(n1, n2);
        assert_eq!(u1, u2);
        assert_ne!(n1, u1);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn kind_lookup_round_trips() {
        let mut pool = ValuePool::new();
        let id = pool.int_typed(7, TypeTable::I32);
        assert_eq!(pool.kind(id), &ValueKind::Int(7, TypeTable::I32));
    }

    // ---- Float bit-pattern semantics ----

    #[test]
    fn float_pos_zero_and_neg_zero_are_distinct() {
        let mut pool = ValuePool::new();
        let pz = pool.float(0.0, TypeTable::F64);
        let nz = pool.float(-0.0, TypeTable::F64);
        assert_ne!(pz, nz);
    }

    #[test]
    fn float_same_bit_pattern_dedupes() {
        let mut pool = ValuePool::new();
        let a = pool.float_bits(0x7ff8_0000_0000_0001, TypeTable::F64); // a NaN
        let b = pool.float_bits(0x7ff8_0000_0000_0001, TypeTable::F64);
        assert_eq!(a, b);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn float_distinct_nan_payloads_are_distinct_values() {
        let mut pool = ValuePool::new();
        let a = pool.float_bits(0x7ff8_0000_0000_0001, TypeTable::F64);
        let b = pool.float_bits(0x7ff8_0000_0000_0002, TypeTable::F64);
        assert_ne!(a, b);
    }

    // ---- Opaque ----

    #[test]
    fn opaque_is_always_fresh() {
        let mut pool = ValuePool::new();
        let a = pool.fresh_opaque();
        let b = pool.fresh_opaque();
        let c = pool.fresh_opaque();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_ne!(a, c);
        assert_eq!(pool.len(), 3);
    }

    #[test]
    fn opaque_kinds_carry_increasing_ids() {
        let mut pool = ValuePool::new();
        let a = pool.fresh_opaque();
        let b = pool.fresh_opaque();
        match (pool.kind(a), pool.kind(b)) {
            (ValueKind::Opaque(ia), ValueKind::Opaque(ib)) => {
                assert_eq!(ib.index(), ia.index() + 1);
            }
            other => panic!("unexpected kinds: {other:?}"),
        }
    }

    // ---- Pure arithmetic ----

    #[test]
    fn same_binary_with_same_operands_dedupes() {
        let mut pool = ValuePool::new();
        let l = pool.int_typed(1, TypeTable::I32);
        let r = pool.int_typed(2, TypeTable::I32);
        let a = pool.binary(NirBinaryOp::Add, l, r, TypeTable::I32);
        let b = pool.binary(NirBinaryOp::Add, l, r, TypeTable::I32);
        assert_eq!(a, b);
    }

    #[test]
    fn binary_operand_order_matters() {
        let mut pool = ValuePool::new();
        let l = pool.int_typed(1, TypeTable::I32);
        let r = pool.int_typed(2, TypeTable::I32);
        let lr = pool.binary(NirBinaryOp::Sub, l, r, TypeTable::I32);
        let rl = pool.binary(NirBinaryOp::Sub, r, l, TypeTable::I32);
        assert_ne!(lr, rl); // Sub is non-commutative; hash-cons just checks structure.
    }

    #[test]
    fn binary_different_op_distinguishes() {
        let mut pool = ValuePool::new();
        let l = pool.int_typed(1, TypeTable::I32);
        let r = pool.int_typed(2, TypeTable::I32);
        let add = pool.binary(NirBinaryOp::Add, l, r, TypeTable::I32);
        let mul = pool.binary(NirBinaryOp::Mul, l, r, TypeTable::I32);
        assert_ne!(add, mul);
    }

    #[test]
    fn unary_dedupes() {
        let mut pool = ValuePool::new();
        let inner = pool.int_typed(5, TypeTable::I32);
        let a = pool.unary(NirUnaryOp::Neg, inner, TypeTable::I32);
        let b = pool.unary(NirUnaryOp::Neg, inner, TypeTable::I32);
        assert_eq!(a, b);
    }

    #[test]
    fn unary_different_op_distinguishes() {
        let mut pool = ValuePool::new();
        let inner = pool.int_typed(5, TypeTable::I32);
        let neg = pool.unary(NirUnaryOp::Neg, inner, TypeTable::I32);
        let not = pool.unary(NirUnaryOp::Not, inner, TypeTable::I32);
        assert_ne!(neg, not);
    }

    #[test]
    fn cast_dedupes_per_target_type() {
        let mut pool = ValuePool::new();
        let inner = pool.int_typed(5, TypeTable::I32);
        let t1 = TypeId(1);
        let t2 = TypeId(2);
        let a = pool.cast(inner, t1);
        let b = pool.cast(inner, t1);
        let c = pool.cast(inner, t2);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    // ---- Structural merge ----

    #[test]
    fn select_dedupes_structurally() {
        let mut pool = ValuePool::new();
        let cond = pool.bool(true);
        let t = pool.int_typed(1, TypeTable::I32);
        let e = pool.int_typed(2, TypeTable::I32);
        let s1 = pool.select(cond, t, e);
        let s2 = pool.select(cond, t, e);
        assert_eq!(s1, s2);
    }

    #[test]
    fn select_distinguishes_arm_swap() {
        let mut pool = ValuePool::new();
        let cond = pool.bool(true);
        let t = pool.int_typed(1, TypeTable::I32);
        let e = pool.int_typed(2, TypeTable::I32);
        let normal = pool.select(cond, t, e);
        let swapped = pool.select(cond, e, t);
        assert_ne!(normal, swapped);
    }

    #[test]
    fn loop_phi_dedupes_structurally() {
        let mut pool = ValuePool::new();
        let entry = pool.int_typed(0, TypeTable::I32);
        let next = pool.fresh_opaque();
        let a = pool.loop_phi(entry, next);
        let b = pool.loop_phi(entry, next);
        assert_eq!(a, b);
    }

    // ---- Heap-bearing reads ----

    #[test]
    fn field_access_distinguishes_by_heap_version() {
        let mut pool = ValuePool::new();
        let recv = pool.fresh_opaque();
        let v0 = HeapVersion::INITIAL;
        let v1 = v0.bump();
        let read0 = pool.field_access(recv, 0, v0);
        let read1 = pool.field_access(recv, 0, v1);
        assert_ne!(read0, read1);
    }

    #[test]
    fn field_access_dedupes_at_same_heap_version() {
        let mut pool = ValuePool::new();
        let recv = pool.fresh_opaque();
        let v = HeapVersion::INITIAL;
        let a = pool.field_access(recv, 0, v);
        let b = pool.field_access(recv, 0, v);
        assert_eq!(a, b);
    }

    #[test]
    fn field_access_distinguishes_by_receiver() {
        let mut pool = ValuePool::new();
        let r1 = pool.fresh_opaque();
        let r2 = pool.fresh_opaque();
        let v = HeapVersion::INITIAL;
        let read1 = pool.field_access(r1, 0, v);
        let read2 = pool.field_access(r2, 0, v);
        assert_ne!(read1, read2);
    }

    #[test]
    fn field_access_distinguishes_by_field_index() {
        let mut pool = ValuePool::new();
        let recv = pool.fresh_opaque();
        let v = HeapVersion::INITIAL;
        let read0 = pool.field_access(recv, 0, v);
        let read1 = pool.field_access(recv, 1, v);
        assert_ne!(read0, read1);
    }

    // ---- HeapVersion ----

    #[test]
    fn heap_version_bump_advances_monotonically() {
        let v0 = HeapVersion::INITIAL;
        let v1 = v0.bump();
        let v2 = v1.bump();
        assert_ne!(v0, v1);
        assert_ne!(v1, v2);
        assert!(v0.index() < v1.index());
        assert!(v1.index() < v2.index());
    }

    // ---- Nested / mixed-kind sanity ----

    #[test]
    fn nested_arithmetic_dedupes() {
        let mut pool = ValuePool::new();
        let a = pool.int_typed(1, TypeTable::I32);
        let b = pool.int_typed(2, TypeTable::I32);
        let c = pool.int_typed(3, TypeTable::I32);
        // (a + b) * c, twice.
        let lhs1 = pool.binary(NirBinaryOp::Add, a, b, TypeTable::I32);
        let outer1 = pool.binary(NirBinaryOp::Mul, lhs1, c, TypeTable::I32);
        let lhs2 = pool.binary(NirBinaryOp::Add, a, b, TypeTable::I32);
        let outer2 = pool.binary(NirBinaryOp::Mul, lhs2, c, TypeTable::I32);
        assert_eq!(lhs1, lhs2);
        assert_eq!(outer1, outer2);
    }

    #[test]
    fn full_pipeline_keeps_pool_compact() {
        let mut pool = ValuePool::new();
        let _p = pool.fresh_opaque(); // a parameter
        let _z = pool.int_typed(0, TypeTable::I32);
        let _o = pool.int_typed(1, TypeTable::I32);
        let _t = pool.int_typed(2, TypeTable::I32);
        // Re-intern everything.
        let p2 = pool.fresh_opaque();
        let z2 = pool.int_typed(0, TypeTable::I32);
        let o2 = pool.int_typed(1, TypeTable::I32);
        let t2 = pool.int_typed(2, TypeTable::I32);
        // `fresh_opaque` always allocates; the literals dedupe.
        assert_ne!(_p, p2);
        assert_eq!(_z, z2);
        assert_eq!(_o, o2);
        assert_eq!(_t, t2);
        // 4 originals + 1 new opaque = 5 entries.
        assert_eq!(pool.len(), 5);
    }
}
