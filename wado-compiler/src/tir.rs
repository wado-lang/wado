//! Typed Intermediate Representation — the post-type-resolution form used for
//! lowering, optimization, and codegen. Every type is a `TypeId`, every variable
//! reference a local index, every call a resolved target, and all syntactic
//! sugar is already desugared.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::builtin_facts::{BuiltinFacts, ParamShape, ReturnShape, SideEffect, Storage, TrapCheck};
use crate::call_args::CallArgs;
use crate::canonical::CmCallTarget;
use crate::compiler_item::CompilerItem;
use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{AstId, MAX_GENERIC_PARAMS, NamePolicy, RangeKind, RestClause, Visibility};
use crate::defs::{DefId, DefTable};
use crate::hashmap;
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{
    DeclaredHead, FunctionId, LocalMethodName, checked_name, indexed_local_name,
    unchecked_twin_name,
};
use crate::primitive::PrimitiveType;
use crate::symbol_notation::render;
use crate::token::{Quote, Span};
use crate::type_table::{AnonStructId, DeclaredBound, TypeTable};

/// `ReflectNewtype`'s only associated type (`type Base`): what the newtype
/// wraps. Sealed and compiler-defined, so its spelling is fixed rather than
/// registry-driven.
pub(crate) const REFLECT_NEWTYPE_BASE: &str = "Base";

/// A resolved effect reference — a bare string in the AST. `Concrete` is
/// identified by its declaration, so `with Stdout` imported from `wasi:cli` and
/// from `core:cli` compare equal; `Param` by its binder, so two declarations'
/// `E` are two parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EffectRef {
    /// The effect (or resource) a name resolved to.
    Concrete(DeclaredHead),
    /// A `with`-clause name written in `module_source` that reaches no effect,
    /// already reported: there is no declaration to identify it by.
    Undeclared {
        name: String,
        module_source: ModuleSource,
    },
    /// An effect parameter from a generic effect declaration (e.g., `E` in `<effect E>`)
    Param(EffectParam),
    /// A row the elaborator cannot know yet, which the effect check solves: a
    /// closure literal's, or an effect parameter one call instantiates. Minted
    /// by [`TypeTable::mint_effect_var`]; `name` is the id's spelling.
    Var { id: u32, name: String },
}

/// An effect parameter: the binder that declares it, and the name it is
/// written with, which says nothing of its identity.
#[derive(Debug, Clone)]
pub struct EffectParam {
    pub binder: AstId,
    pub name: String,
}

impl PartialEq for EffectParam {
    fn eq(&self, other: &Self) -> bool {
        self.binder == other.binder
    }
}

impl Eq for EffectParam {}

impl std::hash::Hash for EffectParam {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.binder.hash(state);
    }
}

/// An effect parameter or variable, as a substitution ([`EffectRows`]) keys
/// the row it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowVar {
    Param(AstId),
    Var(u32),
}

impl EffectRef {
    pub fn name(&self) -> &str {
        match self {
            EffectRef::Concrete(head) => head.name(),
            EffectRef::Param(param) => &param.name,
            EffectRef::Undeclared { name, .. } | EffectRef::Var { name, .. } => name,
        }
    }

    /// What a substitution keys this effect by, where it is a parameter or a
    /// variable.
    pub fn row_var(&self) -> Option<RowVar> {
        match self {
            EffectRef::Param(param) => Some(RowVar::Param(param.binder)),
            EffectRef::Var { id, .. } => Some(RowVar::Var(*id)),
            EffectRef::Concrete(_) | EffectRef::Undeclared { .. } => None,
        }
    }

    /// The module a concrete or undeclared effect is named in.
    pub fn module(&self) -> Option<&ModuleSource> {
        match self {
            EffectRef::Concrete(head) => Some(head.module()),
            EffectRef::Undeclared { module_source, .. } => Some(module_source),
            EffectRef::Param(_) | EffectRef::Var { .. } => None,
        }
    }

    /// The name a message prints: in `MODULE#SYMBOL` notation when `qualified`,
    /// for a concrete effect that another of its name would otherwise print as.
    pub fn display_name(&self, qualified: bool) -> String {
        match self.module() {
            Some(module) if qualified => render(&module.to_string(), self.name()),
            _ => self.name().to_string(),
        }
    }

    pub fn is_param(&self) -> bool {
        matches!(self, EffectRef::Param(_))
    }

    pub fn as_param(&self) -> Option<&EffectParam> {
        match self {
            EffectRef::Param(param) => Some(param),
            EffectRef::Concrete(_) | EffectRef::Undeclared { .. } | EffectRef::Var { .. } => None,
        }
    }

    /// Whether `declared` names this effect outright, so an actual row meeting
    /// it there adds nothing by it. A parameter met by its own binder is not
    /// named outright: it stands for itself there, as in a recursive call.
    pub fn named_outright_in(&self, declared: &[EffectRef]) -> bool {
        !self.is_param() && declared.contains(self)
    }

    pub fn as_var(&self) -> Option<RowVar> {
        match self {
            EffectRef::Var { id, .. } => Some(RowVar::Var(*id)),
            EffectRef::Concrete(_) | EffectRef::Undeclared { .. } | EffectRef::Param(_) => None,
        }
    }

    /// Whether this is a row still to be solved.
    pub fn is_var(&self) -> bool {
        matches!(self, EffectRef::Var { .. })
    }

    /// A `with`-clause name written in `module` that reaches no effect.
    pub fn unresolved(name: &str, module: &ModuleSource) -> Self {
        EffectRef::Undeclared {
            name: name.to_string(),
            module_source: module.clone(),
        }
    }
}

/// Put `row` in one order, each effect once: a row is a set, so two rows
/// holding the same effects name one function type.
pub fn canonicalize_row(row: &mut Vec<EffectRef>) {
    row.sort_by_cached_key(|effect| {
        let rank = match effect {
            EffectRef::Concrete(_) | EffectRef::Undeclared { .. } => 0,
            EffectRef::Param(_) => 1,
            EffectRef::Var { .. } => 2,
        };
        (
            rank,
            effect.name().to_string(),
            effect.module().map(ToString::to_string),
            effect.row_var(),
        )
    });
    row.dedup();
}

/// Whether `row` still stands for whatever meets it: it names an effect
/// parameter, or a variable the effect check solves.
pub fn is_open_row(row: &[EffectRef]) -> bool {
    row.iter().any(|e| e.is_param() || e.is_var())
}

/// Whether a function type's row fits where a function type's is expected, as a
/// subtype's: where one covering it is. A row an effect parameter or variable
/// leaves open is the effect check's to resolve.
#[must_use]
pub fn row_fits(actual: &[EffectRef], expected: &[EffectRef]) -> bool {
    is_open_row(expected)
        || actual.iter().any(EffectRef::is_var)
        || actual.iter().all(|effect| expected.contains(effect))
}

/// A type parameter or pack: the declaration binding it, and its slot there.
/// The one key a parameter is told apart and substituted by, so an enclosing
/// function's `T` and a callee's own `T` at one slot are two parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeParamId {
    pub owner: DefId,
    pub index: u32,
}

impl TypeParamId {
    /// The parameter in slot `index` of `owner`.
    #[must_use]
    pub fn nth(owner: DefId, index: usize) -> Self {
        Self {
            owner,
            index: u32::try_from(index).expect("a declaration's parameters fit u32"),
        }
    }

    /// A trait's `Self`, the first of its parameters.
    #[must_use]
    pub fn trait_self(trait_: DefId) -> Self {
        Self {
            owner: trait_,
            index: 0,
        }
    }

    /// The slot under which unrolling walk `walk` fills the elements of this
    /// pack. Above every declared slot, so it never shadows one.
    #[must_use]
    pub fn walk_slot(self, walk: u32) -> Self {
        const BASE: u32 = 1 << 30;
        const PACKS_PER_WALK: u32 = 1 << 10;
        const _: () = assert!(MAX_GENERIC_PARAMS <= PACKS_PER_WALK as usize);
        assert!(
            self.index < PACKS_PER_WALK && walk < BASE / PACKS_PER_WALK - 1,
            "a declaration's parameters and a body's walk nesting are bounded"
        );
        Self {
            owner: self.owner,
            index: BASE + walk * PACKS_PER_WALK + self.index,
        }
    }
}

/// What binds an element of a pack. Two elements of one pack are one type only
/// where one binder binds both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackStep {
    /// A walk in a body, by how many pack walks enclose it. Unrolling the walk
    /// fills it, under [`TypeParamId::walk_slot`].
    Walk(u32),
    /// The mapped pack whose element holds it, by how many mapped packs of the
    /// same pack nest inside that one: `[..[..[a, b]]]` binds `a` at `1` and
    /// `b` at `0`. Counting from inside gives two spellings of one mapping one
    /// type.
    Mapped(u32),
    /// [`Self::Mapped`] while the mapping's element is being built or
    /// substituted in, numbered apart from every other then open: what the
    /// building brings in cannot be captured.
    Open(u32),
    /// Nothing: any one element, which a bound on the pack is asked of.
    Any,
}

/// A generic associated type's own parameter: the trait declaring the
/// associated type, its name there, and the parameter's slot in its list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AssocParamId {
    pub owning_trait: DefId,
    pub assoc_name: String,
    pub index: u32,
}

/// What a use site fills a declaration's parameters with.
///
/// Keyed by the parameter itself. A slot carries its own index, and only the
/// declaration knows which index each of its parameters holds — a generic,
/// `&`-target, blanket or variadic-tuple impl numbers its slots differently,
/// and a partially concrete target leaves gaps no positional list can express.
/// `impl<T, ..F> Emit for T` is enough to break a positional reconstruction.
pub type TypeArgMap = IndexMap<TypeParamId, TypeId>;

/// `args` filling `owner`'s parameters in declaration order, which is how a
/// declaration numbers them.
#[must_use]
pub fn positional_substitution(owner: DefId, args: &[TypeId]) -> TypeArgMap {
    (0u32..)
        .zip(args)
        .map(|(index, &arg)| (TypeParamId { owner, index }, arg))
        .collect()
}

/// Type identifier for resolved types in TIR.
/// This is a newtype wrapper to prevent misuse of raw integers as `TypeId`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TypeId(pub u32);

impl std::fmt::Display for TypeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A set of heap object types, keyed by [`TypeTable::heap_object_key`]; `any`
/// stands for every type. The keys are sorted, so a union or a meet merges two
/// lists rather than hashing every key: the heap-effect summaries do one per
/// parameter and depth a call reaches.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct ObjectTypes {
    any: bool,
    keys: Vec<TypeId>,
}

impl ObjectTypes {
    /// The set of every type.
    pub fn everything() -> Self {
        Self {
            any: true,
            keys: Vec::new(),
        }
    }

    /// The set of `key` alone.
    pub fn one(key: TypeId) -> Self {
        Self {
            any: false,
            keys: vec![key],
        }
    }

    /// Whether the set is every type.
    pub fn is_any(&self) -> bool {
        self.any
    }

    /// The keys of a set that is not [`Self::is_any`], in ascending order.
    pub fn keys(&self) -> impl Iterator<Item = TypeId> + '_ {
        assert!(!self.any, "an `any` set has no key list");
        self.keys.iter().copied()
    }

    /// Whether `key` is in the set.
    pub fn contains(&self, key: TypeId) -> bool {
        self.any || self.keys.binary_search(&key).is_ok()
    }

    /// Whether the set has no type.
    pub fn is_empty(&self) -> bool {
        !self.any && self.keys.is_empty()
    }

    /// Add `key`.
    pub fn insert(&mut self, key: TypeId) {
        if !self.any
            && let Err(at) = self.keys.binary_search(&key)
        {
            self.keys.insert(at, key);
        }
    }

    /// Make the set every type.
    pub fn set_any(&mut self) {
        self.any = true;
        self.keys.clear();
    }

    /// `self ∪= other`.
    pub fn union(&mut self, other: &ObjectTypes) {
        if other.any {
            self.set_any();
        } else if !self.any {
            self.merge(&other.keys);
        }
    }

    /// Whether `self ∩ other` is non-empty.
    pub fn meets(&self, other: &ObjectTypes) -> bool {
        match (self.any, other.any) {
            (true, true) => true,
            (true, false) => !other.keys.is_empty(),
            (false, true) => !self.keys.is_empty(),
            (false, false) => intersection(&self.keys, &other.keys).next().is_some(),
        }
    }

    /// `self ∪= a ∩ b`.
    pub fn union_meet(&mut self, a: &ObjectTypes, b: &ObjectTypes) {
        match (a.any, b.any) {
            (true, true) => {
                self.set_any();
            }
            (true, false) => {
                self.union(b);
            }
            (false, true) => {
                self.union(a);
            }
            (false, false) if !self.any => {
                let met: Vec<TypeId> = intersection(&a.keys, &b.keys).collect();
                self.merge(&met);
            }
            (false, false) => {}
        }
    }

    /// Add the sorted `other` to the sorted keys.
    fn merge(&mut self, other: &[TypeId]) {
        if other.is_empty() {
            return;
        }
        if self.keys.is_empty() {
            self.keys.extend_from_slice(other);
            return;
        }
        // Most unions add nothing: find the first key `other` adds before
        // building a new list.
        let (mut i, mut j) = (0, 0);
        while j < other.len() {
            match self.keys.get(i).map(|k| k.cmp(&other[j])) {
                Some(std::cmp::Ordering::Less) => i += 1,
                Some(std::cmp::Ordering::Equal) => {
                    i += 1;
                    j += 1;
                }
                Some(std::cmp::Ordering::Greater) | None => break,
            }
        }
        if j == other.len() {
            return;
        }
        let mut merged = Vec::with_capacity(self.keys.len() + other.len() - j);
        merged.extend_from_slice(&self.keys[..i]);
        while i < self.keys.len() && j < other.len() {
            match self.keys[i].cmp(&other[j]) {
                std::cmp::Ordering::Less => {
                    merged.push(self.keys[i]);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    merged.push(other[j]);
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    merged.push(self.keys[i]);
                    i += 1;
                    j += 1;
                }
            }
        }
        merged.extend_from_slice(&self.keys[i..]);
        merged.extend_from_slice(&other[j..]);
        self.keys = merged;
    }
}

/// The keys two sorted lists share, in order.
fn intersection<'a>(a: &'a [TypeId], b: &'a [TypeId]) -> impl Iterator<Item = TypeId> + 'a {
    let (mut i, mut j) = (0, 0);
    std::iter::from_fn(move || {
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    let k = a[i];
                    i += 1;
                    j += 1;
                    return Some(k);
                }
            }
        }
        None
    })
}

/// Identity of an inference variable — see [`ResolvedType::InferVar`].
///
/// Minted per module by the elaborator, so two uses of the same polymorphic
/// signature get distinct variables. Unlike a [`ResolvedType::TypeParam`]
/// index, this is not positional: it names one unknown, not a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InferVarId(pub u32);

impl std::fmt::Display for InferVarId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "?{}", self.0)
    }
}

/// A struct shape the compiler minted rather than source declared.
///
/// A struct literal is identified by its fields, because two literals of the
/// same shape are one type. A closure environment is identified by the name
/// lowering assigns it, because two closures with identical captures are
/// still two environments.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum AnonShape {
    Fields(Vec<(String, TypeId)>),
    Synthetic(String),
    /// The type a tagged template literal denotes, identified by its static
    /// shape: two sites writing one template reach one type (WEP 2026-01-10).
    Template(TemplateShape),
}

/// One hole of a template shape: its expression's type and its specifier as
/// written.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct TemplateHole {
    pub ty: TypeId,
    pub spec: Option<String>,
}

/// The static part of a tagged template literal: its holes, and how it is
/// delimited. The literal segments are no part of it: a value carries its
/// own, so templates differing only in their text share one type and one
/// instantiation of the tag.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct TemplateShape {
    pub holes: Vec<TemplateHole>,
    pub quote: Quote,
}

impl TemplateShape {
    /// Segment `k`, cooked or raw, as `builtin::template_segment` numbers it.
    #[must_use]
    pub fn segment_key(k: usize, raw: bool) -> u32 {
        (2 * k + usize::from(raw)) as u32
    }

    /// The segment `key` numbers, and whether it is the raw form.
    #[must_use]
    pub fn segment_of(key: u32) -> (usize, bool) {
        ((key / 2) as usize, key % 2 == 1)
    }

    /// The field holding the segment `key` numbers. The segments follow the
    /// holes, so a hole's field index is its own.
    #[must_use]
    pub fn segment_field(&self, key: u32) -> u32 {
        self.holes.len() as u32 + key
    }

    /// The name of field `index`: a hole's or a segment's.
    #[must_use]
    pub fn field_name(&self, index: u32) -> String {
        match index.checked_sub(self.holes.len() as u32) {
            None => format!("h{index}"),
            Some(key) => match Self::segment_of(key) {
                (k, false) => format!("s{k}"),
                (k, true) => format!("r{k}"),
            },
        }
    }

    /// The segment keys, one cooked and one raw per segment, in field order.
    pub fn segment_keys(&self) -> std::ops::Range<u32> {
        0..Self::segment_key(self.holes.len() + 1, false)
    }

    #[must_use]
    pub fn hole_types(&self) -> Vec<TypeId> {
        self.holes.iter().map(|hole| hole.ty).collect()
    }
}

/// Hold `field`'s value, a hole of type `hole_ty`, as the shape's field does
/// ([`TypeTable::hole_field_type`]), and answer the local the `&` takes, which
/// the caller records as address-taken. Only a closed type decides it, so an
/// open shape's literal is held once substituted; holding twice is a no-op.
pub fn hold_hole(field: &mut TirStructField, hole_ty: TypeId, tt: &mut TypeTable) -> Option<u32> {
    let field_ty = tt.hole_field_type(hole_ty);
    // Monomorphization holds a substituted shape before its instances are
    // drained, while one generic instance may still be spelled by two ids of
    // its arguments.
    let same =
        |tt: &TypeTable, a: TypeId, b: TypeId| a == b || tt.instance_key(a) == tt.instance_key(b);
    if same(tt, field_ty, hole_ty) || same(tt, field.value.type_id, field_ty) {
        return None;
    }
    assert!(
        same(tt, field.value.type_id, hole_ty),
        "a hole's value has the hole's type"
    );
    let taken = match &field.value.kind {
        TirExprKind::Local { index, .. } => Some(*index),
        _ => None,
    };
    let span = field.value.span;
    let value = field.value.take();
    field.value = TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Ref,
            expr: Box::new(value),
        },
        field_ty,
        span,
    );
    taken
}

/// `left op right`, where `op` answers a `bool`.
pub fn bool_op(op: TirBinaryOp, left: TirExpr, right: TirExpr, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
        TypeTable::BOOL,
        span,
    )
}

/// `{ stmts; value }`, where `value` is a `bool`.
pub fn bool_block(mut stmts: Vec<TirStmt>, value: TirExpr, span: Span) -> TirExpr {
    stmts.push(TirStmt::new(TirStmtKind::Expr(value), span));
    TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        TypeTable::BOOL,
        span,
    )
}

/// `expr` dereferenced through every reference its type is represented as, a
/// newtype over one cast to it first: a value of [`TypeTable::peel_refs`].
pub fn deref_to_matched(expr: TirExpr, type_table: &TypeTable) -> TirExpr {
    deref_to_depth(expr, 0, type_table)
}

/// `expr` dereferenced while `pointee` answers for its type.
fn deref_while(
    mut expr: TirExpr,
    type_table: &TypeTable,
    mut pointee: impl FnMut(TypeId) -> Option<TypeId>,
) -> TirExpr {
    while let Some(target) = pointee(expr.type_id) {
        expr = deref_once(expr, target, type_table);
    }
    expr
}

/// `*expr`, of type `target`: a newtype over a reference is cast to the
/// reference it is represented as first, which is what a `Deref` reads.
fn deref_once(expr: TirExpr, target: TypeId, type_table: &TypeTable) -> TirExpr {
    let span = expr.span;
    let reference = type_table.representation_head(expr.type_id);
    TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: Box::new(reinterpret(expr, reference, span)),
        },
        target,
        span,
    )
}

/// `expr` dereferenced until `layers` references remain over its pointee: how
/// a receiver reaches the impl of its pointee through however many references
/// hold it.
pub fn deref_to_layers(mut expr: TirExpr, layers: usize, type_table: &TypeTable) -> TirExpr {
    while type_table.spelled_ref_depth(expr.type_id) > layers {
        let pointee = type_table
            .spelled_ref_pointee(expr.type_id)
            .expect("a type with a reference layer points at something");
        let span = expr.span;
        expr = TirExpr::new(
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: Box::new(expr),
            },
            pointee,
            span,
        );
    }
    expr
}

/// `expr` dereferenced until `layers` references remain over its pointee, a
/// newtype over a reference counted as that reference.
pub fn deref_to_depth(expr: TirExpr, layers: usize, type_table: &TypeTable) -> TirExpr {
    let mut extra = type_table
        .reference_path(expr.type_id)
        .0
        .len()
        .saturating_sub(layers);
    deref_while(expr, type_table, |t| {
        (extra > 0).then(|| {
            extra -= 1;
            type_table
                .referent(t)
                .expect("a type with a reference layer points at something")
        })
    })
}

/// `expr` dereferenced through every reference that holds what it reaches: the
/// struct or tuple a field is read out of.
pub fn deref_to_held(expr: TirExpr, type_table: &TypeTable) -> TirExpr {
    deref_while(expr, type_table, |t| type_table.referent(t))
}

/// `base.<field_index>`: a step out of the struct or tuple itself, so every
/// reference `base` holds it through is dereferenced.
pub fn field_access(
    base: TirExpr,
    field_index: u32,
    field_type: TypeId,
    span: Span,
    type_table: &TypeTable,
) -> TirExpr {
    TirExpr::new(
        TirExprKind::FieldAccess {
            expr: Box::new(deref_to_held(base, type_table)),
            field_index,
        },
        field_type,
        span,
    )
}

/// `expr` holding as many references over its pointee as `target` does: a layer
/// too many dereferenced, a missing one taken, as a receiver spelled as the
/// first argument of `Trait::method(recv)` is adjusted to its `self`.
pub fn to_layers_of(expr: TirExpr, target: TypeId, type_table: &TypeTable) -> TirExpr {
    let want = type_table.spelled_ref_depth(target);
    let have = type_table.spelled_ref_depth(expr.type_id);
    if have >= want {
        return deref_to_layers(expr, want, type_table);
    }
    let missing: Vec<TypeId> =
        std::iter::successors(Some(target), |&t| type_table.spelled_ref_pointee(t))
            .take(want - have)
            .collect();
    missing.into_iter().rev().fold(expr, |expr, layer| {
        let op = if type_table.is_spelled_mut_ref(layer) {
            TirUnaryOp::MutRef
        } else {
            TirUnaryOp::Ref
        };
        let span = expr.span;
        TirExpr::new(
            TirExprKind::Unary {
                op,
                expr: Box::new(expr),
            },
            layer,
            span,
        )
    })
}

/// The reference the newtype `expr` holds wraps (`type H = &mut T`): `expr`'s
/// own references dereferenced away, then the newtype cast to the reference it
/// is represented as.
pub fn wrapped_reference(expr: TirExpr, type_table: &TypeTable) -> TirExpr {
    let mut expr = deref_to_layers(expr, 0, type_table);
    while type_table.spelled_ref_pointee(expr.type_id).is_none() {
        let ResolvedType::Newtype { base_type, .. } = *type_table.get(expr.type_id) else {
            unreachable!("the caller passes a newtype over a reference");
        };
        let span = expr.span;
        expr = reinterpret(expr, base_type, span);
    }
    expr
}

/// A written shape a substituted one is made from, and the substitution that
/// makes it, over every parameter the origin mentions: what instantiating the
/// origin's methods applies. Binding the two shapes again cannot recover it
/// where a field is a pack or a projection.
#[derive(Debug, Clone)]
pub struct ShapeSubstitution {
    pub origin: AnonStructId,
    pub params: TypeArgMap,
}

/// What a struct type's head is.
///
/// A struct literal with no type name has no declaration and no node to
/// identify it by — two literals of the same shape intern to one type on
/// purpose — so the head says which of the two it is rather than carrying a
/// `DefId` that would have to be invented for the second.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StructDef {
    Decl(DefId),
    Anon(AnonStructId),
}

impl StructDef {
    /// The declaration this head names, or `None` for a shape that names none.
    #[must_use]
    pub fn decl(self) -> Option<DefId> {
        match self {
            Self::Decl(def) => Some(def),
            Self::Anon(_) => None,
        }
    }
}

/// A walk over a tuple holding a pack. Its body is typed once, at one step of
/// the first pack.
#[derive(Debug, Clone)]
pub struct PackWalk {
    /// The pack the body is typed at, as the tuple holds it.
    pub pack: TypeId,
    /// The element of the tuple one step reads.
    pub element: TypeId,
    /// Whether the tuple is walked through a reference.
    pub by_ref: bool,
    pub parts: Vec<WalkedPart>,
}

impl PackWalk {
    /// The pack whose bare name the body may write for the step's element:
    /// none where a position says nothing of it.
    #[must_use]
    pub fn named_pack(&self) -> Option<TypeId> {
        (self.parts.iter())
            .all(|part| part.step.is_some())
            .then_some(self.pack)
    }
}

/// One position of a walked tuple, a single element or a run of them.
#[derive(Debug, Clone, Copy)]
pub struct WalkedPart {
    /// The type the tuple holds there.
    pub held: TypeId,
    /// What the body's pack element is there, `None` where the walk's element
    /// says nothing of it (`[..i32]`).
    pub step: Option<TypeId>,
}

/// One position in a tuple's layout: a pack standing for a run of positions,
/// or a single slot holding one type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TupleSlot {
    Fixed,
    Pack(TypeParamId),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResolvedType {
    Primitive(PrimitiveType),
    Unit,
    Never,
    Struct {
        /// The declaration this was written from, or the shape it was built
        /// from. Never a spelling: a monomorphized struct used to store the
        /// rendered `TreeMap<String,i32>` and a `base_name` to recover the head
        /// from, which is what let its spelling pass as a declaration name
        /// wherever the two were matched together.
        def: StructDef,
        /// What this instantiation was made with; empty for a declaration
        /// written as such. The mangled spelling is derived from the two —
        /// see [`TypeTable::struct_mangled_name`].
        type_args: Vec<TypeId>,
    },
    Enum {
        def: DefId,
    },
    /// A Component Model resource: an opaque handle (i32), whose type
    /// arguments (`Stream<u8>`) last to codegen.
    Resource {
        def: DefId,
        type_args: Vec<TypeId>,
    },
    /// A variant, applied to its type arguments (`Option<i32>`); none for the
    /// declaration itself. A generic variant keeps one declaration, so its
    /// instances are never monomorphized into types of their own.
    Variant {
        def: DefId,
        type_args: Vec<TypeId>,
    },
    // TODO: represent `Option<T>` as `ref null T` when `T` is a non-nullable
    // reference, dropping the discriminant struct. `Option<Option<T>>` must not
    // take that route — its null would be ambiguous.
    Ref(TypeId),
    MutRef(TypeId),
    Function {
        params: Vec<TypeId>,
        return_type: TypeId,
        effects: Vec<EffectRef>,
    },
    /// Type parameter (e.g., `T` in `struct Box<T>`) — a *rigid* variable.
    ///
    /// It stands for whatever a caller instantiates the binding item with, so
    /// inside that item it is opaque: nothing but itself is assignable to it.
    /// It appears only within the item that binds it; a *use* of a polymorphic
    /// signature instantiates these into [`ResolvedType::InferVar`]s.
    ///
    /// Its name lives beside it ([`TypeTable::param_name`]), not inside it, so
    /// nothing can tell two parameters apart, or take them for one, by name.
    ///
    /// [`TypeTable::param_name`]: crate::type_table::TypeTable::param_name
    TypeParam {
        id: TypeParamId,
    },
    /// Inference variable — a *flexible* variable standing for a type the
    /// solver has yet to determine. Minted when a use site instantiates a
    /// polymorphic signature: where a rigid parameter rejects anything but
    /// itself, a variable accepts and records.
    ///
    /// Reaches no recorded fact — `finalize_infer_holes` substitutes every
    /// one away. The intermediate types built on one stay interned, as every
    /// type ever considered does, so a pass enumerating
    /// [`TypeTable::all_types`] must select with [`TypeTable::is_concrete`].
    InferVar(InferVarId),
    /// Type pack parameter (`..T` in `fn foo<..T>(x: [..T])`), living inside
    /// tuples until substitution expands it. `mapped_elem` separates an identity
    /// pack (`None` — element `i` is `F_i`) from a mapped one (`Some(R)` —
    /// element `i` is `R` with `F_i` for the [`PackStep::Mapped`] element the
    /// mapping binds, degenerating to `|F|` copies of `R` when `R` does not
    /// mention that element). A `[..F]` inside `R` is the whole pack.
    TypePack {
        id: TypeParamId,
        mapped_elem: Option<TypeId>,
    },
    /// An inference variable standing for a pack inside a tuple, which its
    /// answer, a tuple, splices into: a use site instantiates a
    /// [`ResolvedType::TypePack`] into one. Outside a tuple the variable is
    /// the plain [`ResolvedType::InferVar`], the whole list as one type
    /// argument. `mapped_elem` is a pack's, binding an element of the unmapped
    /// variable.
    PackVar {
        var: InferVarId,
        mapped_elem: Option<TypeId>,
    },
    /// One element of an identity pack: what `for let v of t` over `t: [..T]`
    /// binds `v` to. Apart from the pack because a tuple splices a pack it
    /// holds: `[v, 7]` is `[T_k, i32]`, where the pack would make it
    /// `[..T, i32]`. It carries the pack's bounds.
    ///
    /// Nested walks over one pack bind different elements, so the element is
    /// also its binder's: `x` and `v` in `for x of t { for v of t { … } }` have
    /// two types, and `pick::<A>(x, v)` does not unify them.
    PackElement {
        /// The identity [`ResolvedType::TypePack`] this is an element of, or
        /// the unmapped [`ResolvedType::PackVar`] standing for one.
        pack: TypeId,
        step: PackStep,
    },
    /// A generic associated type's own parameter (`E` in `type Buf<E> =
    /// List<E>;`), standing in a binding for the argument a projection supplies.
    ///
    /// Apart from [`ResolvedType::TypeParam`] because the two are filled at
    /// different times: an impl's parameters by the receiver, this by each
    /// projection's arguments, which [`TypeTable::instantiate_family`] fills.
    /// So a binding holding only these is as concrete as its impl.
    ///
    /// Identified by its position in the declaration, never by the name a
    /// site writes it under: an impl may rename it, and the two are one. The
    /// declaration's spelling lives beside it, as a [`ResolvedType::TypeParam`]'s
    /// does.
    AssocParam(AssocParamId),
    /// A tuple, `[i32, String]`: the elements, among which a
    /// [`ResolvedType::TypePack`] stands for the run it expands to.
    Tuple(Vec<TypeId>),
    /// Associated type projection: `T::X` where T is a type parameter with a trait bound.
    /// During concrete instantiation this is resolved to the concrete associated type.
    AssocTypeProjection {
        /// The type-parameter `TypeId` (must be a `TypeParam` variant)
        param_id: TypeId,
        /// Name of the associated type (e.g., `"Value"` in `T::Value`)
        assoc_name: String,
        /// The associated type's own arguments (`i32` in `T::Buf<i32>`), empty
        /// for one that declares no parameters.
        args: Vec<TypeId>,
        /// The trait declaring `assoc_name`: `Self::Err` inside `trait FromStr`
        /// is `<Self as FromStr>::Err`.
        // Part of the identity, so a projection built under one module's
        // `FromStr` is never answered by another's.
        owning_trait: DefId,
        /// The arguments `owning_trait` is reached at, one per its type
        /// parameter, defaults filled: `Holder<i32>`'s `Out` and
        /// `Holder<String>`'s are two types.
        ///
        /// What the declaration bounds the projection by is read off its
        /// [`AssocTypeSig`] at these, never stored: a projection is built while
        /// signatures are, and two associated types may each bound the other.
        trait_args: Vec<TypeId>,
        /// Resolved associated type bindings (e.g., [("Item", `u8_typeid`)] for `I::Iter`
        /// when I: `IntoIterator`<Item = u8> and `IntoIterator::Iter`: Iterator<Item = `Self::Item`>)
        assoc_type_bindings: Vec<(String, TypeId)>,
    },
    /// Raw GC array intrinsic (`Array<T>`)
    /// This is the underlying storage type for `String` and `List<T>` structs
    BuiltinArray(TypeId),
    /// Newtype: a distinct type wrapping a base type with the same representation.
    /// Created by `type T = U;` declarations.
    /// Newtypes are distinct from their base types but can be cast between them.
    Newtype {
        def: DefId,
        /// What this instantiation was made with; empty for a declaration
        /// written as such. The same head/arguments split `Struct` has — the
        /// stored name used to bake them into the head (`MyArray<i32>`), which
        /// is a fused spelling no `impl` header writes.
        type_args: Vec<TypeId>,
        /// The direct base type (may be another newtype for chained newtypes)
        base_type: TypeId,
    },
    /// Flags: a bitmask type over u32.
    /// Created by `flags F { A, B, C }` declarations.
    /// Distinct from Newtype so flags can be detected without name-based lookup.
    Flags {
        def: DefId,
    },
    Unknown,
    Error,
}

/// A trait at the arguments it was instantiated at (WEP 2026-08-12): `Combine`
/// and `Combine<Inch>` are two. `args` holds only what an impl wrote beyond the
/// declared defaults, so a bound — writing none — is always [`TraitRef::bare`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraitRef {
    pub decl: DefId,
    pub args: Vec<TypeId>,
}

impl TraitRef {
    #[must_use]
    pub fn bare(decl: DefId) -> Self {
        Self {
            decl,
            args: Vec::new(),
        }
    }

    #[must_use]
    pub fn new(decl: DefId, args: Vec<TypeId>) -> Self {
        Self { decl, args }
    }
}

/// A trait's own frame, resolved once: slot 0 is `Self`, its type parameters
/// follow, and each declared default is written over the ones before it.
#[derive(Debug, Clone)]
pub struct TraitFrame {
    /// The frame's `Self`.
    pub self_param: TypeId,
    /// One per the trait's type parameter (every one but an effect) in
    /// declaration order: the positions a trait reference's arguments fill.
    /// `None` for one the frame binds to no type.
    pub params: Vec<Option<TypeId>>,
    /// The default each of [`Self::params`] declares, in this frame.
    pub defaults: Vec<Option<TypeId>>,
    /// The position among [`Self::params`] of the pack, which a reference
    /// writes as a run of arguments rather than one.
    pub pack: Option<usize>,
}

/// What a trait declares of one of its associated types, resolved once in the
/// trait's own frame: slot 0 is `Self`, the trait's parameters follow, and the
/// associated type's own parameters are [`ResolvedType::AssocParam`]s. A reader
/// instantiates it by substitution, never by reading the declaration's names in
/// a frame of its own.
#[derive(Debug, Clone)]
pub struct AssocTypeSig {
    /// The trait declaring the associated type.
    pub owning_trait: DefId,
    /// The associated type's name.
    pub assoc_name: String,
    /// The declaring trait's frame, which the rest is written in.
    pub frame: Arc<TraitFrame>,
    /// The associated type's own parameters, in declaration order.
    pub params: Vec<TypeId>,
    /// The bounds each of [`Self::params`] declares.
    pub param_bounds: Vec<Vec<DeclaredBound>>,
    /// The bounds the associated type declares on itself (`type A: Bound`).
    pub bounds: Vec<DeclaredBound>,
}

/// Every argument a projection names apart from its base: the associated
/// type's own and its trait's. A walk reading one reads both.
pub fn projection_arguments<'a>(
    args: &'a [TypeId],
    trait_args: &'a [TypeId],
) -> impl Iterator<Item = TypeId> + 'a {
    args.iter().chain(trait_args).copied()
}

/// The prelude struct a `kind` range literal builds.
pub fn range_item(kind: RangeKind) -> CompilerItem {
    match kind {
        RangeKind::Exclusive => CompilerItem::RangeExclusive,
        RangeKind::Inclusive => CompilerItem::RangeInclusive,
    }
}

// A program holds hundreds of thousands of these, so a variant that grows one
// is boxed instead.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<TirExpr>() <= 144 && size_of::<TirStmt>() <= 240);

#[derive(Debug, Clone)]
pub struct TirExpr {
    pub kind: TirExprKind,
    pub type_id: TypeId,
    pub span: Span,
    /// What a pass decided about this node, written where it decided it while
    /// it held the body by reference. The node is its own identity: a span is
    /// none, since every synthesized node shares one, and a copy carries the
    /// decision along. Atomic so lowering's ownership walk can mark the bodies
    /// of different functions on different threads.
    marks: MarkCell,
}

/// An [`ExprMarks`] packed into one atomic word.
#[derive(Default)]
struct MarkCell(std::sync::atomic::AtomicU16);

impl MarkCell {
    const IN_PLACE: u16 = 1;
    const MOVES: u16 = 2;
    const WRITTEN: u16 = 4;
    const EXTENDED: u16 = 8;
    const OPERAND: u16 = 16;
    const KEPT: u16 = 32;
    const TAKEN: u16 = 64;
    const ELEMENT: u16 = 128;
    const FOLDED_LITERAL: u16 = 256;
    const CAPTURE_BOX: u16 = 512;
    const FORWARDED: u16 = 1024;
    const REPORTED: u16 = 2048;
    const ELEMENT_STORE: u16 = 4096;
    const SUBSCRIPT: u16 = 8192;
    const UNWRITTEN: u16 = 16384;
    const GUARD: u16 = 32768;

    fn unpack(bits: u16) -> ExprMarks {
        ExprMarks {
            in_place: bits & Self::IN_PLACE != 0,
            moves: bits & Self::MOVES != 0,
            written: bits & Self::WRITTEN != 0,
            extended: bits & Self::EXTENDED != 0,
            operand: bits & Self::OPERAND != 0,
            kept: bits & Self::KEPT != 0,
            taken: bits & Self::TAKEN != 0,
            element: bits & Self::ELEMENT != 0,
            folded_literal: bits & Self::FOLDED_LITERAL != 0,
            capture_box: bits & Self::CAPTURE_BOX != 0,
            forwarded: bits & Self::FORWARDED != 0,
            reported: bits & Self::REPORTED != 0,
            element_store: bits & Self::ELEMENT_STORE != 0,
            subscript: bits & Self::SUBSCRIPT != 0,
            unwritten: bits & Self::UNWRITTEN != 0,
            guard: bits & Self::GUARD != 0,
        }
    }

    fn pack(marks: ExprMarks) -> u16 {
        [
            (marks.in_place, Self::IN_PLACE),
            (marks.moves, Self::MOVES),
            (marks.written, Self::WRITTEN),
            (marks.extended, Self::EXTENDED),
            (marks.operand, Self::OPERAND),
            (marks.kept, Self::KEPT),
            (marks.taken, Self::TAKEN),
            (marks.element, Self::ELEMENT),
            (marks.folded_literal, Self::FOLDED_LITERAL),
            (marks.capture_box, Self::CAPTURE_BOX),
            (marks.forwarded, Self::FORWARDED),
            (marks.reported, Self::REPORTED),
            (marks.element_store, Self::ELEMENT_STORE),
            (marks.subscript, Self::SUBSCRIPT),
            (marks.unwritten, Self::UNWRITTEN),
            (marks.guard, Self::GUARD),
        ]
        .into_iter()
        .filter(|(set, _)| *set)
        .fold(0, |bits, (_, bit)| bits | bit)
    }

    fn get(&self) -> ExprMarks {
        Self::unpack(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn set(&self, marks: ExprMarks) {
        self.0
            .store(Self::pack(marks), std::sync::atomic::Ordering::Relaxed);
    }

    /// Rewrite the marks in one atomic step, so no other thread's mark is lost.
    fn update(&self, mut f: impl FnMut(&mut ExprMarks)) {
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        self.0.update(relaxed, relaxed, |bits| {
            let mut marks = Self::unpack(bits);
            f(&mut marks);
            Self::pack(marks)
        });
    }
}

impl Clone for MarkCell {
    fn clone(&self) -> Self {
        let copy = Self::default();
        copy.set(self.get());
        copy
    }
}

impl std::fmt::Debug for MarkCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

/// What lowering's ownership walk decided about one expression.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExprMarks {
    /// An assignment, or a `List::index_assign` call, that writes into the
    /// storage its place holds rather than repointing the place: a holder of
    /// that storage may read it afterwards (WEP 2026-10-13).
    pub in_place: bool,
    /// A value read, a whole local's or a materialization out of an aggregate,
    /// that hands its storage over, so it needs no copy (WEP 2026-05-21).
    pub moves: bool,
    /// A by-value argument whose storage the call's evaluation may write before
    /// the callee is done with it: a confined parameter still copies it.
    pub written: bool,
    /// A temporary a `let` keeps borrowed, which drops as the `let`'s scope
    /// ends rather than its statement: Rust's temporary lifetime extension.
    pub extended: bool,
    /// The value of a binding reify made to evaluate an operand once and in
    /// order, which owns nothing of its own (WEP 2026-05-26, "A binding reify
    /// makes owns nothing").
    pub operand: bool,
    /// The initializer of a `let` the source wrote, which keeps a temporary it
    /// borrows until the `let`'s scope ends.
    pub kept: bool,
    /// A value taken whatever position it stands in, a `&mut` moved rather
    /// than reborrowed: the initializer of a `let` binding one name with no
    /// type stated, a tuple `for`'s element, a `for`'s iterable the loop takes
    /// though its receiver may lend it, and a read of a binding reify made
    /// that hands its value on.
    pub taken: bool,
    /// An element a subscript reads, which its container keeps: a place in
    /// what it reads, never a temporary.
    pub element: bool,
    /// A labeled block reify folds a literal with a spread into, member by
    /// member: its `let` and its calls' arguments hold the literal's members.
    pub folded_literal: bool,
    /// The `&mut` of a binding a closure captures mutably, which the closure
    /// holds and reads the binding through: the binding itself to the move
    /// check, as is the dereference of it a read in the closure spells.
    pub capture_box: bool,
    /// A field a functional update `..base` forwards from its base.
    pub forwarded: bool,
    /// A value a failing `assert` quotes in its report. The value may have
    /// moved by then, and the report says so rather than reading it, so the
    /// move check takes the read for no use.
    pub reported: bool,
    /// A call writing elements of its receiver in place: the `index_assign` a
    /// subscript store `recv[i] = v` becomes, or the `index_swap` of
    /// `[c[i], c[j]] = [c[j], c[i]]`. The move check takes it for a `&mut` use
    /// of the container only where it drops an element.
    pub element_store: bool,
    /// The accessor call lending a subscript's element, bound ahead of the
    /// place that reads through it (`tir_place::hoist_place`). It is still the
    /// subscript's, judged with the write through that place.
    pub subscript: bool,
    /// A `Move` the ownership walk made of a read with no `move` written, which
    /// the move check refuses of a binding the source declares.
    pub unwritten: bool,
    /// The guard of a `matches`, which stands as its arm's body. The move check
    /// lends it what the pattern binds, as it does an arm's `guard`.
    pub guard: bool,
}

impl TirExpr {
    pub fn new(kind: TirExprKind, type_id: TypeId, span: Span) -> Self {
        Self {
            kind,
            type_id,
            span,
            marks: MarkCell::default(),
        }
    }

    /// This expression, leaving a unit in its place.
    pub fn take(&mut self) -> TirExpr {
        let span = self.span;
        std::mem::replace(self, TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span))
    }

    #[must_use]
    pub fn marks(&self) -> ExprMarks {
        self.marks.get()
    }

    pub fn mark(&self, set: impl FnMut(&mut ExprMarks)) {
        self.marks.update(set);
    }

    /// Replace `self` with `with`, the same value spelled another way, which
    /// keeps what the ownership walk decided about it.
    pub fn rewrite(&mut self, with: TirExpr) {
        let marks = self.marks();
        *self = with;
        self.marks.set(marks);
    }

    /// Whether `self`, an element of a tuple literal, splices in the fields of
    /// a tuple holding a pack, which monomorphization expands.
    pub fn splices_pack(&self) -> bool {
        matches!(
            self.kind,
            TirExprKind::TupleSpread { .. } | TirExprKind::TypePackExpansion { .. }
        )
    }

    /// The place `self` moves out of, or `self` where it moves nothing.
    pub fn unmoved(&self) -> &Self {
        match &self.kind {
            TirExprKind::Move { expr } => expr,
            _ => self,
        }
    }

    /// The value of the place `self` names, moved out of it.
    pub fn moved(self) -> Self {
        let (type_id, span) = (self.type_id, self.span);
        Self::new(
            TirExprKind::Move {
                expr: Box::new(self),
            },
            type_id,
            span,
        )
    }
}

#[derive(Debug, Clone)]
pub struct FunctionRef {
    pub module_source: ModuleSource,
    pub name: String,
    /// The declaration the call's producer selected, which a template call
    /// instantiates. `None` where the producer selected none.
    pub template: Option<TemplateId>,
    pub monomorph_info: Option<MonomorphInfo>,
    pub method_info: Option<LocalMethodName>,
}

impl FunctionRef {
    pub fn of_intrinsic(intrinsic: Intrinsic) -> Self {
        Self {
            module_source: ModuleSource::builtin(),
            name: intrinsic.name().to_string(),
            template: None,
            monomorph_info: None,
            method_info: None,
        }
    }

    /// `intrinsic` at `type_args`.
    pub fn of_intrinsic_at(intrinsic: Intrinsic, type_args: Vec<TypeId>) -> Self {
        Self {
            monomorph_info: Some(MonomorphInfo {
                generic_name: intrinsic.name().to_string(),
                impl_type_args: type_args,
                method_type_args: Vec::new(),
            }),
            ..Self::of_intrinsic(intrinsic)
        }
    }

    /// Create a `FunctionRef` by extracting metadata from a resolved `TirFunction`.
    pub fn from_resolved(func: &TirFunction, module_source: ModuleSource) -> Self {
        Self {
            module_source,
            name: func.name.clone(),
            template: func.template_id(),
            monomorph_info: func.monomorph_info.clone(),
            method_info: func.method_info.clone(),
        }
    }

    /// Point this call at its callee's `unchecked` twin.
    pub fn retarget_to_unchecked_twin(&mut self) {
        self.name = unchecked_twin_name(&self.name);
        if let Some(info) = &mut self.method_info {
            info.mark_unchecked();
        }
        if let Some(mono) = &mut self.monomorph_info {
            mono.generic_name = unchecked_twin_name(&mono.generic_name);
        }
        self.template = self.template.as_ref().map(TemplateId::unchecked_twin);
    }

    /// Point this call, aimed at an `unchecked` twin, back at the function it
    /// is the twin of.
    pub fn retarget_to_checked(&mut self) {
        self.name = checked_name(&self.name).to_string();
        if let Some(info) = &mut self.method_info {
            info.mark_checked();
        }
        if let Some(mono) = &mut self.monomorph_info {
            mono.generic_name = checked_name(&mono.generic_name).to_string();
        }
        self.template = self.template.as_ref().and_then(TemplateId::checked);
    }

    /// The function this reference denotes, keyed as NIR's
    /// `FunctionRef::function_id` keys it. Not by `method_info`: monomorphization
    /// points a call at an instance by its `name` alone, so the template's
    /// `method_info` stays on the call.
    pub fn function_id(&self) -> FunctionId {
        FunctionId::from_module_source(&self.module_source, &self.name)
    }

    pub fn intrinsic(&self) -> Option<Intrinsic> {
        DeclarationLookup::from(self).intrinsic()
    }

    /// Whether this call reaches the body of `template`.
    pub fn instantiates(&self, template: &TemplateId) -> bool {
        self.template.as_ref() == Some(template)
    }

    pub fn is_intrinsic(&self, intrinsic: Intrinsic) -> bool {
        self.intrinsic() == Some(intrinsic)
    }

    /// Check if this function is monomorphized (instantiated from a generic)
    pub fn is_monomorphized(&self) -> bool {
        self.monomorph_info.is_some()
    }

    /// Check if this is a method (instance or static) as opposed to a free function.
    pub fn is_method(&self) -> bool {
        self.method_info.is_some()
    }
}

/// A function argument bundled with its parameter mutability metadata.
///
/// `is_mut` reflects whether the callee declares this parameter as `mut`.
/// It controls value-copy semantics at the call site in the WIR translation phase.
/// An empty `args` list or missing metadata defaults to conservative (copy).
#[derive(Debug, Clone)]
pub struct CallArg {
    pub expr: TirExpr,
    /// Whether the callee declares this parameter as `mut`.
    pub is_mut: bool,
}

impl CallArg {
    pub fn new(expr: TirExpr, is_mut: bool) -> Self {
        Self { expr, is_mut }
    }
}

impl TirExprKind {
    pub(crate) fn func_ref(
        module_source: ModuleSource,
        name: String,
        type_args: Vec<TypeId>,
        template: Option<TemplateId>,
    ) -> Self {
        Self::FuncRef {
            module_source: Box::new(module_source),
            name,
            type_args,
            template: template.map(Box::new),
        }
    }

    /// The written declaration [`Self::reached_function`] reaches, where the
    /// producer selected one.
    pub(crate) fn reached_def(&self) -> Option<DefId> {
        match self {
            TirExprKind::Call { func, .. } => func.template.as_ref()?.def(),
            TirExprKind::FuncRef { template, .. } => template.as_deref()?.def(),
            _ => None,
        }
    }

    /// The function this calls, or names as a value: one used as a value is
    /// called through it, so it is reached as a call is.
    pub(crate) fn reached_function(&self) -> Option<(&ModuleSource, &String)> {
        match self {
            TirExprKind::Call { func, .. } => Some((&func.module_source, &func.name)),
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => Some((module_source, name)),
            _ => None,
        }
    }

    /// Build `recv.m(args)`: a [`TirExprKind::Call`] whose receiver heads the
    /// argument list, so `args[i]` maps to the callee's `params[i]`.
    ///
    /// Callers are expected to have typechecked `args` against the callee's
    /// declared parameter types before reaching here.
    ///
    /// The receiver's `is_mut` is left `false`; `lower` fills the real value in
    /// from the callee's `self` parameter, which is where every consumer of it
    /// lives.
    pub(crate) fn method_call(
        receiver: TirExpr,
        func: FunctionRef,
        type_args: Vec<TypeId>,
        args: Vec<CallArg>,
    ) -> Self {
        Self::Call {
            func: Box::new(func),
            type_args,
            args: CallArgs::method(CallArg::new(receiver, false), args),
        }
    }

    /// An instance-method call viewed as receiver plus the arguments after it.
    /// `None` for a free call.
    ///
    /// The split is a view, not storage: the node keeps one argument list in the
    /// callee's parameter order, so a pass that treats every argument alike
    /// (traversal, substitution, type-arg rewriting) matches `Call` directly and
    /// never needs this.
    pub fn as_method_call(&self) -> Option<(&TirExpr, &FunctionRef, &[CallArg])> {
        let TirExprKind::Call { func, args, .. } = self else {
            return None;
        };
        let (Some(receiver), rest) = args.split() else {
            return None;
        };
        Some((&receiver.expr, func, rest))
    }

    /// `args[0]` of a call whose callee declares a receiver, whichever spelling
    /// wrote it. [`Self::as_method_call`] answers for dot syntax alone, and
    /// gates the lowering rules only that spelling may take.
    pub fn call_receiver(&self) -> Option<(&TirExpr, &FunctionRef)> {
        let TirExprKind::Call { func, args, .. } = self else {
            return None;
        };
        Some((&args.first()?.expr, func))
    }
}

#[derive(Debug, Clone)]
pub enum TirExprKind {
    IntLiteral {
        value: u64,
        repr: String,
    },
    FloatLiteral {
        value: f64,
        repr: String,
    },
    BoolLiteral(bool),
    CharLiteral(char),
    StringLiteral(String),
    /// Byte array literal from `#include_bytes`. Lowered to `List<u8>` via data segment.
    BytesLiteral(Vec<u8>),
    Null,
    Unit,

    Local {
        index: u32,
        name: String,
    },
    FuncRef {
        module_source: Box<ModuleSource>,
        name: String,
        /// Type arguments pinned for a generic function reference (either via
        /// turbofish `identity::<i32>` or inferred from an expected `fn(...)`
        /// type at the use site). Empty for non-generic function references.
        /// Consumed by the monomorphizer, which queues the corresponding
        /// instantiation and rewrites `name` to the mangled form.
        type_args: Vec<TypeId>,
        /// The function declaration referenced, as [`FunctionRef::template`].
        template: Option<Box<TemplateId>>,
    },
    /// Read a global variable
    GlobalVarGet {
        module_source: ModuleSource,
        name: String,
    },
    /// Write to a global variable
    GlobalVarSet {
        module_source: ModuleSource,
        name: String,
        value: Box<TirExpr>,
    },

    Binary {
        left: Box<TirExpr>,
        op: TirBinaryOp,
        right: Box<TirExpr>,
    },
    Unary {
        op: TirUnaryOp,
        expr: Box<TirExpr>,
    },
    Assign {
        target: Box<TirExpr>,
        value: Box<TirExpr>,
    },
    /// `expr` converted to `target_type`: a value of its own, made from the
    /// operand's.
    Convert {
        expr: Box<TirExpr>,
        target_type: TypeId,
    },
    /// `expr` read as the node's type, which shares its representation
    /// ([`TypeTable::reinterprets`]). A reinterpretation of a place is that
    /// place.
    Reinterpret {
        expr: Box<TirExpr>,
    },
    /// The affine value of the place `expr` names, moved out of it: the place
    /// is empty afterwards (WEP: Affine Types). [`crate::tir_ownership`] marks
    /// the places a body takes, reify the bindings of its own it reads once,
    /// and synthesis those it moves itself. Drop elaboration takes ownership
    /// here and nowhere else, then removes the node.
    Move {
        expr: Box<TirExpr>,
    },

    /// Every call: free function (`foo(args)`), static method
    /// (`Type::method(args)`), and instance method (`recv.method(args)`), which
    /// all map to the same `WirInstr::Call` and share identical semantics.
    Call {
        /// Boxed: unboxed, it dominates the enum by ~290 bytes (clippy's
        /// `large_enum_variant`).
        func: Box<FunctionRef>,
        /// Explicit type arguments for generic functions: `identity::<i32>(x)`
        type_args: Vec<TypeId>,
        /// Arguments in the callee's parameter order, `args[i]` for
        /// `params[i]` in every call shape. Only `TirExprKind::method_call`
        /// builds one with a receiver, so a trait-qualified (UFCS) call's
        /// already reference-typed first argument needs none of the treatment a
        /// receiver gets, notably `lower`'s never-value-copy-a-receiver rule.
        args: CallArgs<CallArg>,
    },
    /// Raw Component Model call to a lowered WASI import or a canonical built-in.
    ///
    /// Used inside synthesized CM binding functions to call the flat-ABI function
    /// directly, bypassing the normal effect call mechanism. Args are already lowered
    /// to flat CM types (i32, i64, f32, f64).
    CmRawCall {
        /// Which function this calls, by identity rather than by rendered name.
        target: Box<CmCallTarget>,
        /// Flat ABI arguments (already lowered to core Wasm types)
        args: Vec<TirExpr>,
    },

    FieldAccess {
        expr: Box<TirExpr>,
        field_index: u32,
    },
    Index {
        expr: Box<TirExpr>,
        index: Box<TirExpr>,
    },

    Block(TirBlock),
    If {
        condition: Box<TirExpr>,
        then_branch: TirBlock,
        else_branch: Option<Box<TirBlock>>,
    },
    Match {
        expr: Box<TirExpr>,
        arms: Vec<TirMatchArm>,
    },

    StructLiteral {
        struct_type: TypeId,
        struct_name: String,
        fields: Vec<TirStructField>,
    },
    TupleLiteral {
        elements: Vec<TirExpr>,
    },
    /// `Array<T>` of exactly `elements.len()` slots, the value a `[e0, e1, …]`
    /// literal denotes. Emitted by literal coercion, which then hands it to the
    /// target type's `From<Array<T>>` impl. Lowers to `ExprKind::ArrayLiteral`.
    ArrayLiteral {
        elements: Vec<TirExpr>,
    },

    /// Spread a tuple expression into an enclosing `TupleLiteral`.
    /// Created by the elaborator for `[..expr]` syntax. Expanded by monomorphization
    /// into individual `FieldAccess` elements once the concrete tuple arity is known.
    TupleSpread {
        expr: Box<TirExpr>,
    },

    /// Transpose a tuple-of-tuples: `[a, b].zip()` → `[[a.0, b.0], [a.1, b.1], ...]`.
    /// Created by the elaborator for the `.zip()` pseudo-method on tuples.
    /// Expanded during monomorphization once concrete tuple arities are known.
    TupleZip {
        expr: Box<TirExpr>,
    },

    /// `expr.len()` on a tuple: `expr` borrowed and evaluated, then the tuple's
    /// arity. Lowering reads the arity, which a `..T` pack's is not until
    /// monomorphization.
    TupleLen {
        expr: Box<TirExpr>,
    },

    /// Type pack expansion: `[..T::method()]` inside a `TupleLiteral`.
    /// Expands at monomorphization to one call per concrete type in the pack:
    /// `[T_0::method(), T_1::method(), ...]`.
    TypePackExpansion {
        /// What each step evaluates, `T` in it the element `walk` binds.
        call_expr: Box<TirExpr>,
        /// The pack walked.
        pack_type_id: TypeId,
        /// See [`PackStep::Walk`].
        walk: u32,
    },

    /// Deferred `[for let v of tuple { expr }]` over a pack-typed tuple.
    ///
    /// The body is resolved once with the binding typed as the pack element;
    /// the monomorphizer unrolls it into a tuple literal once the pack is
    /// concrete. See `docs/wep-2026-03-14-variadic-type-parameters.md`.
    VariadicTupleComprehension {
        /// The source tuple (type contains `TypePack` before substitution)
        iterable: Box<TirExpr>,
        /// The element binding's name and local slot
        binding_name: String,
        binding_local: u32,
        /// Sub-bindings of a destructured binding (`[i, v]`), as
        /// field reads off the binding local
        destructure: Vec<TirStmt>,
        /// The per-element expression
        body: Box<TirExpr>,
        /// Unique ID for generating labels
        unique_id: u32,
        /// Whether the binding is the `[index, value]` pair of `.enumerate()`
        is_enumerate: bool,
        /// The `walk` of the `PackElement` the binding holds
        walk: u32,
    },

    /// Access to a captured variable inside a closure body
    Capture {
        /// Index into the closure's captures array
        index: u32,
        /// Variable name (for debugging)
        name: String,
    },

    Closure {
        /// The parameter slots, `0..params.len()` in the closure's local-index
        /// namespace.
        params: Vec<TirLocal>,
        body: Box<TirExpr>,
        captures: Vec<TirCapture>,
        /// Optional functor ID assigned during lowering.
        /// Used by monomorphize phase to look up the corresponding `ClosureFunctor`.
        functor_id: Option<u32>,
        /// Closure-scope address-taken locals, captured from the
        /// closure's resolution `FunctionContext`. The boxing pass uses
        /// this when descending into the closure body — the body's
        /// `Local { index: N }` references closure locals, not the
        /// parent function's, so the parent's set would mis-box. Empty
        /// for synthesised closures (e.g. effect-handler dispatch),
        /// which never take addresses.
        address_taken_locals: Box<hashmap::IndexSet<u32>>,
        /// Body-level let-bindings inside the closure, in declaration order,
        /// occupying `params.len()..` in its local-index namespace (the params
        /// themselves live in `params`). Captured at resolve time so pattern
        /// lowering can seed a closure-scoped allocator without re-walking the
        /// body. Empty for the synthetic closures `synthesis/` creates.
        body_locals: Vec<TirLocal>,
    },

    /// Indirect call through a callable value (closure or funcref)
    IndirectCall {
        /// The callee expression (closure struct or funcref)
        callee: Box<TirExpr>,
        /// Arguments to pass to the callee
        args: Vec<TirExpr>,
    },

    /// Custom variant construction: `Shape::Circle(5.0)` or `MyVariant::Unit`
    VariantConstruct {
        /// The variant type (e.g., `ResolvedType::Variant` { name: "Shape", ... })
        variant_type: TypeId,
        /// The case index (0-based position in variant declaration)
        case_index: u32,
        /// The case name (for debugging/error messages)
        case_name: String,
        /// Payload value (None for unit variants constructed without explicit payload)
        payload: Option<Box<TirExpr>>,
    },

    /// Enum construction: `Color::Red`
    /// Enums have no payload, just a discriminant value.
    EnumConstruct {
        /// The enum type (e.g., `ResolvedType::Enum` { name: "Color", ... })
        enum_type: TypeId,
        /// The case index (0-based position in enum declaration)
        case_index: u32,
        /// The case name (for debugging/error messages)
        case_name: String,
    },

    /// Labeled block expression: `label: { ... }` that produces a value
    /// The value must be returned via `break label: expr;`
    LabeledBlock {
        label: String,
        block: TirBlock,
        /// The type of value this block produces (from break expressions)
        result_type: TypeId,
    },

    /// Get the discriminant (tag) of a variant value.
    /// Generated from match expressions on variants.
    /// Result type is i32.
    VariantTag {
        expr: Box<TirExpr>,
    },

    /// Test if a variant value is of a specific case.
    /// Generated from if-let patterns on custom variants.
    /// For unit variants: checks discriminator == `case_index`
    /// For payload variants: uses ref.test on the case type
    /// Result type is bool.
    VariantTest {
        expr: Box<TirExpr>,
        /// The case index to test for
        case_index: u32,
        /// The case name (for error messages)
        case_name: String,
    },

    /// Extract the payload from a variant value at a specific case index.
    /// Generated from match expressions on variants.
    VariantPayload {
        expr: Box<TirExpr>,
        /// The case index to extract payload from
        case_index: u32,
        /// The payload type for this case
        payload_type: TypeId,
    },

    /// A call argument converted to the `&ListView<T>` parameter it meets
    /// (the node's type) from a `ListArg<T>`. The synthesis phase
    /// (pre-monomorphize) expands it to `&ListArg::lowered(&value)`.
    ListViewOf {
        value: Box<TirExpr>,
        /// The type whose impl answers: `value`'s own, or for a `&mut` value
        /// the `&` it passes for.
        answering: TypeId,
    },

    /// A value whose type holds an `Option<!>` where the node's type holds an
    /// `Option<T>`, `Option<!>` being a value of every `Option<T>`. Once
    /// monomorphization makes both concrete, `synthesis::widen` rebuilds it
    /// as the node's type.
    Widen {
        value: Box<TirExpr>,
    },

    /// Effect handler installation: `with E1 => h1, ... do { body }`.
    /// See `docs/wep-2026-04-11-effect-handler.md`.
    ///
    /// Each binding installs a handler for one effect for the duration of `body`.
    /// The block evaluates to `body`'s value; in MVP `result_type` is always Unit
    /// because do-block bodies are statement blocks, not expression blocks.
    WithHandler {
        bindings: Vec<TirHandlerBinding>,
        body: TirBlock,
        result_type: TypeId,
    },

    /// The dispatch record installed in `slot` of the context at this point of
    /// the program, `None` where the slot is empty. `synthesis::handler_context`
    /// turns it into a field read.
    ContextSlot {
        slot: u32,
    },

    /// `body` run under the current context with `installs` replaced, whose
    /// value is `body`'s. No jump leaves `body`.
    /// `synthesis::handler_context` turns it into a new context and `body`.
    WithContext {
        installs: Vec<ContextInstall>,
        body: TirBlock,
    },
}

/// What a [`TirExprKind::WithContext`] puts in one slot. The context around the
/// node is the current one of `record`.
#[derive(Debug, Clone)]
pub struct ContextInstall {
    pub slot: u32,
    /// An `Option<&$Dispatch_E>`, as the slot holds it. Runs nothing a program
    /// can observe, so a slot nothing reads leaves it out.
    pub record: TirExpr,
}

/// One `Effect => handler` binding inside a `with ... do` block.
#[derive(Debug, Clone)]
pub struct TirHandlerBinding {
    /// The effect (or resource) being handled. The bundled `with &mut h do`
    /// form is expanded to one binding per implemented effect.
    pub effect: DeclaredHead,
    /// Concrete `TypeId`s of the trait / resource type arguments at this
    /// installation site (e.g. `[u8]` for `with Stream<u8> => &mut s do`,
    /// or as derived from the impl block in a bundled `with &mut s do`
    /// where `MockCM` implements `Stream<u8>`). Empty for non-generic
    /// effects / resources. The dispatch synthesis projects this together
    /// with `effect` into the `InstantiationKey` it uses to look up the
    /// per-monomorphisation dispatch infrastructure.
    pub trait_type_args: Vec<TypeId>,
    /// Handler value expression (e.g., `&mut mock`).
    pub handler: TirExpr,
    /// The concrete struct type (after deref) implementing the effect.
    /// Used by codegen to pick the correct `impl E for T` methods.
    pub handler_type: TypeId,
    /// The `impl` block the order selected for `handler_type`, a blanket's
    /// included. `None` only where the binding was diagnosed.
    pub impl_def: Option<DefId>,
    pub span: Span,
    /// `Some(id)` marks a binding from a bundled `with &mut h do` expansion; all
    /// bindings from one clause share the id, so dispatch synthesis can allocate
    /// a single `$h_<bundle>` local that every per-effect closure captures —
    /// the handler is evaluated once and one effect's mutations are seen by the
    /// rest. `None` for an explicit `Effect => handler`. Unique per `WithHandler`.
    pub bundle_group: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TirBinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// Whether two values differ bit for bit: a reference by identity, a number
    /// by its bits, so `-0.0` differs from `0.0`. Lowering mints it; no source
    /// operator spells it.
    NotIdentical,
}

impl TirBinaryOp {
    /// Whether this is `&&` or `||`, whose right operand may not run.
    #[must_use]
    pub fn is_short_circuit(self) -> bool {
        matches!(self, Self::And | Self::Or)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TirUnaryOp {
    Neg,
    Not,
    BitNot,
    Ref,
    MutRef,
    Deref,
}

#[derive(Debug, Clone)]
pub struct TirMatchArm {
    pub pattern: TirPattern,
    /// The condition after `&&`. Where it fails control goes on to the arms
    /// after this one, which see what it moved and wrote.
    pub guard: Option<TirExpr>,
    pub body: TirExpr,
    pub span: Span,
    /// Whether entering the arm consumes the scrutinee. Without a written
    /// `move`, two arms do not: a `matches`'s, and the one a refutable `let`
    /// takes where its pattern fails, which leaves the scrutinee to its owner
    /// (WEP: Affine Types).
    pub consumes: bool,
}

#[derive(Debug, Clone)]
pub enum TirPattern {
    Wildcard,
    Binding {
        name: String,
        local_index: u32,
        type_id: TypeId,
    },
    Literal(TirLiteralPattern),
    Tuple(Vec<TirPattern>, /* has_rest */ bool),
    Variant {
        enum_type: TypeId,
        variant_name: String,
        /// Which case of `enum_type` this matches. Resolved where the pattern is
        /// elaborated, so no consumer re-derives it from `variant_name`.
        case_index: u32,
        bindings: Vec<TirPattern>,
        /// Payload type for the matched variant case (unit for no-payload cases)
        payload_type: TypeId,
        span: Span,
    },
    /// Enum case pattern (enums are simple i32 discriminants with no payload)
    Enum {
        enum_type: TypeId,
        case_name: String,
        case_index: u32,
    },
    /// Struct destructuring pattern: `{ x, y }` or `Point { x, y }`
    Struct {
        struct_type: TypeId,
        fields: Vec<TirStructPatternField>,
        has_rest: bool,
        span: Span,
    },
    /// Or pattern: matches if any alternative matches
    Or(Vec<TirPattern>),
    /// Constant value pattern: compares scrutinee against a constant expression
    /// (immutable global variable or associated constant like `i32::MAX`)
    ConstantValue {
        expr: Box<TirExpr>,
    },
    /// Range pattern: `0..<10` or `'a'..='z'`
    Range {
        start: i128,
        end: i128,
        inclusive: bool,
        is_unsigned: bool,
    },
    /// Holds the scrutinee in `local_index` at `type_id`, matching where `test` on
    /// it holds: a host type check, a constant's `Eq`, or a range compared by
    /// its bounds. `name` is what it binds.
    Narrow {
        name: Option<String>,
        local_index: u32,
        type_id: TypeId,
        test: Box<TirExpr>,
        /// The pattern as written, which a closure's source text shows in
        /// place of the test the compiler built.
        shown: String,
    },
    /// A literal or range pattern on a scrutinee whose type is still a type
    /// parameter. What it names depends on the instance, so monomorphization
    /// settles `scrutinee_type` and `instance_patterns` judges and lowers it.
    PerInstance {
        pattern: Box<InstancePattern>,
        scrutinee_type: TypeId,
        span: Span,
    },
}

/// What a [`TirPattern::PerInstance`] matches.
#[derive(Debug, Clone)]
pub enum InstancePattern {
    Literal(PatternLiteral),
    /// The one float a decimal literal or a float type's limit names.
    Float(FloatBound),
    /// Integer, `char` or float, as the scrutinee's type decides.
    Range {
        start: RangeBound,
        end: RangeBound,
        inclusive: bool,
    },
}

/// What a range-pattern bound names: an integer or `char` literal, which a
/// float reads by value, or a float, whose value turns on the float type that
/// reads it.
#[derive(Debug, Clone)]
pub enum RangeBound {
    Discrete(PatternLiteral),
    Float(FloatBound),
}

/// A float pattern or range bound, before a float type rounds it.
#[derive(Debug, Clone)]
pub struct FloatBound {
    /// What the bound is written as.
    pub kind: FloatBoundKind,
    /// How a diagnostic writes it: `-1.5`, `f64::INFINITY`.
    pub shown: String,
}

/// A float pattern or range bound as written: a literal or a float type's
/// limit.
#[derive(Debug, Clone)]
pub enum FloatBoundKind {
    /// The unsigned literal `digits`, negated where `negated`.
    Literal { digits: String, negated: bool },
    /// The limit `name` of the float type `owner`, as `f64::INFINITY`.
    Limit { owner: PrimitiveType, name: String },
}

/// The value a literal pattern or range bound names, before a scrutinee type
/// reads it.
#[derive(Debug, Clone)]
pub enum PatternLiteral {
    /// `shown` is how a diagnostic writes it: `-5`, `b'a'`, `i32::MAX`. A
    /// limit such as `i32::MAX` keeps its `owner` type; a literal has none and
    /// takes the scrutinee's.
    Int {
        magnitude: u128,
        negated: bool,
        owner: Option<PrimitiveType>,
        shown: String,
    },
    Char(char),
    Bool(bool),
}

impl PatternLiteral {
    /// The 128 bits a range bound compares by. An unsigned scrutinee reads
    /// them as a `u128`.
    pub fn bits(&self) -> i128 {
        match self {
            PatternLiteral::Int {
                magnitude, negated, ..
            } => {
                let bits = magnitude.cast_signed();
                if *negated { bits.wrapping_neg() } else { bits }
            }
            PatternLiteral::Char(c) => i128::from(u32::from(*c)),
            PatternLiteral::Bool(_) => unreachable!("a range bound is never a `bool`"),
        }
    }

    /// This literal as a pattern on a scrutinee, unsigned where `is_unsigned`.
    pub fn to_tir(&self, is_unsigned: bool) -> TirLiteralPattern {
        match self {
            PatternLiteral::Int { .. } if is_unsigned => {
                TirLiteralPattern::U128(self.bits().cast_unsigned())
            }
            PatternLiteral::Int { .. } => TirLiteralPattern::I128(self.bits()),
            PatternLiteral::Char(c) => TirLiteralPattern::Char(*c),
            PatternLiteral::Bool(b) => TirLiteralPattern::Bool(*b),
        }
    }
}

impl TirPattern {
    /// Whether this pattern may fail to match a value of its type.
    pub fn is_refutable(&self) -> bool {
        match self {
            TirPattern::Wildcard | TirPattern::Binding { .. } => false,
            TirPattern::Literal(_)
            | TirPattern::Variant { .. }
            | TirPattern::Enum { .. }
            | TirPattern::ConstantValue { .. }
            | TirPattern::Narrow { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. }
            | TirPattern::Or(_) => true,
            TirPattern::Tuple(elements, _) => elements.iter().any(Self::is_refutable),
            TirPattern::Struct { fields, .. } => fields.iter().any(|f| f.pattern.is_refutable()),
        }
    }

    /// The local this pattern itself declares, with its type: a binding's, or
    /// the one a narrowing holds the scrutinee in. Sub-patterns are not asked.
    pub fn declared_local(&self) -> Option<(u32, TypeId)> {
        match self {
            TirPattern::Binding {
                local_index,
                type_id,
                ..
            }
            | TirPattern::Narrow {
                local_index,
                type_id,
                ..
            } => Some((*local_index, *type_id)),
            TirPattern::Wildcard
            | TirPattern::Literal(_)
            | TirPattern::Tuple(..)
            | TirPattern::Variant { .. }
            | TirPattern::Enum { .. }
            | TirPattern::Struct { .. }
            | TirPattern::Or(_)
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. } => None,
        }
    }

    /// The index of the local [`Self::declared_local`] names, to renumber it.
    pub fn declared_local_index_mut(&mut self) -> Option<&mut u32> {
        match self {
            TirPattern::Binding { local_index, .. } | TirPattern::Narrow { local_index, .. } => {
                Some(local_index)
            }
            TirPattern::Wildcard
            | TirPattern::Literal(_)
            | TirPattern::Tuple(..)
            | TirPattern::Variant { .. }
            | TirPattern::Enum { .. }
            | TirPattern::Struct { .. }
            | TirPattern::Or(_)
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TirStructPatternField {
    pub field_index: u32,
    pub pattern: TirPattern,
}

#[derive(Debug, Clone)]
pub enum TirLiteralPattern {
    /// Signed integer literal (covers i8, i16, i32, i64, i128)
    I128(i128),
    /// Unsigned integer literal (covers u8, u16, u32, u64, u128)
    U128(u128),
    Bool(bool),
    Char(char),
    String(String),
    Null,
}

#[derive(Debug, Clone)]
pub struct TirStructField {
    pub value: TirExpr,
    pub field_index: u32,
}

/// Where the frame constructing a closure finds a captured binding: a local it
/// owns, or a slot of its own environment when it is a closure itself. See
/// [WEP: Closure Implementation Internals](../../docs/wep-2026-01-25-closure-implementation-internals.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// A local of the constructing frame.
    Local(u32),
    /// The constructing frame's own capture slot.
    Capture(u32),
}

impl CaptureSource {
    /// The constructing frame's local index, or `None` when the binding is
    /// reached through that frame's own environment.
    pub fn local(self) -> Option<u32> {
        match self {
            Self::Local(index) => Some(index),
            Self::Capture(_) => None,
        }
    }

    /// Apply `f` to a local index, leaving a capture slot alone.
    pub fn map_local(self, f: impl FnOnce(u32) -> u32) -> Self {
        match self {
            Self::Local(index) => Self::Local(f(index)),
            Self::Capture(_) => self,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TirCapture {
    pub name: String,
    pub source: CaptureSource,
    pub type_id: TypeId,
}

/// The constructing frame's locals `captures` reads, in order. A slot read off
/// that frame's own environment names no local of it, so it yields nothing here.
pub fn capture_source_locals(captures: &[TirCapture]) -> impl Iterator<Item = u32> + '_ {
    captures.iter().filter_map(|c| c.source.local())
}

/// The environment entry a `TirExprKind::Capture` names. A body only indexes the
/// environment of the closure it belongs to, so `slot` is always one of these.
pub fn capture_at(captures: &[TirCapture], slot: u32, span: Span) -> &TirCapture {
    let Some(capture) = captures.get(slot as usize) else {
        unreachable!(
            "at {}: slot {slot} is read, but this closure's environment has {}",
            span.location(),
            captures.len()
        )
    };
    capture
}

#[derive(Debug, Clone)]
pub struct TirBlock {
    pub stmts: Vec<TirStmt>,
    pub span: Span,
}

impl TirBlock {
    pub fn new(stmts: Vec<TirStmt>, span: Span) -> Self {
        Self { stmts, span }
    }

    pub fn empty(span: Span) -> Self {
        Self {
            stmts: Vec::new(),
            span,
        }
    }

    /// Whether one of the block's own statements is a call of `template`.
    pub fn calls(&self, template: &TemplateId) -> bool {
        self.stmts.iter().any(|stmt| {
            matches!(&stmt.kind,
                TirStmtKind::Expr(TirExpr { kind: TirExprKind::Call { func, .. }, .. })
                    if func.instantiates(template))
        })
    }

    /// The expression the block evaluates to, where its last statement is one.
    pub fn tail_expr(&self) -> Option<&TirExpr> {
        match &self.stmts.last()?.kind {
            TirStmtKind::Expr(expr) => Some(expr),
            _ => None,
        }
    }
}

/// The [`TirStmtKind::WalkLoop`] over `iterable`, a call of a walk. A block that
/// evaluates something ahead of the call holds the loop in the call's place, so
/// what it declares lasts as long as the loop.
pub fn walk_loop(mut iterable: TirExpr, lent: u32, body: Box<TirBlock>) -> TirStmtKind {
    if let TirExprKind::Block(block) = &mut iterable.kind {
        let last = block.stmts.last_mut().expect("the block has a value");
        let TirStmtKind::Expr(call) = &mut last.kind else {
            unreachable!("the block's value is a call of a walk")
        };
        last.kind = walk_loop(call.take(), lent, body);
        iterable.type_id = TypeTable::UNIT;
        return TirStmtKind::Expr(iterable);
    }
    TirStmtKind::WalkLoop {
        call: iterable,
        lent,
        body,
    }
}

/// `value` after `stmts`, as a block of `value`'s type, or `value` alone when
/// there are none.
pub fn hoist_block(value: TirExpr, mut stmts: Vec<TirStmt>) -> TirExpr {
    if stmts.is_empty() {
        return value;
    }
    let (span, type_id) = (value.span, value.type_id);
    stmts.push(TirStmt::new(TirStmtKind::Expr(value), span));
    TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        type_id,
        span,
    )
}

/// `target = value;`
pub fn assign_stmt(target: TirExpr, value: TirExpr, span: Span) -> TirStmt {
    TirStmt::new(
        TirStmtKind::Expr(TirExpr::new(
            TirExprKind::Assign {
                target: Box::new(target),
                value: Box::new(value),
            },
            TypeTable::UNIT,
            span,
        )),
        span,
    )
}

/// `receiver.zip()` as a tuple literal: one column per position, each reading
/// its cell out of every row. A `&`/`&mut` receiver transposes what it refers to.
pub fn transpose_tuple_expr(receiver: &TirExpr, span: Span, type_table: &mut TypeTable) -> TirExpr {
    assert!(
        matches!(receiver.kind, TirExprKind::Local { .. }),
        "every cell reads the receiver, so reify binds it before either expansion"
    );
    let tuple = type_table.peel_spelled_refs(receiver.type_id);
    let by_value = tuple == receiver.type_id;
    let transposed = type_table
        .transposed_tuple(tuple)
        .expect("method lookup admits `zip` only over rows that transpose");
    let rows: Vec<(TypeId, Vec<TypeId>)> = type_table
        .as_tuple(tuple)
        .expect("a transpose has rows")
        .into_iter()
        .map(|row| {
            let cells = type_table
                .as_tuple(row)
                .expect("a transposed row is a tuple");
            (row, cells)
        })
        .collect();
    let column_types = type_table
        .as_tuple(transposed)
        .expect("a transpose is a tuple");
    let columns: Vec<TirExpr> = column_types
        .into_iter()
        .enumerate()
        .map(|(col, column_type)| {
            let elements: Vec<TirExpr> = rows
                .iter()
                .enumerate()
                .map(|(row, (row_type, cells))| {
                    let row_access =
                        field_access(receiver.clone(), row as u32, *row_type, span, type_table);
                    let cell = field_access(row_access, col as u32, cells[col], span, type_table);
                    // A receiver held by value hands each cell on, once.
                    if by_value { cell.moved() } else { cell }
                })
                .collect();
            TirExpr::new(TirExprKind::TupleLiteral { elements }, column_type, span)
        })
        .collect();
    TirExpr::new(
        TirExprKind::TupleLiteral { elements: columns },
        transposed,
        span,
    )
}

/// Value-yielding type of a block: the last statement decides, except that a
/// two-branch `If` needs its branches to agree (or one to be `Never`)
/// and falls back to `Unit`, and a diverging `Return` / `Break` / `Continue`
/// yields `Never`. The elaborator enforces the agreement rule while typing the
/// surrounding expression, so a mismatch here is already reported.
pub fn block_result_type(tt: &TypeTable, block: &TirBlock) -> TypeId {
    block
        .stmts
        .last()
        .and_then(|s| match &s.kind {
            TirStmtKind::Expr(e) => Some(e.type_id),
            TirStmtKind::If {
                then_block,
                else_block: Some(else_block),
                ..
            } => agree_branch_types(
                tt,
                block_result_type(tt, then_block),
                block_result_type(tt, else_block),
            ),
            TirStmtKind::Return { .. } | TirStmtKind::Break { .. } | TirStmtKind::Continue => {
                Some(TypeTable::NEVER)
            }
            _ => None,
        })
        .unwrap_or(TypeTable::UNIT)
}

impl TirStmtKind {
    /// Where this is a loop, what it evaluates once, ahead of its first turn,
    /// and the block each turn runs. A bare jump in the first is one of the code
    /// around the loop.
    pub fn as_loop(&self) -> Option<(Option<&TirExpr>, &TirBlock)> {
        match self {
            Self::Loop { body } => Some((None, body)),
            Self::WalkLoop { call, body, .. } => Some((Some(call), body)),
            Self::VariadicForOf { iterable, body, .. } => Some((Some(iterable), body)),
            _ => None,
        }
    }

    /// [`Self::as_loop`], to rewrite.
    pub fn as_loop_mut(&mut self) -> Option<(Option<&mut TirExpr>, &mut TirBlock)> {
        match self {
            Self::Loop { body } => Some((None, body)),
            Self::WalkLoop { call, body, .. } => Some((Some(call), body)),
            Self::VariadicForOf { iterable, body, .. } => Some((Some(iterable), body)),
            _ => None,
        }
    }
}

/// The loops and labeled blocks a walk has entered since the region it
/// started at: a bare `break` / `continue` inside one of the loops, and a
/// `break L` inside `L`, stay in the region.
#[derive(Default)]
pub struct ExitScope {
    loops: u32,
    labels: Vec<String>,
}

impl ExitScope {
    /// Whether `kind` leaves the region: a `return`, or a jump past every loop
    /// and label the walk entered.
    pub fn exits(&self, kind: &TirStmtKind) -> bool {
        match kind {
            TirStmtKind::Return { .. } => true,
            TirStmtKind::Break {
                label: Some(label), ..
            } => !self.labels.contains(label),
            TirStmtKind::Break { label: None, .. } | TirStmtKind::Continue => self.loops == 0,
            TirStmtKind::Let { .. }
            | TirStmtKind::Expr(_)
            | TirStmtKind::Yield { .. }
            | TirStmtKind::TaskReturn { .. }
            | TirStmtKind::If { .. }
            | TirStmtKind::Loop { .. }
            | TirStmtKind::WalkLoop { .. }
            | TirStmtKind::LeaveWalk { .. }
            | TirStmtKind::LabeledBlock { .. }
            | TirStmtKind::LetDestructure { .. }
            | TirStmtKind::VariadicForOf { .. } => false,
        }
    }

    pub fn enter_loop(&mut self) {
        self.loops += 1;
    }

    pub fn leave_loop(&mut self) {
        self.loops -= 1;
    }

    pub fn enter_label(&mut self, label: &str) {
        self.labels.push(label.to_string());
    }

    pub fn leave_label(&mut self) {
        self.labels.pop();
    }
}

/// Combine the result types of two branches whose value nothing reads, which
/// the elaborator agrees no type for: equal types agree; a `Never` branch
/// defers to the other, which is how a statement is seen to diverge; two
/// `extends`-related resources agree on the ancestor; an outright mismatch
/// yields `None` so the caller falls back to `Unit`.
pub(crate) fn agree_branch_types(tt: &TypeTable, t: TypeId, e: TypeId) -> Option<TypeId> {
    if t == e {
        Some(t)
    } else if t == TypeTable::NEVER {
        Some(e)
    } else if e == TypeTable::NEVER {
        Some(t)
    } else {
        tt.resource_join(t, e)
    }
}

/// Whose storage a `let` binding holds, which decides whether it copies its
/// value and whether the value-copy analysis may hand that storage on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LetStorage {
    /// Its own: the value-copy analysis copies the value unless it proves the
    /// value owned.
    Planned,
    /// Its own, taken over from the value without a copy. The producer vouches
    /// that nothing reads that storage as another value afterwards.
    Taken,
    /// The value's, without a copy: the binding shares whatever storage the
    /// value names, and the value-copy analysis follows that share as it
    /// follows a planned binding's source.
    Aliased,
}

impl LetStorage {
    /// Whether the binding holds its value without copying it.
    pub fn skips_copy(self) -> bool {
        match self {
            LetStorage::Planned => false,
            LetStorage::Taken | LetStorage::Aliased => true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TirStmt {
    pub kind: TirStmtKind,
    pub span: Span,
    /// Which of the source's statements it is, deciding what it owns of the
    /// temporaries evaluated in it; `None` for one a desugaring adds, which
    /// owns none. A pass that replaces a statement carries it over.
    pub source: Option<SourceStmt>,
}

/// A statement of the source, as the owner of the temporaries evaluated in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceStmt {
    /// Owns them until it ends.
    Plain,
    /// A `let`, which owns them until it ends, but for the ones it keeps
    /// borrowed: those are its scope's.
    Let,
}

impl TirStmt {
    pub fn new(kind: TirStmtKind, span: Span) -> Self {
        Self {
            kind,
            span,
            source: None,
        }
    }

    #[must_use]
    pub fn of_source(self, source: SourceStmt) -> Self {
        Self {
            source: Some(source),
            ..self
        }
    }
}

#[derive(Debug, Clone)]
pub enum TirStmtKind {
    Let {
        name: String,
        local_index: u32,
        is_mut: bool,
        type_id: TypeId,
        /// `None` declares the local without a value, as `let x: T;` does:
        /// the statement writes nothing, so the slot holds `T`'s Wasm default
        /// on first entry and what it last held on a later one.
        value: Option<TirExpr>,
        /// Whose storage the binding holds.
        storage: LetStorage,
    },
    Expr(TirExpr),
    Return {
        value: Option<TirExpr>,
    },
    /// `yield &place;` — lends the place to the projection's caller, which
    /// runs the statements past it once its use of the place ends.
    /// Eliminated by [`crate::projection`] before lowering, and a walk's by
    /// [`crate::walk`].
    Yield {
        value: TirExpr,
        /// What a walk's caller runs where its loop leaves the walk here: the
        /// drops of the walk's own locals. Empty in a projection, whose caller
        /// always runs the statements past the `yield`.
        leave: Box<TirBlock>,
    },
    /// `for let v of walk(args) { body }`: `call`, whose arguments are evaluated
    /// once, then `body` with the local `lent` bound to each place it yields.
    /// Eliminated by [`crate::walk`], as is [`Self::LeaveWalk`].
    WalkLoop {
        call: TirExpr,
        lent: u32,
        body: Box<TirBlock>,
    },
    /// Stands ahead of a jump out of the [`Self::WalkLoop`] that binds `lent`,
    /// where the `leave` of the `yield` it is run from goes.
    LeaveWalk {
        lent: u32,
    },
    /// `task return expr;` — delivers the async task result without terminating the function.
    /// Eliminated by `synthesis::cm_binding` before lower/optimize phases.
    TaskReturn {
        value: TirExpr,
    },
    If {
        condition: TirExpr,
        then_block: TirBlock,
        else_block: Option<Box<TirBlock>>,
    },
    /// Canonical loop: `loop { ... }` - infinite loop exited via break
    Loop {
        body: TirBlock,
    },
    /// Break statement: `break;`, `break label;`, or `break label: expr;`
    Break {
        /// Optional label to break to (for labeled blocks)
        label: Option<String>,
        /// Optional value to return from the labeled block
        value: Option<TirExpr>,
    },
    Continue,
    /// Labeled block: `LABEL: { ... }` - creates a new scope with local bindings
    LabeledBlock {
        label: String,
        block: TirBlock,
    },
    /// Tuple destructuring let statement: `let [a, b] = tuple_expr;`
    LetDestructure {
        /// The pattern to bind (e.g., [a, b, c] or [x, [y, z]])
        pattern: Box<TirPattern>,
        /// The value expression (must be a tuple)
        value: TirExpr,
    },
    /// Deferred tuple for-of expansion for variadic type packs.
    ///
    /// Created when `for let v of iterable` where `iterable` has a tuple type containing
    /// `TypePack` elements. The monomorphizer expands this after type substitution resolves
    /// the `TypePack` to a concrete tuple.
    VariadicForOf {
        /// The tuple iterable expression (type contains `TypePack` before substitution)
        iterable: Box<TirExpr>,
        /// The loop variable name
        binding_name: String,
        /// Local index for the loop variable
        binding_local: u32,
        /// Whether the binding is mutable
        is_mut: bool,
        /// The body to execute for each element (resolved with TypePack-typed binding)
        body: TirBlock,
        /// How many statements `body` leads with that bind a part each of a
        /// destructured element.
        destructured: usize,
        /// Unique ID for generating labels
        unique_id: u32,
        /// When the iterable is `&[..T]` (a reference to a variadic tuple),
        /// each element is bound by reference (`&T_k`), matching the
        /// `for v of &list` refiter semantics. The binding is resolved with
        /// type `&TypePack`; expansion wraps each element field in `&`.
        by_ref: bool,
        /// When the iterable is `tuple.enumerate()`, the binding is the pair
        /// `[i32, T_k]`; expansion pairs each element with its index literal.
        is_enumerate: bool,
        /// The `walk` of the `PackElement` the binding holds
        walk: u32,
        /// Whether the element is affine, so each unrolled binding moves its
        /// field out of the tuple. Only reify knows the body's `affine`
        /// parameters.
        moves: bool,
    },
}

/// A type parameter taking a slot, which an instance takes one argument for.
/// An effect parameter and one written `<F: fn(...)>` take none, so the TIR
/// carries neither.
#[derive(Debug, Clone)]
pub struct TirTypeParam {
    pub name: String,
    /// Whether this is a type pack parameter (`..T`)
    pub is_pack: bool,
    pub bounds: Vec<String>,
    /// Default type if specified (e.g., `Effects = []`)
    pub default: Option<TypeId>,
    pub id: TypeParamId,
    /// Whether a blanket impl's bound projects it (`..F` in
    /// `impl<T: ReflectStruct<FieldTypes = [..F]>, ..F>`). The instance key
    /// carries the projection's answer at the parameter's own slot, a pack
    /// as one tuple (`blanket_impl_args`).
    pub projected: bool,
}

/// What a use site knows about the associated types projected from a slot,
/// beyond the type filling it: slot index → the answers it gives.
///
/// The companion of the slot substitution in
/// [`TypeTable::substitute_type_params_with`]. A declaration resolves
/// `Self::Item` in its own frame, where it can only be a projection; what it
/// stands for is written at the use site (`I: IntoIterator<Item = u8>`).
pub type SlotProjections = IndexMap<TypeParamId, Vec<ProjectionAnswer>>;

/// What a use site says one projection off a slot is.
#[derive(Debug, Clone)]
pub struct ProjectionAnswer {
    /// The trait declaring the associated type.
    pub owning_trait: DefId,
    /// The arguments the trait is reached at, where the bound answering wrote
    /// them: `H: Holder<i32, Out = A> + Holder<String, Out = B>` answers
    /// `Out` twice. `None` answers it at any.
    pub trait_args: Option<Vec<TypeId>>,
    /// The associated type's name.
    pub assoc_name: String,
    /// What it is at the use site.
    pub answer: TypeId,
}

impl ProjectionAnswer {
    /// `<_ as owning_trait>::assoc_name` is `answer`, at whatever arguments.
    #[must_use]
    pub fn at_any(owning_trait: DefId, assoc_name: String, answer: TypeId) -> Self {
        Self {
            owning_trait,
            trait_args: None,
            assoc_name,
            answer,
        }
    }

    /// Whether this answers the projection reached at `trait_args`.
    #[must_use]
    pub fn answers_at(&self, trait_args: &[TypeId]) -> bool {
        self.trait_args
            .as_deref()
            .is_none_or(|own| own == trait_args)
    }
}

/// Effect parameters and variables, and the row each stands for.
pub type EffectRows = IndexMap<RowVar, Vec<EffectRef>>;

/// A function value with row `from` moved into a slot whose function type has
/// row `into`: what the value performs must be what the slot admits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowFlow {
    pub from: Vec<EffectRef>,
    pub into: Vec<EffectRef>,
    pub span: Span,
    /// The source path of the module the move is written in.
    pub module: String,
}

/// The expression whose elaboration read an effect variable's early solution,
/// closing the row at it: a flow may no longer widen it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowClosing {
    pub span: Span,
    /// The source path of the module the expression is written in.
    pub module: String,
}

/// `effects` with each variable `rows` solves replaced by its solution, and each
/// variable in that solution in turn, each effect once. `read` sees every
/// variable looked up; one with no solution stays as it is.
pub fn solve_row(
    effects: &[EffectRef],
    rows: &EffectRows,
    read: &mut impl FnMut(RowVar),
) -> Vec<EffectRef> {
    fn expand(
        effects: &[EffectRef],
        rows: &EffectRows,
        read: &mut impl FnMut(RowVar),
        expanded: &mut IndexSet<RowVar>,
        out: &mut Vec<EffectRef>,
    ) {
        for effect in effects {
            if let Some(var) = effect.as_var() {
                read(var);
                if let Some(solution) = rows.get(&var) {
                    if expanded.insert(var) {
                        expand(solution, rows, read, expanded, out);
                    }
                    continue;
                }
            }
            if !out.contains(effect) {
                out.push(effect.clone());
            }
        }
    }
    let mut out = Vec::new();
    expand(effects, rows, read, &mut IndexSet::default(), &mut out);
    out
}

/// Impl block `owner`'s slots filled by `args`, one per slot in slot order:
/// the inverse of [`impl_args_in_slot_order`].
#[must_use]
pub fn slots_from_impl_args(owner: DefId, args: &[TypeId]) -> TypeArgMap {
    (0..)
        .zip(args)
        .map(|(index, &ty)| (TypeParamId { owner, index }, ty))
        .collect()
}

/// What fills each of impl block `owner`'s first `count` slots, in slot order:
/// `slots` at a parameter's, else the receiver's argument at a position the
/// target writes concretely. `None` where a slot is unfilled, which no
/// instance can key on.
#[must_use]
pub fn impl_args_in_slot_order(
    owner: DefId,
    count: u32,
    slots: &TypeArgMap,
    receiver_args: &[TypeId],
) -> Option<Vec<TypeId>> {
    (0..count)
        .map(|index| {
            slots
                .get(&TypeParamId { owner, index })
                .or_else(|| receiver_args.get(index as usize))
                .copied()
        })
        .collect()
}

/// One past the highest impl-param *index*, not the count. A concrete type in a
/// receiver slot (`String` in `impl<V> ... for TreeMap<String, V>`) is not a
/// param, so a later param keeps a sparse index the count would undershoot.
#[must_use]
pub fn impl_slot_end(impl_type_params: &[TirTypeParam]) -> u32 {
    impl_type_params
        .iter()
        .map(|p| p.id.index + 1)
        .max()
        .unwrap_or(0)
}

/// Information about monomorphization origin for instantiated items
#[derive(Debug, Clone)]
pub struct MonomorphInfo {
    /// Original generic name: `"Box"` for `"Box<i32>"`, or
    /// `"BTreeNode<K,V>::insert"` for methods.
    pub generic_name: String,
    /// Impl-level type arguments (from the struct/type, e.g. `[i32]` for `List<i32>`)
    pub impl_type_args: Vec<TypeId>,
    /// Method-level type arguments (from the method's own generics, e.g. `[String]` for `.transform::<String>()`)
    pub method_type_args: Vec<TypeId>,
}

/// A generic function template's identity: what a call selected, and what the
/// monomorphizer instantiates, with no name in between.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TemplateId {
    /// A written declaration, and the impl block its body was emitted into —
    /// a trait's default body is emitted once per impl.
    Declared { def: DefId, block: Option<DefId> },
    /// The `unchecked` twin of the `Declared` template with these fields,
    /// which a call marked `vouched` reaches.
    Unchecked { def: DefId, block: Option<DefId> },
    /// A body synthesis minted, which declares nothing: the name it gave it in
    /// its module.
    Synthesized { module: ModuleSource, name: String },
    /// An interface's operation. A call of one instantiates no body: dispatch
    /// routes it to a handler.
    Operation { def: DefId },
    /// The holder of the default `of` declares at `index`.
    Default { of: DefId, index: u32 },
}

impl TemplateId {
    /// The declaration `def` as emitted into the impl block `block`.
    pub fn in_block(def: DefId, block: DefId) -> Self {
        Self::Declared {
            def,
            block: Some(block),
        }
    }

    /// The impl block a written declaration's body is emitted into, its
    /// `unchecked` twin's included.
    pub fn block(&self) -> Option<DefId> {
        match self {
            Self::Declared { block, .. } | Self::Unchecked { block, .. } => *block,
            Self::Synthesized { .. } | Self::Operation { .. } | Self::Default { .. } => None,
        }
    }

    /// The written declaration whose body answers, its `unchecked` twin's
    /// included; `None` for a synthesized body, an operation and a default's
    /// holder.
    pub fn def(&self) -> Option<DefId> {
        match self {
            Self::Declared { def, .. } | Self::Unchecked { def, .. } => Some(*def),
            Self::Synthesized { .. } | Self::Operation { .. } | Self::Default { .. } => None,
        }
    }

    /// The operation a call of an interface reaches.
    pub fn operation(&self) -> Option<DefId> {
        match self {
            Self::Operation { def } => Some(*def),
            Self::Declared { .. }
            | Self::Unchecked { .. }
            | Self::Synthesized { .. }
            | Self::Default { .. } => None,
        }
    }

    /// The module the body is emitted into: its block's where it has one.
    pub fn home(&self, defs: &DefTable) -> ModuleSource {
        match self {
            Self::Declared { def, block } | Self::Unchecked { def, block } => {
                defs.module(block.unwrap_or(*def)).clone()
            }
            Self::Synthesized { module, .. } => module.clone(),
            Self::Default { of, .. } => defs.module(*of).clone(),
            Self::Operation { .. } => panic!("an operation emits no body: {self:?}"),
        }
    }

    /// The template of this one's `unchecked` twin.
    pub fn unchecked_twin(&self) -> Self {
        match self {
            Self::Declared { def, block } => Self::Unchecked {
                def: *def,
                block: *block,
            },
            Self::Unchecked { .. }
            | Self::Synthesized { .. }
            | Self::Operation { .. }
            | Self::Default { .. } => {
                panic!("only a declaration has an unchecked twin: {self:?}")
            }
        }
    }

    /// The declaration whose `unchecked` twin this one is, if it is one.
    pub fn checked(&self) -> Option<Self> {
        match self {
            Self::Unchecked { def, block } => Some(Self::Declared {
                def: *def,
                block: *block,
            }),
            Self::Declared { .. }
            | Self::Synthesized { .. }
            | Self::Operation { .. }
            | Self::Default { .. } => None,
        }
    }

    /// The template a call of `info` reaches, given that its method answers
    /// with this one: the `unchecked` twin where the call is marked.
    pub fn called_by(self, info: &LocalMethodName) -> Self {
        if info.is_unchecked() {
            self.unchecked_twin()
        } else {
            self
        }
    }

    /// The body derivation mints in `module` for the trait method `info`,
    /// named by its receiver's head alone.
    pub fn derived(module: ModuleSource, info: &LocalMethodName) -> Self {
        Self::Synthesized {
            module,
            name: LocalMethodName::new(
                info.fq_base_struct_name(),
                info.trait_name.clone(),
                info.method_name.clone(),
            )
            .to_mangled_name(),
        }
    }
}

/// The value a method call's receiver argument delivers, past the auto-`&` /
/// `&mut` the elaborator takes of it. Every question about the receiver is about
/// this value; the reference is only how the callee reaches it.
#[must_use]
pub fn receiver_value(receiver: &TirExpr) -> &TirExpr {
    match &receiver.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: value,
        } => value,
        _ => receiver,
    }
}

/// A `#[param]` compile-time parameter declared on a `global`.
///
/// Carried from the body walk (which validates the attribute shape) to the
/// param-resolution pass (which resolves an override and rewrites the
/// initializer). See `wep-2026-04-26-compile-time-params.md`.
#[derive(Debug, Clone)]
pub struct ParamSpec {
    /// Parameter name matched against `-D NAME=value`. Defaults to the
    /// global's identifier; overridden by `#[param(name = "...")]`.
    pub name: String,
    /// Environment variable read at compile time, from
    /// `#[param(from_env = "...")]`. Independent of `name`.
    pub from_env: Option<String>,
}

/// How a global's storage gets its value.
///
/// One choice rather than a flag beside an initializer field, so a placeholder
/// can never be read as the declared value — it is a plausible constant, and
/// mistaking it folds every read of `global A: i32 = 1 + 2` to zero.
///
/// See [Global Variables](../../docs/wep-2026-01-27-global-variables.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalInit<E> {
    /// The storage holds the declared value, as a constant expression.
    Direct(E),
    /// The storage starts at this placeholder; the module's initialization
    /// function assigns the declared value before anything else runs.
    Deferred(E),
}

impl<E> GlobalInit<E> {
    /// What the storage is initialized with: the declared value, or the
    /// placeholder standing in for it.
    pub fn slot_expr(&self) -> &E {
        match self {
            Self::Direct(e) | Self::Deferred(e) => e,
        }
    }

    pub fn slot_expr_mut(&mut self) -> &mut E {
        match self {
            Self::Direct(e) | Self::Deferred(e) => e,
        }
    }

    /// The declared value, or `None` when it is assigned elsewhere. Anything
    /// asking what a global holds goes through this.
    pub fn declared(&self) -> Option<&E> {
        match self {
            Self::Direct(e) => Some(e),
            Self::Deferred(_) => None,
        }
    }

    pub fn is_deferred(&self) -> bool {
        matches!(self, Self::Deferred(_))
    }
}

/// Whether the Wasm slot can hold this value directly. Under-approximates: the
/// classifier on the lowered Wasm value promotes back what this defers.
#[must_use]
pub fn is_constant_initializer(expr: &TirExpr, type_table: &TypeTable) -> bool {
    match &expr.kind {
        TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::Unit
        | TirExprKind::Null => true,
        TirExprKind::Convert { expr: inner, .. } | TirExprKind::Reinterpret { expr: inner } => {
            is_constant_initializer(inner, type_table)
        }
        TirExprKind::Unary { op, expr: inner } => {
            matches!(op, TirUnaryOp::Neg) && is_constant_initializer(inner, type_table)
        }
        TirExprKind::Binary { op, left, right } => {
            matches!(op, TirBinaryOp::Add | TirBinaryOp::Sub | TirBinaryOp::Mul)
                && is_wasm_width_int(expr.type_id, type_table)
                && is_constant_initializer(left, type_table)
                && is_constant_initializer(right, type_table)
        }
        _ => false,
    }
}

/// An integer whose Wado width matches the Wasm operand it lowers to, so
/// wrapping needs no masking. Wasm folds `add` / `sub` / `mul` on these alone.
fn is_wasm_width_int(type_id: TypeId, type_table: &TypeTable) -> bool {
    matches!(
        type_table.get(type_table.representation_head(type_id)),
        ResolvedType::Primitive(
            PrimitiveType::I32 | PrimitiveType::U32 | PrimitiveType::I64 | PrimitiveType::U64
        )
    )
}

/// The placeholder a deferred global's slot holds until its initialization
/// function assigns the declared value.
#[must_use]
pub fn placeholder_value(type_id: TypeId, type_table: &TypeTable, span: Span) -> TirExpr {
    let kind = match type_table.get(type_table.representation_head(type_id)) {
        ResolvedType::Primitive(PrimitiveType::F32 | PrimitiveType::F64) => {
            TirExprKind::FloatLiteral {
                value: 0.0,
                repr: "0.0".to_string(),
            }
        }
        ResolvedType::Primitive(PrimitiveType::Bool) => TirExprKind::BoolLiteral(false),
        ResolvedType::Primitive(PrimitiveType::Char) => TirExprKind::CharLiteral('\0'),
        ResolvedType::Primitive(_) => TirExprKind::IntLiteral {
            value: 0,
            repr: "0".to_string(),
        },
        ResolvedType::Unit => TirExprKind::Unit,
        // String, List, a struct — every reference type starts null.
        _ => TirExprKind::Null,
    };
    TirExpr::new(kind, type_id, span)
}

/// A global initializer function's body: `{ return <value>; }`.
#[must_use]
pub fn initializer_body(value: TirExpr, span: Span) -> TirBlock {
    TirBlock {
        stmts: vec![TirStmt::new(
            TirStmtKind::Return { value: Some(value) },
            span,
        )],
        span,
    }
}

/// Global variable declaration in TIR
#[derive(Debug, Clone)]
pub struct TirGlobal {
    pub name: String,
    /// The source declaration. `None` for one the compiler synthesizes.
    pub def_id: Option<DefId>,
    pub ty: TypeId,
    pub init: GlobalInit<TirExpr>,
    /// `Some` when the global carries a `#[param]` attribute. Drives the
    /// param-resolution pass; `None` for ordinary globals.
    pub param: Option<ParamSpec>,
    /// Whether the program may assign to this global — `global mut`. The Wasm
    /// slot's mutability is wider and derived when the module is built.
    pub wado_mutable: bool,
    pub visibility: Visibility,
    /// Module where this global is defined
    pub module_source: ModuleSource,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TirFunction {
    pub name: String,
    /// The source declaration reify emitted this from. `None` for anything the
    /// compiler synthesizes, which declares nothing and so identifies nothing.
    pub def_id: Option<DefId>,
    /// Module this function belongs to. Set by the link phase when flattening
    /// per-module TIR into flat lists; before link, the `module_source` is
    /// carried implicitly by the parent `TirModule`.
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    /// Whether this function is exported at the Component Model boundary (world export)
    pub is_export: bool,
    /// Whether this is an async function (`export async fn`).
    /// Async functions use `task return` instead of `return` to deliver results.
    pub is_async: bool,
    /// Generic type parameters (empty for non-generic functions)
    pub type_params: Vec<TirTypeParam>,
    /// The function's own effect parameters, `_` among them. Each row a call
    /// binds them to is an instance of its own, as each type is for a type
    /// parameter: a dispatch in the body may read the row.
    pub effect_params: Vec<EffectParam>,
    /// Type parameters from the impl block (for methods on generic structs)
    /// e.g., for a method in `impl Counter<T>`, this contains T's info
    pub impl_type_params: Vec<TirTypeParam>,
    /// The effect parameters the impl block's target writes in a row
    /// (`E` in `impl<effect E> Slot<fn() with E>`). Each row a receiver has
    /// there is an instance of its own, as each type is for a type parameter.
    pub impl_effect_params: Vec<EffectParam>,
    /// The `impl` block a method was emitted into, which tells apart two blocks'
    /// like-named templates. `None` for anything else, instances included.
    pub impl_origin: Option<DefId>,
    /// If this function was created by monomorphization, contains the origin info
    pub monomorph_info: Option<MonomorphInfo>,
    /// Parsed method info for methods (None for free functions)
    /// Contains `struct_name`, `trait_name`, and `method_name` extracted from the function name.
    pub method_info: Option<LocalMethodName>,
    pub params: Vec<TirParam>,
    pub return_type: TypeId,
    /// Whether this is a walk, which yields any number of times. `return_type`
    /// is what one `yield` lends.
    pub walks: bool,
    /// The result an `async fn` delivers through `task return`. `None` for a
    /// non-async fn and for a synthesized wrapper. The effect checker reads it
    /// to infer signature resources.
    pub task_return_type: Option<TypeId>,
    pub effects: Vec<EffectRef>,
    /// `#[immediate(...)]` — parameters lowered to a Wasm immediate, whose
    /// argument must still be a literal when codegen reads it.
    pub immediates: Vec<String>,
    /// What a bodyless declaration states about its calls with `#[storage]`
    /// and `#[side_effect]`. A function with a body states nothing: the body
    /// is read.
    pub declared: Option<BuiltinFacts<String>>,
    pub body: Option<TirBlock>,
    pub span: Span,
    pub local_count: u32,
    /// Per-local metadata — `name`, `type_id`, `is_mut` — indexed by Wasm
    /// local index. Entries `0..params.len()` shadow the corresponding
    /// `params[i]` (for uniform absolute indexing); body let-bindings and
    /// elaborator/optimizer-allocated temporaries occupy `params.len()..`.
    /// `local_count == locals.len()` post-resolve; passes that grow the
    /// local set must keep the two in sync.
    pub locals: Vec<TirLocal>,
    /// Local indices that have their address taken (&x or &mut x).
    /// For mutable primitives, these locals are stored in box structs.
    pub address_taken_locals: IndexSet<u32>,

    /// Whether this function is a synthesized CM binding (generated by `synthesis::cm_binding`).
    /// The inliner and effect checker both skip CM bindings because they are ABI bridges
    /// between Wado GC types and CM linear memory with special effect semantics.
    pub is_cm_binding: bool,

    /// Whether this function is a synthesized CM *export* binding (world export wrapper).
    /// When true, the global initializer (`$initialize_modules`) is injected at the start
    /// of this function's body during lowering.
    pub is_cm_export: bool,

    /// Inline hint from `#[inline]`, `#[inline(always)]`, or `#[inline(never)]` attributes.
    pub inline_hint: InlineHint,

    /// The compiler-recognized stdlib role this function fills, if any.
    /// Set from `#[compiler_item("...")]` on the source declaration; see
    /// [`crate::compiler_item::CompilerItem`].
    pub compiler_item: Option<CompilerItem>,

    /// The items a rewrite turns calls of into calls of this function, where
    /// `#[optimizer_callee]` says the optimizer may add calls to it.
    pub optimizer_callee: Option<Vec<CompilerItem>>,

    /// Custom wasm export name from `#[export_name("...")]` attribute.
    pub export_name: Option<String>,

    /// Allocator tag from `#[allocator("...")]` attribute (e.g., `"freelist"`, `"debug"`).
    pub allocator_tag: Option<String>,

    /// Categorizes the function for kind-specific optimizations. Most functions
    /// are `Regular`; synthesis passes set specialized kinds so the TIR
    /// optimizer can apply targeted transformations (e.g. freshness-based
    /// elision for `ValueCopy`).
    pub kind: FunctionKind,
}

/// Semantic category of a `TirFunction`. Carries the type operand so the
/// optimizer can reason about the call without re-deriving it from the
/// signature.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FunctionKind {
    /// Ordinary user-defined or synthesized function.
    #[default]
    Regular,
    /// Synthesized `copy_value` function that deep-copies a value of
    /// `type_id`. Calls to such functions may be elided when the argument is
    /// provably fresh.
    ValueCopy { type_id: TypeId },
    /// The `unchecked` twin of the function `of` declares: its body, with the
    /// `contract` clauses checked only under `-f contract-checks`.
    UncheckedTwin { of: DefId },
    /// `F$contract_report{k}`: reports a failed `contract` clause, then traps.
    ContractReport,
    /// The holder of the default `of` declares for its parameter or field
    /// `index`: the default, reified once as the declaration's walk typed it,
    /// generic over the declaration's type parameters. A site omitting the
    /// argument calls it.
    DefaultHolder { of: DefId, index: u32 },
    /// The default body of the trait method `of` declares, reified in the
    /// trait's frame with `Self` abstract, from the walk that judges it for
    /// every impl. Checks read it; nothing calls it, and the prune after them
    /// drops it.
    TraitDefault { of: DefId },
    /// Auto-derived `fn(..)^Inspect::inspect` dispatch stub. The TIR body is
    /// `unreachable()` — enough to register the function and resolve calls to
    /// it — and WIR build supplies the real one, a `call_ref` through
    /// `CanonicalClosure_K`'s vtable slot. `(arity, return_type)` are
    /// structured so nobody parses the mangle.
    FnCanonicalDispatch { arity: usize, return_type: TypeId },
    /// An operation's dispatcher, which reads the record installed in `slot`,
    /// an index into the package's `handler_slots`.
    Dispatcher { slot: u32 },
}

/// Inline hint for a function, extracted from `#[inline(...)]` attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InlineHint {
    /// No hint — the optimizer decides based on heuristics.
    #[default]
    Auto,
    /// `#[inline]` — suggest inlining (raises the threshold).
    Hint,
    /// `#[inline(always)]` — always inline regardless of size.
    Always,
    /// `#[inline(never)]` — never inline.
    Never,
}

/// Where a bodyless declaration's result comes from, as its `#[storage]`
/// implies. A body is read for the same fact, so this is the declared half of
/// one notion: the result is either a fresh place or a projection of
/// parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnConvention {
    /// Every returned value is freshly materialized, so a caller may consume
    /// it as a move.
    Owned,
    /// The result names a component of one of these parameters in place, so
    /// it lives as long as that argument's storage does.
    PartOf(Vec<usize>),
}

/// What a call keeps of one parameter past its return, and where that lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainSpec<Param> {
    /// The retained parameter.
    pub source: Param,
    /// What is retained is what `source` points to, not `source`.
    pub elements: bool,
    /// Where what is retained lands.
    pub into: RetainInto<Param>,
}

/// Where a retained reference lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainInto<Param> {
    /// The result, which `holds_args` or `copies_args` builds around it.
    Result,
    /// The `&mut` parameter `stores_args` stores into.
    Param(Param),
    /// Anywhere, the result included: `opaque` says nothing.
    Anywhere,
}

/// How a call reaches the one array element it is an accessor of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArrayElementAccess {
    /// It hands back the element's value.
    Read,
    /// It hands back a `&mut` to the element.
    Write,
}

/// A bodyless declaration's signature, by parameter position, as its facts
/// are read against it.
#[derive(Debug, Clone, Default)]
pub struct DeclarationShape {
    /// How many parameters it takes.
    pub arity: usize,
    /// Positions whose type can carry storage in some instantiation.
    pub storage_params: Vec<usize>,
    /// Positions taken through a reference, which contribute what they point
    /// to rather than themselves.
    pub reference_params: IndexSet<usize>,
    /// Positions taken by `&mut`.
    pub mut_params: IndexSet<usize>,
    /// `#[immediate(...)]` positions.
    pub immediate_params: IndexSet<usize>,
    /// It returns neither `()` nor `!`.
    pub returns_value: bool,
    /// It returns `&` or `&mut`.
    pub returns_reference: bool,
    /// It returns `&mut`.
    pub returns_mut_ref: bool,
    /// The declaration returns `!`, so every call ends in a trap.
    pub returns_never: bool,
}

impl DeclarationShape {
    /// The shape of a declaration taking `params` and returning `ret`.
    pub fn new(
        params: &[ParamShape<'_>],
        ret: ReturnShape,
        immediate_params: IndexSet<usize>,
    ) -> Self {
        fn positions<B: FromIterator<usize>>(
            params: &[ParamShape<'_>],
            keep: impl Fn(&ParamShape<'_>) -> bool,
        ) -> B {
            params
                .iter()
                .enumerate()
                .filter(|(_, p)| keep(p))
                .map(|(pos, _)| pos)
                .collect()
        }
        Self {
            arity: params.len(),
            storage_params: positions(params, |p| p.carries_storage),
            reference_params: positions(params, |p| p.is_reference),
            mut_params: positions(params, |p| p.is_mut_ref),
            immediate_params,
            returns_value: ret.returns_value,
            returns_reference: ret.is_reference,
            returns_mut_ref: ret.is_mut_ref,
            returns_never: ret.is_never,
        }
    }
}

/// What a bodyless declaration stated, by parameter position, and what that
/// implies for the questions its readers ask. Reify records it because
/// monomorphization drops the generic declarations.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinDeclaration {
    /// How many parameters the declaration takes.
    pub arity: usize,
    /// What `#[storage]` and `#[side_effect]` state.
    pub facts: BuiltinFacts<usize>,
    /// The convention the storage implies, `None` where it implies none.
    pub returns: Option<ReturnConvention>,
    /// What the call keeps beyond it, as the storage implies.
    pub retains: Vec<RetainSpec<usize>>,
    /// Positions the declaration takes through a reference, which hand it the
    /// argument's storage.
    pub reference_params: IndexSet<usize>,
    /// Positions the declaration takes by `&mut`, the only ones it can write
    /// the caller's storage through. Snapshot here because the bodyless
    /// declaration keeps no parameters past lowering.
    pub mut_params: IndexSet<usize>,
    /// The arrays `outside` names: the call reaches their elements and nothing
    /// they reach.
    pub ranged_params: IndexSet<usize>,
    /// `#[immediate(...)]` positions, lowered to a Wasm immediate. Codegen
    /// reads the argument's literal value, so nothing may rewrite it into a
    /// load.
    pub immediate_params: IndexSet<usize>,
    /// The array parameter whose one element the call reaches, and how.
    pub element_access: Option<(usize, ArrayElementAccess)>,
    /// The declared return type is a reference, so a `part_of_args` result
    /// names part of what the argument names.
    pub returns_reference: bool,
    /// Every call ends in a trap, as a `!` return states.
    pub never_returns: bool,
    /// No parameter's type can carry storage, so the call is handed nothing it
    /// could write a field of.
    pub handed_no_storage: bool,
}

impl BuiltinDeclaration {
    /// Whether a `part_of_args` result from `position` is a value read out of
    /// what the argument refers to, as `array_get_value(&Array<&X>, i)` reads
    /// an element. Only a declared reference parameter says so: through a
    /// type parameter (`black_box<T>(value: T) -> T`) the argument itself
    /// comes back, a reference or not.
    #[must_use]
    pub fn reads_out_of(&self, position: usize) -> bool {
        self.reference_params.contains(&position) && !self.returns_reference
    }

    /// The declaration `facts` make of a signature shaped as `shape`.
    pub fn new(facts: BuiltinFacts<usize>, shape: DeclarationShape) -> Self {
        let returns = match facts.storage {
            Storage::Opaque => None,
            Storage::PartOfArgs => Some(ReturnConvention::PartOf(shape.storage_params.clone())),
            Storage::None
            | Storage::Fresh
            | Storage::HoldsArgs
            | Storage::CopiesArgs
            | Storage::StoresArgs => Some(ReturnConvention::Owned),
        };
        let retain = |source: usize, into: RetainInto<usize>| RetainSpec {
            source,
            elements: shape.reference_params.contains(&source),
            into,
        };
        let retains = match facts.storage {
            Storage::HoldsArgs | Storage::CopiesArgs => shape
                .storage_params
                .iter()
                .map(|&p| retain(p, RetainInto::Result))
                .collect(),
            Storage::StoresArgs => {
                let dst = *shape
                    .mut_params
                    .first()
                    .expect("validation gives `stores_args` one `&mut` parameter");
                shape
                    .storage_params
                    .iter()
                    .filter(|&&p| p != dst)
                    .map(|&p| retain(p, RetainInto::Param(dst)))
                    .collect()
            }
            Storage::Opaque => shape
                .storage_params
                .iter()
                .map(|&source| RetainSpec {
                    source,
                    elements: false,
                    into: RetainInto::Anywhere,
                })
                .collect(),
            Storage::None | Storage::Fresh | Storage::PartOfArgs => Vec::new(),
        };
        let element_access = match facts
            .trap_checks()
            .iter()
            .filter(|check| matches!(check, TrapCheck::Outside { .. }))
            .collect::<Vec<_>>()[..]
        {
            [
                TrapCheck::Outside {
                    array,
                    at: Some(_),
                    count: None,
                },
            ] if shape.returns_value => {
                let access = if shape.returns_mut_ref {
                    ArrayElementAccess::Write
                } else {
                    ArrayElementAccess::Read
                };
                Some((*array, access))
            }
            _ => None,
        };
        let ranged_params = facts.ranged_arrays().copied().collect();
        let handed_no_storage = shape.storage_params.is_empty();
        Self {
            arity: shape.arity,
            facts,
            returns,
            retains,
            reference_params: shape.reference_params,
            mut_params: shape.mut_params,
            ranged_params,
            immediate_params: shape.immediate_params,
            element_access,
            returns_reference: shape.returns_reference,
            never_returns: shape.returns_never,
            handed_no_storage,
        }
    }

    /// Whether the call returns new storage: `fresh`, `holds_args` or
    /// `copies_args`.
    pub fn allocates(&self) -> bool {
        self.facts.storage.returns_new_storage()
    }

    /// Whether the call may store where neither its result nor a `&mut`
    /// argument shows, itself or through the tasks that run while it suspends.
    /// Handed nothing that carries storage, a call that does not suspend
    /// reaches no memory to store into, whatever else its effects touch.
    pub fn stores_unseen(&self) -> bool {
        self.facts.suspend
            || !self.handed_no_storage
                && (self.facts.storage == Storage::Opaque
                    || matches!(self.facts.side_effect, SideEffect::Opaque))
    }

    /// Whether the call writes nothing itself: it hands back part of an
    /// argument, and its one `&mut` parameter, if any, is the array whose
    /// element it hands back, and it does not suspend. A write through the
    /// result is its user's.
    pub fn only_aliases(&self) -> bool {
        matches!(self.returns, Some(ReturnConvention::PartOf(_)))
            && !self.facts.is_opaque()
            && !self.facts.suspend
            && self
                .mut_params
                .iter()
                .all(|&p| self.element_access == Some((p, ArrayElementAccess::Write)))
    }

    /// Whether the call writes no struct field. A call that suspends may let
    /// another task write any field. Otherwise it reaches only what it is
    /// handed: nothing that carries storage, or, where its storage and effects
    /// are stated, arrays it ranges over through its `&mut` parameters.
    pub fn writes_no_field(&self) -> bool {
        !self.facts.suspend
            && (self.handed_no_storage
                || self.facts.storage != Storage::Opaque
                    && !self.facts.is_opaque()
                    && self.mut_params.is_subset(&self.ranged_params))
    }

    /// Whether nothing outside the program can tell the call ran: it writes no
    /// field, and its side effect is stated. An `opaque` one may be handed no
    /// storage and still complete a task (`task_return`) or write a stream.
    pub fn is_unobservable(&self) -> bool {
        !self.facts.is_opaque() && self.writes_no_field()
    }
}

/// All a declaration lookup reads of a call. TIR and NIR each carry their own
/// `FunctionRef`, so the key is spelled out rather than taken from either.
#[derive(Clone, Copy)]
pub struct DeclarationLookup<'a> {
    pub module_source: &'a ModuleSource,
    pub name: &'a str,
    /// The generic declaration a monomorphized instance came from.
    pub generic_name: Option<&'a str>,
}

impl DeclarationLookup<'_> {
    /// The `core:builtin` intrinsic this is, plain or monomorphized. A function
    /// declared anywhere else may share the name, a wasm-asset export included.
    pub fn intrinsic(self) -> Option<Intrinsic> {
        self.module_source
            .is_core_builtin()
            .then(|| Intrinsic::declared_as(self.generic_name.unwrap_or(self.name)))
            .flatten()
    }
}

impl<'a> From<&'a TirFunction> for DeclarationLookup<'a> {
    fn from(func: &'a TirFunction) -> Self {
        Self {
            module_source: &func.module_source,
            name: &func.name,
            generic_name: func
                .monomorph_info
                .as_ref()
                .map(|m| m.generic_name.as_str()),
        }
    }
}

impl<'a> From<&'a FunctionRef> for DeclarationLookup<'a> {
    fn from(func: &'a FunctionRef) -> Self {
        Self {
            module_source: &func.module_source,
            name: &func.name,
            generic_name: func
                .monomorph_info
                .as_ref()
                .map(|m| m.generic_name.as_str()),
        }
    }
}

/// What one module's body-less declarations state, by name.
pub type ModuleDeclarations = IndexMap<String, BuiltinDeclaration>;

/// What each body-less declaration stated about storage, resolved from a call.
/// Both the lowering plan and the NIR optimizer read them.
#[derive(Debug, Clone, Default)]
pub struct BuiltinDeclarations(IndexMap<ModuleSource, Arc<ModuleDeclarations>>);

impl BuiltinDeclarations {
    /// The declarations of each of `modules`.
    pub fn new(modules: impl IntoIterator<Item = (ModuleSource, Arc<ModuleDeclarations>)>) -> Self {
        Self(modules.into_iter().collect())
    }

    /// What the declaration `call` resolves to states, or `None` where there
    /// is none. Keyed by the generic name a monomorphized instance came from,
    /// which is the name the declaration was recorded under. It allocates
    /// nothing, since every call a pass visits asks.
    pub fn get<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> Option<&BuiltinDeclaration> {
        let call = call.into();
        let module = self.0.get(call.module_source)?;
        call.generic_name
            .and_then(|generic| module.get(generic))
            .or_else(|| module.get(call.name))
    }

    /// Whether `call` names a body-less declaration whose storage implies a
    /// return convention — the calls that answer from a declaration rather
    /// than from the fixpoint.
    pub fn declares<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into()).is_some_and(|d| d.returns.is_some())
    }

    /// Whether a call to the body-less `call` may leave for the host: nothing
    /// declares it, or it declares `#[side_effect(opaque)]`.
    pub fn leaves_for_host<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into())
            .is_none_or(|d| matches!(d.facts.side_effect, SideEffect::Opaque))
    }

    /// Whether a call to the body-less `call` reaches only what it is handed:
    /// it is declared and does not suspend. One that leaves for the host
    /// qualifies too, as a component instance cannot be re-entered while it
    /// calls out, so only another task could run guest code meanwhile.
    pub fn stays_within_handed<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into()).is_some_and(|d| !d.facts.suspend)
    }

    /// Whether a call to the body-less `call` may read everything its arguments
    /// reach: nothing declares it, its effects or storage are `opaque` or
    /// `black_box`, or its storage is `copies_args`.
    pub fn reads_all_reached<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into()).is_none_or(|d| {
            d.facts.is_opaque() || matches!(d.facts.storage, Storage::Opaque | Storage::CopiesArgs)
        })
    }

    /// Whether another task may run before a call to the body-less `call`
    /// returns, and read or write anything held elsewhere: nothing declares
    /// it, as for a Component Model import, or it declares `suspend`.
    pub fn may_suspend<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into()).is_none_or(|d| d.facts.suspend)
    }

    /// Whether the call leaves the argument *object* at `pos` where the caller
    /// put it: it neither writes through it (`&mut`) nor keeps it past the
    /// return. It says nothing about what that object holds — a call keeping
    /// the elements a reference points to still answers `true` here, so a
    /// caller asking about reachable storage must read the retain specs itself.
    ///
    /// A call with no snapshot answers `false`: nothing here says what it does.
    pub fn reads_param<'a>(&self, call: impl Into<DeclarationLookup<'a>>, pos: usize) -> bool {
        self.get(call.into()).is_some_and(|d| {
            !d.mut_params.contains(&pos)
                && !d.retains.iter().any(|r| r.source == pos && !r.elements)
        })
    }

    /// The positions the call lowers to a Wasm immediate, where codegen reads
    /// the argument's literal. An optimizer that would replace one with
    /// anything else — a global read, a local — must leave it alone.
    ///
    /// Read from the snapshot rather than from the callee's parameters, which a
    /// bodyless declaration does not keep past lowering.
    pub fn immediate_params<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> IndexSet<usize> {
        self.get(call.into())
            .map(|d| d.immediate_params.clone())
            .unwrap_or_default()
    }

    /// The array parameter whose one element `call` reaches, and how.
    pub fn element_access<'a>(
        &self,
        call: impl Into<DeclarationLookup<'a>>,
    ) -> Option<(usize, ArrayElementAccess)> {
        self.get(call.into())?.element_access
    }

    /// The positions `call` takes by `&mut`, `None` where nothing was snapshot.
    pub fn mut_params<'a>(
        &self,
        call: impl Into<DeclarationLookup<'a>>,
    ) -> Option<&IndexSet<usize>> {
        self.get(call.into()).map(|d| &d.mut_params)
    }

    /// Whether what `call` hands back is never part of an argument.
    pub fn returns_owned<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into())
            .is_some_and(|d| d.returns == Some(ReturnConvention::Owned))
    }

    /// Whether `call` writes no struct field.
    pub fn writes_no_field<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into())
            .is_some_and(BuiltinDeclaration::writes_no_field)
    }

    /// Whether `call` writes nothing itself, only handing back part of an
    /// argument.
    pub fn only_aliases<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into())
            .is_some_and(BuiltinDeclaration::only_aliases)
    }

    /// Whether `call` returns new storage.
    pub fn allocates<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> bool {
        self.get(call.into())
            .is_some_and(BuiltinDeclaration::allocates)
    }

    /// The parameters a declaration's result may be a component of, for a
    /// call whose storage is `part_of_args`.
    pub fn part_of_params<'a>(&self, call: impl Into<DeclarationLookup<'a>>) -> Option<&[usize]> {
        match &self.get(call.into())?.returns {
            Some(ReturnConvention::PartOf(params)) => Some(params),
            Some(ReturnConvention::Owned) | None => None,
        }
    }

    /// The parameters a declaration keeps beyond the call.
    pub fn retained_params<'a>(
        &self,
        call: impl Into<DeclarationLookup<'a>>,
    ) -> impl Iterator<Item = usize> + '_ {
        self.retain_specs(call).map(|r| r.source)
    }

    /// Everything a declaration keeps beyond the call, destinations included.
    pub fn retain_specs<'a>(
        &self,
        call: impl Into<DeclarationLookup<'a>>,
    ) -> impl Iterator<Item = &RetainSpec<usize>> + '_ {
        self.get(call.into())
            .into_iter()
            .flat_map(|d| d.retains.iter())
    }
}

/// A body's local frame. Taken and given whole, so a caller moving a body
/// between functions cannot carry the locals and leave what describes them.
#[derive(Debug, Clone, Default)]
pub struct LocalFrame {
    pub locals: Vec<TirLocal>,
    /// Indices of the locals something takes the address of (`&x` / `&mut x`),
    /// which codegen boxes so a write through the reference is seen.
    pub address_taken: IndexSet<u32>,
}

impl LocalFrame {
    /// Append `other`, renumbering its locals to follow this frame's, and
    /// return how far they moved: what a body reified in `other` shifts by.
    pub fn absorb(&mut self, other: LocalFrame) -> u32 {
        let count = u32::try_from(other.locals.len()).expect("local count fits in u32");
        assert!(
            other.address_taken.iter().all(|&i| i < count),
            "an address-taken index names a local of its own frame"
        );
        let offset = u32::try_from(self.locals.len()).expect("local count fits in u32");
        self.locals.extend(other.locals);
        self.address_taken
            .extend(other.address_taken.into_iter().map(|i| i + offset));
        offset
    }
}

/// Locals of which nothing takes the address.
impl From<Vec<TirLocal>> for LocalFrame {
    fn from(locals: Vec<TirLocal>) -> Self {
        Self {
            locals,
            address_taken: IndexSet::default(),
        }
    }
}

impl TirFunction {
    /// Where an attribute's named parameter sits. The body walk drops a clause
    /// naming no parameter, so one reaching here names a parameter of this
    /// very declaration.
    fn param_position(&self, name: &str) -> usize {
        self.params
            .iter()
            .position(|p| p.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "`{}` names `{name}`, which it takes no parameter for",
                    self.name
                )
            })
    }

    /// This declaration's `#[immediate(...)]` parameters by position.
    pub fn immediates_by_position(&self) -> impl Iterator<Item = usize> + '_ {
        self.immediates
            .iter()
            .map(move |name| self.param_position(name))
    }

    /// What a body-less declaration states about a call.
    ///
    /// Only one stating `#[storage]` and `#[side_effect]` answers, so a reader
    /// finding none knows nothing here says what the call does: a CM import's
    /// raw call states its facts instead.
    pub fn declaration(&self, type_table: &TypeTable) -> Option<BuiltinDeclaration> {
        if self.body.is_some() {
            return None;
        }
        let Some(facts) = self.declared_by_position() else {
            assert!(
                self.immediates.is_empty(),
                "`{}` states `#[immediate]` without `#[storage]` and `#[side_effect]`",
                self.name
            );
            return None;
        };
        // A call re-homes a method's key to the impl block's module, so only a
        // free function is found again under the module declaring it.
        assert!(
            self.method_info.is_none(),
            "`{}` is a method with a bodyless attribute; key the table by `DefId` first",
            self.name
        );
        let params: Vec<ParamShape<'_>> = self
            .params
            .iter()
            .map(|p| ParamShape::of(&p.name, p.type_id, type_table))
            .collect();
        let shape = DeclarationShape::new(
            &params,
            ReturnShape::of(self.return_type, type_table),
            self.immediates_by_position().collect(),
        );
        Some(BuiltinDeclaration::new(facts, shape))
    }

    /// This declaration's `#[storage]` and `#[side_effect]` by parameter
    /// position.
    pub fn declared_by_position(&self) -> Option<BuiltinFacts<usize>> {
        self.declared
            .as_ref()
            .map(|facts| facts.map(|name| self.param_position(name)))
    }

    /// Take the body's frame, leaving an empty one. The counterpart of
    /// [`Self::set_frame`]: a caller moving a body elsewhere takes what
    /// describes its locals with it.
    pub fn take_frame(&mut self) -> LocalFrame {
        self.local_count = 0;
        LocalFrame {
            locals: std::mem::take(&mut self.locals),
            address_taken: std::mem::take(&mut self.address_taken_locals),
        }
    }

    /// Give the body a whole new frame. The three fields describing one are
    /// replaced together, so a caller swapping a body cannot leave one of them
    /// describing the body it replaced.
    pub fn set_frame(&mut self, frame: LocalFrame) {
        let LocalFrame {
            locals,
            address_taken,
        } = frame;
        self.local_count = u32::try_from(locals.len()).expect("local count fits in u32");
        self.locals = locals;
        self.address_taken_locals = address_taken;
    }

    /// A parameterless function the compiler mints for itself: no declaration,
    /// no generics, no effects.
    #[must_use]
    pub fn synthesized(
        module_source: ModuleSource,
        name: String,
        return_type: TypeId,
        body: TirBlock,
        frame: LocalFrame,
        span: Span,
    ) -> Self {
        let LocalFrame {
            locals,
            address_taken,
        } = frame;
        Self {
            module_source,
            def_id: None,
            is_async: false,
            name,
            visibility: Visibility::Public,
            is_export: false,
            type_params: Vec::new(),
            impl_type_params: Vec::new(),
            effect_params: Vec::new(),
            impl_effect_params: Vec::new(),
            impl_origin: None,
            monomorph_info: None,
            method_info: None,
            params: Vec::new(),
            return_type,
            task_return_type: None,
            effects: Vec::new(),
            immediates: Vec::new(),
            declared: None,
            body: Some(body),
            span,
            local_count: u32::try_from(locals.len()).expect("local count fits in u32"),
            locals,
            address_taken_locals: address_taken,
            walks: false,
            is_cm_binding: false,
            is_cm_export: false,
            inline_hint: InlineHint::Auto,
            compiler_item: None,
            optimizer_callee: None,
            export_name: None,
            allocator_tag: None,
            kind: FunctionKind::Regular,
        }
    }

    /// Returns true if this is a method (belongs to a struct)
    #[inline]
    pub fn is_method(&self) -> bool {
        self.method_info.is_some()
    }

    /// Whether the first parameter is the `self` receiver.
    #[inline]
    pub fn takes_self(&self) -> bool {
        self.params.first().is_some_and(TirParam::is_self)
    }

    /// Returns true if this is the synthesized `$call` method on a
    /// `$Closure_N` functor struct. See
    /// [`LocalMethodName::is_closure_call`] for the rationale.
    #[inline]
    pub fn is_closure_call(&self) -> bool {
        self.method_info
            .as_ref()
            .is_some_and(LocalMethodName::is_closure_call)
    }

    /// Whether this function has type params that need monomorphization.
    #[inline]
    pub fn has_real_type_params(&self) -> bool {
        !self.type_params.is_empty()
    }

    /// Emit this function into the `impl` block `block`, taking the effect
    /// parameters its target writes, so it is instantiated per row as the
    /// block's written methods are.
    pub fn place_in_impl(&mut self, block: DefId, tt: &TypeTable) {
        self.impl_origin = Some(block);
        self.impl_effect_params = tt.impl_effect_params(block);
    }

    /// Whether monomorphization instantiates this function rather than
    /// emitting it as written.
    pub fn is_template(&self) -> bool {
        self.has_real_type_params()
            || !self.effect_params.is_empty()
            || !self.impl_type_params.is_empty()
            || !self.impl_effect_params.is_empty()
    }

    /// The identity a call of this template records; `None` where this
    /// function is emitted as written.
    pub fn as_template(&self) -> Option<TemplateId> {
        self.is_template().then(|| {
            self.template_id()
                .unwrap_or_else(|| panic!("`{}` is an instance, not a template", self.name))
        })
    }

    /// The slot this function reads, if it is an operation's dispatcher.
    #[must_use]
    pub fn dispatched_slot(&self) -> Option<u32> {
        if let FunctionKind::Dispatcher { slot } = self.kind {
            Some(slot)
        } else {
            None
        }
    }

    /// The identity a call of this function records: its declaration and block,
    /// or the name synthesis gave it. `None` for an instance.
    pub fn template_id(&self) -> Option<TemplateId> {
        if self.monomorph_info.is_some() {
            return None;
        }
        match self.kind {
            FunctionKind::UncheckedTwin { of } => {
                return Some(TemplateId::Unchecked {
                    def: of,
                    block: self.impl_origin,
                });
            }
            FunctionKind::DefaultHolder { of, index } => {
                return Some(TemplateId::Default { of, index });
            }
            FunctionKind::Regular
            | FunctionKind::ValueCopy { .. }
            | FunctionKind::ContractReport
            | FunctionKind::TraitDefault { .. }
            | FunctionKind::FnCanonicalDispatch { .. }
            | FunctionKind::Dispatcher { .. } => {}
        }
        Some(match self.def_id {
            Some(def) => TemplateId::Declared {
                def,
                block: self.impl_origin,
            },
            None => TemplateId::Synthesized {
                module: self.module_source.clone(),
                name: self.name.clone(),
            },
        })
    }

    /// Returns the copied type if this is a synthesized value-copy function.
    #[inline]
    pub fn value_copy_type(&self) -> Option<TypeId> {
        match self.kind {
            FunctionKind::ValueCopy { type_id } => Some(type_id),
            _ => None,
        }
    }

    /// Dispatch coordinates of an auto-derived `fn(..)^Inspect` stub, which WIR
    /// build turns into the indirect-call body.
    #[inline]
    pub fn fn_canonical_dispatch(&self) -> Option<(usize, TypeId)> {
        match self.kind {
            FunctionKind::FnCanonicalDispatch { arity, return_type } => Some((arity, return_type)),
            _ => None,
        }
    }

    /// Returns true if this function was synthesized as a value-copy helper.
    #[inline]
    pub fn is_value_copy(&self) -> bool {
        matches!(self.kind, FunctionKind::ValueCopy { .. })
    }
}

/// A resolved local slot in a function, global initializer, or closure scope.
/// `FunctionContext::locals` is the single source of truth — every parameter,
/// `let`, destructure binding and elaborator temporary — and is projected onto
/// `TirFunction::locals` (keyed by Wasm local index) and onto
/// `Closure { params, body_locals }`.
#[derive(Debug, Clone)]
pub struct TirLocal {
    /// Source-level name of the binding (or a synthesised `$name` for
    /// elaborator-generated temporaries that have no surface syntax).
    pub name: String,
    pub type_id: TypeId,
    pub is_mut: bool,
    /// Where the binding was written. Default for a synthesised slot, which
    /// no diagnostic can point at.
    pub span: Span,
}

impl TirLocal {
    /// Build a `TirLocal` for a synthesised slot whose name follows the
    /// `$local_N` convention used by `wir_build` when no source-level
    /// name is available.
    pub fn synth(index: u32, type_id: TypeId, is_mut: bool) -> Self {
        Self {
            name: indexed_local_name(index),
            type_id,
            is_mut,
            span: Span::default(),
        }
    }
}

/// The local table of one frame: a function's, or a closure body's, whose
/// parameters are numbered ahead of its body locals.
pub enum FrameLocals<'a> {
    Function {
        locals: &'a mut Vec<TirLocal>,
        local_count: &'a mut u32,
    },
    Closure {
        params: &'a [TirLocal],
        body_locals: &'a mut Vec<TirLocal>,
    },
}

impl FrameLocals<'_> {
    /// `None` past the table, which a synthesized frame may leave empty.
    pub fn local(&self, index: u32) -> Option<(&str, TypeId)> {
        let index = index as usize;
        match self {
            Self::Function { locals, .. } => locals
                .get(index)
                .map(|local| (local.name.as_str(), local.type_id)),
            Self::Closure {
                params,
                body_locals,
            } => params
                .get(index)
                .or_else(|| body_locals.get(index - params.len()))
                .map(|local| (local.name.as_str(), local.type_id)),
        }
    }

    /// The locals the frame declares, by index; a closure's parameters, which no
    /// loop of the body they head can declare, are left out.
    pub fn declarations(&self) -> impl Iterator<Item = (u32, &TirLocal)> {
        let (first, declared) = match self {
            Self::Function { locals, .. } => (0, locals.as_slice()),
            Self::Closure {
                params,
                body_locals,
            } => (params.len(), body_locals.as_slice()),
        };
        declared
            .iter()
            .enumerate()
            .map(move |(at, local)| (u32::try_from(first + at).unwrap(), local))
    }

    /// Whether the slot `index` may be assigned again.
    pub fn is_mut(&self, index: u32) -> bool {
        let index = index as usize;
        match self {
            Self::Function { locals, .. } => locals[index].is_mut,
            Self::Closure {
                params,
                body_locals,
            } => {
                params
                    .get(index)
                    .unwrap_or_else(|| &body_locals[index - params.len()])
                    .is_mut
            }
        }
    }

    /// Mark the body local `index` as one assigned again.
    pub fn make_mut(&mut self, index: u32) {
        let index = index as usize;
        match self {
            Self::Function { locals, .. } => locals[index].is_mut = true,
            Self::Closure {
                params,
                body_locals,
            } => body_locals[index - params.len()].is_mut = true,
        }
    }

    /// The index the next `alloc` returns.
    pub fn next_index(&self) -> u32 {
        let next = match self {
            Self::Function { locals, .. } => locals.len(),
            Self::Closure {
                params,
                body_locals,
            } => params.len() + body_locals.len(),
        };
        u32::try_from(next).unwrap()
    }

    pub fn alloc(&mut self, name: String, type_id: TypeId, is_mut: bool) -> u32 {
        let index = self.next_index();
        let local = TirLocal {
            name,
            type_id,
            is_mut,
            span: Span::default(),
        };
        match self {
            Self::Function {
                locals,
                local_count,
            } => {
                assert_eq!(**local_count as usize, locals.len());
                locals.push(local);
                **local_count += 1;
            }
            Self::Closure { body_locals, .. } => body_locals.push(local),
        }
        index
    }
}

#[derive(Debug, Clone)]
pub struct TirParam {
    pub name: String,
    pub type_id: TypeId,
    pub local_index: u32,
    pub is_mut: bool,
    pub span: Span,
}

impl TirParam {
    /// Whether this is the `self` receiver.
    #[must_use]
    pub fn is_self(&self) -> bool {
        self.name == "self"
    }
}

#[derive(Debug, Clone)]
pub struct TirStruct {
    /// The struct type this reifies, as its head plus what it was
    /// instantiated with — the same pair `ResolvedType::Struct` carries, so a
    /// consumer keys on it instead of re-rendering a spelling to match one
    /// built elsewhere.
    pub def: StructDef,
    pub type_args: Vec<TypeId>,
    pub name: String,
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    /// Generic type parameters (empty for non-generic structs)
    pub type_params: Vec<TirTypeParam>,
    /// If this struct was created by monomorphization, contains the origin info
    pub monomorph_info: Option<MonomorphInfo>,
    pub fields: Vec<TirField>,
    pub span: Span,
    /// `#[wire(name_policy = "...")]` — naming strategy for all fields.
    pub wire_name_policy: Option<NamePolicy>,
    pub doc: Option<String>,
}

impl TirStruct {
    /// Whether `def` at `type_args` lowers as this struct.
    #[must_use]
    pub fn represents(&self, def: StructDef, type_args: &[TypeId]) -> bool {
        self.def == def && self.type_args == type_args
    }

    /// The struct of anonymous shape `shape`, holding `fields`.
    pub fn anonymous(
        shape: AnonStructId,
        name: String,
        module_source: ModuleSource,
        fields: &[(String, TypeId)],
        span: Span,
    ) -> Self {
        Self {
            def: StructDef::Anon(shape),
            type_args: Vec::new(),
            name,
            module_source,
            visibility: Visibility::Private,
            type_params: Vec::new(),
            monomorph_info: None,
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, (name, ty))| {
                    TirField::plain(name.clone(), Visibility::Public, *ty, i as u32, span)
                })
                .collect(),
            span,
            wire_name_policy: None,
            doc: None,
        }
    }
}

/// Each reified struct's fields, keyed as `ResolvedType::Struct` names it.
pub type StructFields = IndexMap<(StructDef, Vec<TypeId>), Vec<TirField>>;

#[must_use]
pub fn struct_fields(structs: &[TirStruct]) -> StructFields {
    structs
        .iter()
        .map(|s| ((s.def, s.type_args.clone()), s.fields.clone()))
        .collect()
}

#[derive(Debug, Clone)]
pub struct TirField {
    pub name: String,
    pub visibility: Visibility,
    pub type_id: TypeId,
    pub index: u32,
    pub span: Span,
    /// `#[secret]` — field not shown in debug inspect output.
    pub is_secret: bool,
    /// `#[wire(name = "name")]` — custom serialization name for this field.
    pub wire_name_override: Option<String>,
    /// `#[wire(default)]` — use default value when field is missing during deserialization.
    pub serde_default: bool,
    /// `#[wire(positional)]` — field is resolved by position, not by name.
    /// Format-agnostic ordinal hint: synthesized `FieldSchema::lookup` omits it
    /// (never matched by name) and `positional_at` enumerates it. Name-only and
    /// sequence-only formats ignore it; `core:args` binds it to a bare token.
    pub serde_positional: bool,
    /// The default of `struct S { x: T = expr }`, as a call of its holder in
    /// the struct's frame: what a derived impl evaluates for it.
    pub default_expr: Option<Box<TirExpr>>,
    pub doc: Option<String>,
}

impl TirField {
    /// A field the compiler adds itself: no attributes and no default.
    pub fn plain(
        name: String,
        visibility: Visibility,
        type_id: TypeId,
        index: u32,
        span: Span,
    ) -> Self {
        Self {
            name,
            visibility,
            type_id,
            index,
            span,
            is_secret: false,
            wire_name_override: None,
            serde_default: false,
            serde_positional: false,
            default_expr: None,
            doc: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TirEnum {
    /// The declaration this was reified from.
    pub def: DefId,
    pub name: String,
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    /// Generic type parameters (empty for non-generic enums)
    pub type_params: Vec<TirTypeParam>,
    /// If this enum was created by monomorphization, contains the origin info
    pub monomorph_info: Option<MonomorphInfo>,
    pub cases: Vec<TirEnumCase>,
    pub span: Span,
    /// `#[wire(name_policy = "...")]` — naming strategy for all cases.
    pub wire_name_policy: Option<NamePolicy>,
    pub doc: Option<String>,
}

/// A case in a TIR enum.
/// Unlike `TirVariantCase`, enum cases have no payload.
#[derive(Debug, Clone)]
pub struct TirEnumCase {
    pub name: String,
    pub index: u32,
    pub span: Span,
    /// `#[wire(name = "...")]` — custom serialized name for this case.
    pub wire_name_override: Option<String>,
    pub doc: Option<String>,
}

/// A flags type declaration (bitmask type, like WIT flags)
/// e.g., `flags PathFlags { SymlinkFollow }`
/// Represented as `ResolvedType::Flags`; each member is a bitmask value (1 << index).
#[derive(Debug, Clone)]
pub struct TirFlags {
    /// The declaration this was reified from.
    pub def: DefId,
    pub name: String,
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    /// The newtype `TypeId` (base type is u32)
    pub type_id: TypeId,
    pub members: Vec<TirFlagsMember>,
    pub span: Span,
    pub wire_name_policy: Option<NamePolicy>,
    pub doc: Option<String>,
}

/// A member of a flags type
#[derive(Debug, Clone)]
pub struct TirFlagsMember {
    pub name: String,
    /// Bitmask value: `1 << index`
    pub bitmask: u32,
    pub span: Span,
    pub doc: Option<String>,
}

/// A variant type declaration (tagged union, distinct from enum)
/// e.g., `variant Shape { Circle(f64), Rectangle(f64, f64), Point }`
#[derive(Debug, Clone)]
pub struct TirVariantDecl {
    /// The declaration this was reified from. Case indices are looked up
    /// through it, so a same-named variant in another module cannot answer.
    pub def: DefId,
    pub name: String,
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    /// Generic type parameters (e.g., `T` in `variant Option<T>`)
    pub type_params: Vec<TirTypeParam>,
    /// Cases of the variant (e.g., Some, None for Option)
    pub cases: Vec<TirVariantCase>,
    pub span: Span,
    /// `#[wire(name_policy = "...")]` — naming strategy for all cases.
    pub wire_name_policy: Option<NamePolicy>,
    /// `#[wire(tag = "...")]` — the key an internally tagged case is written
    /// under.
    pub wire_tag: Option<String>,
    pub doc: Option<String>,
}

/// A case in a variant declaration
/// e.g., `Circle(f64)` or `Point`
///
/// Each variant case has exactly one payload type:
/// - Unit variants: `None` → payload is `()` (unit type)
/// - Scalar payloads: `Some(T)` → payload is `T`
/// - Tuple payloads: `Rectangle([f64, f64])` → payload is `[f64, f64]`
#[derive(Debug, Clone)]
pub struct TirVariantCase {
    pub name: String,
    /// Case index (0-based)
    pub index: u32,
    /// Payload type for this case. Unit variants have `()` (unit type) payload.
    pub payload: TypeId,
    pub span: Span,
    /// `#[wire(name = "...")]` — custom serialized name for this case.
    pub wire_name_override: Option<String>,
    pub doc: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TirNewtype {
    pub name: String,
    pub module_source: ModuleSource,
    pub visibility: Visibility,
    pub def: DefId,
    /// Empty for `type N = T`; the declaration's parameters for `type N<T> = …`,
    /// which is then one declaration over many types.
    pub type_params: Vec<TirTypeParam>,
    /// `None` for a generic declaration: it names no single type, since each
    /// instantiation is its own. Its impls are synthesized over the declaration
    /// and instantiated per use, the way a generic struct's are.
    pub type_id: Option<TypeId>,
    pub span: Span,
    pub doc: Option<String>,
}

/// Test declaration metadata
/// The actual test code is stored as a `TirFunction` in the functions list.
#[derive(Debug, Clone)]
pub struct TirTest {
    /// The original test name from source (None if unnamed)
    pub name: Option<String>,
    /// Generated function name (e.g., "$`test_0`", "$`test_trap_0`", or "$`test_todo_0`")
    pub function_name: String,
    pub span: Span,
    /// Whether this test is expected to trap (from `#[expect_trap]` attribute)
    pub expect_trap: bool,
    /// Whether this test is a TODO placeholder (from `#[TODO]` attribute).
    /// Like `expect_trap`, the test passes when the body traps, but the runner emits
    /// a distinct message when the body unexpectedly passes, reminding the developer
    /// to remove the `#[TODO]` attribute.
    pub is_todo: bool,
    /// What `#[timeout(seconds = N)]` wrote. `None` leaves the runner's default.
    pub timeout_seconds: Option<u64>,
    pub is_synopsis: bool,
    pub is_workload: bool,
}

#[derive(Debug, Clone)]
pub struct TirEffect {
    /// The declaration this was reified from.
    pub head: DeclaredHead,
    pub visibility: Visibility,
    pub operations: Vec<TirEffectOp>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TirEffectOp {
    pub def: DefId,
    pub name: String,
    pub params: Vec<TirParam>,
    pub return_type: TypeId,
    pub span: Span,
    /// The `#[cm("...")]` payload on the operation, `None` where it carries
    /// none.
    pub cm_name: Option<String>,
    pub is_async: bool,
    /// Set when the declaration gave the operation a body: what it does when
    /// dispatched with no handler installed. The dispatch wrapper calls
    /// [`crate::name::effect_default_impl_name`] in that case instead of
    /// trapping.
    pub has_default: bool,
}

/// Resource declaration captured in TIR for effect propagation.
///
/// Resources are effects in Wado's effect system: every operation on a
/// resource type requires the resource to be in scope. The `operations`
/// list mirrors `TirEffect` so the propagation closure builder can treat
/// effects and resources uniformly.
#[derive(Debug, Clone)]
pub struct TirResource {
    /// The declaration this was reified from.
    pub head: DeclaredHead,
    pub visibility: Visibility,
    pub operations: Vec<TirEffectOp>,
    pub type_params: Vec<TirTypeParam>,
    pub span: Span,
}

/// Trait declaration
#[derive(Debug, Clone)]
pub struct TirTrait {
    pub name: String,
    pub visibility: Visibility,
    pub type_params: Vec<TirTypeParam>,
    pub methods: Vec<TirTraitMethod>,
    pub span: Span,
}

/// A method signature in a trait
#[derive(Debug, Clone)]
pub struct TirTraitMethod {
    pub name: String,
    pub params: Vec<TirParam>,
    pub return_type: TypeId,
    pub has_default_body: bool,
    pub span: Span,
}

/// An `impl` block as declared — its identity, not its methods, which live in
/// [`TirModule::functions`] linked back by [`TirFunction::method_info`]. The
/// record exists for a block whose only content is a rest clause
/// (`impl Log for Passthrough { ..forward }`), which produces no methods at
/// all. Consumed by the effect-dispatch synthesis; nothing past it sees an
/// impl block.
#[derive(Debug, Clone)]
pub struct TirImpl {
    pub def: DefId,
    /// The trait this block implements; `None` for an inherent impl.
    pub trait_canonical: Option<DeclaredHead>,
    /// Trait / resource type arguments at the impl site (`impl Stream<u8>` →
    /// `[u8]`).
    pub trait_type_args: Vec<TypeId>,
    /// Whether the target is the block's own parameter, `impl<T: B> Trait for
    /// T`: an instance of its methods is named after the type it answers for.
    pub is_blanket: bool,
    /// `..trap` / `..forward`, when the block ends with a rest clause.
    pub rest: Option<RestClause>,
    pub span: Span,
}

/// Metadata about a closure for optimization (especially inlining).
///
/// This is populated by the lower phase and used by the optimizer to inline
/// closure calls when the closure is known at compile time.
#[derive(Debug, Clone)]
pub struct ClosureFunctor {
    pub module_source: ModuleSource,
    /// Unique closure ID (matches the order closures are visited in the module)
    pub id: u32,
    /// Name of the generated functor struct (e.g., `$Closure_0`)
    pub struct_name: String,
    /// Type ID of the generated functor struct (bare struct type for definitions)
    pub struct_type_id: TypeId,
    /// Type ID of reference to functor struct (for expression/local types)
    /// Functors are reference types, so variables holding them have this type.
    pub ref_type_id: TypeId,
    /// The `$call` method for this closure (with body transformed:
    /// Capture nodes become `FieldAccess` on self)
    pub call_method: Rc<RefCell<TirFunction>>,
    /// The per-functor `$Closure_N^Inspect::inspect` impl.
    pub inspect_method: Rc<RefCell<TirFunction>>,
    /// Captures from the original closure
    pub captures: Vec<TirCapture>,
    /// Canonical user-declared `(name, type)` pairs of the closure literal,
    /// captured at functor creation and never mutated. `register_closure_wrappers`
    /// derives the wrapper's external signature
    /// (`fn(env, ..canonical_user_params) -> canonical_return`) from this
    /// snapshot, so a later DAE shrink of `$call` cannot desynchronise it.
    pub canonical_user_params: Vec<(String, TypeId)>,
    /// Canonical return type of the closure literal. Same role as
    /// `canonical_user_params` — drives the wrapper external signature.
    pub canonical_return: TypeId,
    /// Whether the package hands closures of this signature to the host, which
    /// tells one closure from another. Such a closure is the one canonical
    /// object its literal made, wherever it is passed.
    pub crosses_as_callback: bool,
}

/// Tracks a requested instantiation of a generic item.
/// `name`, `module_source`, `impl_type_args`, and `method_type_args` are used for equality/hashing.
/// `method_info` names an instance but never decides one: it is left out of
/// both, so read a declaration's own `method_info` for anything else.
#[derive(Debug, Clone)]
pub struct InstantiationKey {
    /// The generic declaration being instantiated, where the site holds one.
    ///
    /// `name` cannot stand in for it: two sibling functions may each declare a
    /// `struct Box<T>` in one module, and a `(name, module)` lookup answers
    /// with whichever was declared first — collapsing two distinct types onto
    /// one. `None` for a function or enum instantiation, which key by name.
    pub def: Option<DefId>,
    /// Name of the generic item (struct, function, or enum)
    pub name: String,
    /// Module where the generic item is defined.
    /// Distinguishes same-named generics from different modules.
    pub module_source: ModuleSource,
    /// Impl-level type arguments (from the struct/type)
    pub impl_type_args: Vec<TypeId>,
    /// Method-level type arguments (from the method's own generics)
    pub method_type_args: Vec<TypeId>,
    /// The row each of the function's own effect parameters stands for, in
    /// the order [`TirFunction::effect_params`] declares them.
    pub effect_args: Vec<Vec<EffectRef>>,
    /// Method info for method instantiations (None for struct/enum instantiations)
    /// Not included in equality/hash - used only for name formatting
    pub method_info: Option<LocalMethodName>,
    /// The function template instantiated, which is what the instance is
    /// made from. `None` for a struct or enum.
    pub template: Option<TemplateId>,
}

impl PartialEq for InstantiationKey {
    fn eq(&self, other: &Self) -> bool {
        self.def == other.def
            && self.template == other.template
            && self.name == other.name
            && self.module_source == other.module_source
            && self.impl_type_args == other.impl_type_args
            && self.method_type_args == other.method_type_args
            && self.effect_args == other.effect_args
    }
}

impl Eq for InstantiationKey {}

impl std::hash::Hash for InstantiationKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.def.hash(state);
        self.template.hash(state);
        self.name.hash(state);
        self.module_source.hash(state);
        self.impl_type_args.hash(state);
        self.method_type_args.hash(state);
        self.effect_args.hash(state);
    }
}

#[derive(Debug, Clone)]
pub struct TirModule {
    pub module_source: ModuleSource,
    /// Shared type table across all modules (enables cross-module type references)
    pub type_table: Rc<RefCell<TypeTable>>,
    pub functions: Vec<Rc<RefCell<TirFunction>>>,
    pub structs: Vec<TirStruct>,
    pub enums: Vec<TirEnum>,
    /// Flags type declarations (bitmask types, newtypes over u32)
    pub flags: Vec<TirFlags>,
    /// Custom variant declarations (tagged unions with payloads)
    pub variants: Vec<TirVariantDecl>,
    pub newtypes: Vec<TirNewtype>,
    pub effects: Vec<TirEffect>,
    pub resources: Vec<TirResource>,
    pub traits: Vec<TirTrait>,
    /// `impl` blocks as declared (identity + rest clause); their methods are
    /// in `functions`.
    pub impls: Vec<TirImpl>,
    /// Test declarations with their metadata
    pub tests: Vec<TirTest>,
    /// Global variable declarations
    pub globals: Vec<TirGlobal>,
    pub data_section: Option<String>,
    /// `#![wasm_module("name")]` — items in this module compile to a separate Wasm core module.
    pub wasm_module: Option<String>,
    /// What the module's body-less declarations state.
    pub declarations: Arc<ModuleDeclarations>,
}

impl TirModule {
    pub fn new(module_source: ModuleSource) -> Self {
        Self {
            module_source,
            type_table: Rc::new(RefCell::new(TypeTable::new())),
            functions: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
            flags: Vec::new(),
            variants: Vec::new(),
            newtypes: Vec::new(),
            effects: Vec::new(),
            resources: Vec::new(),
            traits: Vec::new(),
            impls: Vec::new(),
            tests: Vec::new(),
            globals: Vec::new(),
            data_section: None,
            wasm_module: None,
            declarations: Arc::default(),
        }
    }

    pub fn with_type_table(
        module_source: ModuleSource,
        type_table: Rc<RefCell<TypeTable>>,
    ) -> Self {
        Self {
            module_source,
            type_table,
            functions: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
            flags: Vec::new(),
            variants: Vec::new(),
            newtypes: Vec::new(),
            effects: Vec::new(),
            resources: Vec::new(),
            traits: Vec::new(),
            impls: Vec::new(),
            tests: Vec::new(),
            globals: Vec::new(),
            data_section: None,
            wasm_module: None,
            declarations: Arc::default(),
        }
    }

    pub fn with_data_section(mut self, data_section: Option<String>) -> Self {
        self.data_section = data_section;
        self
    }

    pub fn data_section(&self) -> Option<&str> {
        self.data_section.as_deref()
    }

    pub fn add_function(&mut self, func: TirFunction) -> Rc<RefCell<TirFunction>> {
        let func_rc = Rc::new(RefCell::new(func));
        self.functions.push(Rc::clone(&func_rc));
        func_rc
    }

    pub fn add_struct(&mut self, s: TirStruct) {
        self.structs.push(s);
    }

    pub fn add_enum(&mut self, e: TirEnum) {
        self.enums.push(e);
    }

    pub fn add_flags(&mut self, f: TirFlags) {
        self.flags.push(f);
    }

    pub fn add_newtype(&mut self, newtype: TirNewtype) {
        self.newtypes.push(newtype);
    }

    pub fn add_effect(&mut self, effect: TirEffect) {
        self.effects.push(effect);
    }

    pub fn add_resource(&mut self, resource: TirResource) {
        self.resources.push(resource);
    }

    pub fn add_trait(&mut self, trait_decl: TirTrait) {
        self.traits.push(trait_decl);
    }

    pub fn add_impl(&mut self, impl_block: TirImpl) {
        self.impls.push(impl_block);
    }

    /// The function here whose body answers a call of `template`.
    pub fn function_of(&self, template: &TemplateId) -> Option<&Rc<RefCell<TirFunction>>> {
        self.functions
            .iter()
            .find(|f| f.borrow().template_id().as_ref() == Some(template))
    }

    pub fn struct_of(&self, def: StructDef) -> Option<&TirStruct> {
        self.structs.iter().find(|s| s.def == def)
    }

    pub fn enum_of(&self, def: DefId) -> Option<&TirEnum> {
        self.enums.iter().find(|e| e.def == def)
    }
}

/// `place = value`: a `GlobalVarSet` where `place` reads a global.
pub fn assign(place: TirExpr, value: TirExpr, span: Span) -> TirExpr {
    let kind = match place.kind {
        TirExprKind::GlobalVarGet {
            module_source,
            name,
        } => TirExprKind::GlobalVarSet {
            module_source,
            name,
            value: Box::new(value),
        },
        _ => TirExprKind::Assign {
            target: Box::new(place),
            value: Box::new(value),
        },
    };
    TirExpr::new(kind, TypeTable::UNIT, span)
}

/// `expr` read as `to`, a type of the same representation: `expr` itself
/// where it already has the type.
pub fn reinterpret(expr: TirExpr, to: TypeId, span: Span) -> TirExpr {
    if expr.type_id == to {
        return expr;
    }
    reinterpreted_value(expr, to, span)
}

/// `expr` read as `to` as a value of its own, even where the type does not
/// change: the node stays, so a place does not show through it.
pub fn reinterpreted_value(expr: TirExpr, to: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Reinterpret {
            expr: Box::new(expr),
        },
        to,
        span,
    )
}

/// Calls `visit` with the local and the type of each binding `pattern` makes.
pub(crate) fn for_each_binding(pattern: &TirPattern, visit: &mut impl FnMut(u32, TypeId)) {
    for_each_binding_in(pattern, (), &|(), _| (), &mut |local, ty, ()| {
        visit(local, ty);
    });
}

/// Where a sub-pattern stands in the pattern holding it.
#[derive(Clone, Copy)]
pub(crate) enum PatternPart {
    /// Element `.0` of a tuple pattern.
    Element(usize),
    /// A variant case's payload, of the type it carries.
    Payload(TypeId),
    /// Field `field_index` of a struct pattern over `struct_type`.
    Field {
        struct_type: TypeId,
        field_index: u32,
    },
}

/// [`for_each_binding`], visiting each binding with what `part` derives for
/// it: `at` for `pattern` itself, and for a sub-pattern what `part` makes of
/// its holder's and where it stands. An `or` pattern's alternatives stand
/// where it does.
pub(crate) fn for_each_binding_in<C: Copy>(
    pattern: &TirPattern,
    at: C,
    part: &impl Fn(C, PatternPart) -> C,
    visit: &mut impl FnMut(u32, TypeId, C),
) {
    if let Some((index, ty)) = pattern.declared_local() {
        visit(index, ty, at);
    }
    match pattern {
        TirPattern::Tuple(elements, _) => {
            for (index, element) in elements.iter().enumerate() {
                for_each_binding_in(element, part(at, PatternPart::Element(index)), part, visit);
            }
        }
        TirPattern::Or(alternatives) => {
            for alternative in alternatives {
                for_each_binding_in(alternative, at, part, visit);
            }
        }
        TirPattern::Variant {
            bindings,
            payload_type,
            ..
        } => {
            for binding in bindings {
                let payload = part(at, PatternPart::Payload(*payload_type));
                for_each_binding_in(binding, payload, part, visit);
            }
        }
        TirPattern::Struct {
            struct_type,
            fields,
            ..
        } => {
            for field in fields {
                let at = part(
                    at,
                    PatternPart::Field {
                        struct_type: *struct_type,
                        field_index: field.field_index,
                    },
                );
                for_each_binding_in(&field.pattern, at, part, visit);
            }
        }
        TirPattern::Wildcard
        | TirPattern::Binding { .. }
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::Narrow { .. }
        | TirPattern::PerInstance { .. } => {}
    }
}
