//! Expression resolution (literals, identifiers, field access, index,
//! if-expressions, match, cast, struct/tuple literals, etc.).

use super::sig::AssocConstSig;
use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{
    self, AstId, AstVisitor, Condition, Expr, IfExpr, LabeledBlockExpr, Literal, MatchArm,
};
use crate::compiler_host::CompilerHost;
use crate::cut_memo::CutWalk;
use crate::logger::DeferScope;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, UNIT_TYPE_NAME, mangle_generic_name, split_local_method};
use crate::tir::{
    EffectRef, InstancePattern, REFLECT_NEWTYPE_BASE, ResolvedType, RowClosing, TirLiteralPattern,
    TirStruct, TypeArgMap, TypeId,
};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::call::{CaseSite, DefaultWalk, WalkedDefault, slot_type_bindings};
use super::coercion::{
    is_literal_expr, is_numeric_literal_expr, is_numeric_literal_target, range_endpoint_order,
};
use super::exhaustiveness::{self, Case, DomainKind, IntDomain, Pat, Witness};
use super::instantiate::{InstanceKind, Instantiated, Instantiation};
use super::pending_selection::{PendingOp, PendingOperator, Undecided};
use super::synth::{ArgClass, KeyedAccess};
use super::typecheck::{
    MeetRules, Meetings, SlotFrame, TypeCheckResult, admits_condition, check_assignable, meetings,
};
use super::types::TypeLookup;
use super::types::{CallableKind, FunctionContext, TypeError, VarRef, scoped_subscripts};
use super::tysys::TypeSystem;
use super::util;
use crate::ast::{RangeExpr, Visibility};
use crate::compiler_item::CompilerItem;
use crate::const_eval::{Value, eval_cast, is_signed_int, prim_of};
use crate::defs::{DefId, DefKind};
use crate::elaborator::control_flow::{
    break_values, collect_unresolved_null_breaks, collect_unresolved_null_tails,
    collect_unresolved_null_tails_in_block,
};
use crate::elaborator::float_literal::{FloatFormat, float_literal_bits};
use crate::elaborator::sem::decls::FunctionSig;
use crate::elaborator::sem::types::{
    AssignPlace, DesugarKind, FromCallFacts, GenericInstantiation, OperatorDispatch,
};
use crate::elaborator::types::{
    ImplMemberKind, RealTypeParams, StructFieldInfo, newtype_member_owner,
};
use crate::escape::{unescape_byte, unescape_char};
use crate::lexer::defaults_to_float;
use crate::primitive::PrimitiveType;
use crate::reach::Reach;
use crate::source_place;
use crate::tir::StructDef;
use crate::type_table::AnonStructId;
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::rc::Rc;

/// How far a branch's type is decided, least first: two branches join on the
/// more decided.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Decidedness {
    /// Still unresolved.
    Indefinite,
    /// Carrying an inference variable the branches are to answer.
    Holey,
    Decided,
}

/// The element types a spread splices into a tuple literal.
enum SpreadElems {
    /// One per element of a concrete tuple.
    Fixed(Vec<TypeId>),
    /// A count unknown before monomorphization (a pack), or never (an error).
    Open(Vec<TypeId>),
}

/// What one element of a tuple literal contributes, as far as is known before
/// the elements take their expected types.
enum TupleSlot<'e> {
    Single,
    Spread(SpreadElems),
    /// A spread of a tuple literal (the operand) with this many elements,
    /// resolved once its slice of the expected type is known.
    LiteralSpread(&'e Expr, usize),
}

/// How many elements a tuple literal has whatever its elements' types, which
/// holds while every spread inside it spreads another such literal.
fn literal_tuple_arity(expr: &Expr) -> Option<usize> {
    let Expr::TupleLiteral(tuple_lit) = expr else {
        return None;
    };
    tuple_lit
        .elements
        .iter()
        .map(|elem| match elem {
            Expr::Spread(inner, _) => literal_tuple_arity(inner),
            _ => Some(1),
        })
        .sum()
}

/// Outcome of trying to derive type arguments for a generic function
/// reference from an expected `fn(...)` (or `&fn(...)`) type. Distinguishes
/// the three failure modes the caller treats differently.
enum FuncRefInference {
    /// Every real type parameter was bound from the expected signature.
    Ok(Vec<TypeId>),
    /// The expected type is a `fn(...)` shape but its parameter count
    /// disagrees with the declaration. Surfaced as a focused diagnostic.
    ArityMismatch {
        expected_params: usize,
        found_params: usize,
    },
    /// The expected type is not a function shape (no `fn(...)` directly
    /// or via `&`/`&mut`), or some parameters could not be bound. Callers
    /// fall through to the generic bare-reference diagnostic.
    NotApplicable,
}

/// The literal's source text when it denotes an integer — the shape whose type
/// is settled by defaulting to `i32` rather than by a coercion.
pub(super) fn int_literal_repr(lit: &ast::LiteralExpr) -> Option<&str> {
    match &lit.value {
        Literal::Number(repr) => util::integer_digits(repr),
        _ => None,
    }
}

/// Whether `expr` is a literal that names its own type — a named struct literal
/// or a range — and so takes only its type arguments from the type expected of
/// it.
fn names_its_type(expr: &Expr) -> bool {
    matches!(expr, Expr::Range(_)) || matches!(expr, Expr::StructLiteral(lit) if lit.name.is_some())
}

/// The literal `-NUM` negates, which both range checks read as one literal so
/// the boundary is the signed minimum.
pub(super) fn negated_literal(unary: &ast::UnaryExpr) -> Option<&ast::LiteralExpr> {
    match (&unary.op, &unary.expr) {
        (ast::UnaryOp::Neg, Expr::Literal(lit)) => Some(lit),
        _ => None,
    }
}

/// How a subscript is being used, which decides the indexing trait it selects:
/// `&mut xs[i]` reaches the element through `IndexRefMut` so the mutability rides
/// on the signature, while every other position reads it shared.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexAccess {
    /// `xs[i]` — value semantics hand back a copy, through `IndexValue`.
    Value,
    /// `&xs[i]` — `IndexRef` aliases the element in place.
    Shared,
    /// `&mut xs[i]` — `IndexRefMut` carries the mutability in its signature.
    Mutable,
}

impl IndexAccess {
    /// Which impls may serve it, and so which keys a literal may take.
    fn keyed(self) -> KeyedAccess {
        match self {
            Self::Value | Self::Shared => KeyedAccess::Read,
            Self::Mutable => KeyedAccess::Write,
        }
    }
}

/// Per spread base in an anonymous literal: whether it is a key-value map, and
/// (for a plain struct base) its defining module plus field list
/// `(name, concrete type, declared index, visibility)`.
type BaseSpreadInfo = (bool, Option<(StructDef, Vec<(String, TypeId, u32)>)>);

/// One field of an anonymous composition's union, and where its value comes from.
pub(super) struct UnionField {
    pub(super) name: String,
    pub(super) type_id: TypeId,
    pub(super) source: UnionSource,
}

/// Where a composed union field's value is read from.
#[derive(Clone, Copy)]
pub(super) enum UnionSource {
    /// An explicit `name: value` field, by index into `struct_lit.fields`.
    Explicit(usize),
    /// A spread base's field: `spread_base_types[base_idx].field_index`.
    Base { base_idx: usize, field_index: u32 },
}

/// The selected indexing impl's key type must be the one the index expression
/// was elaborated against: both sides ask the same question, so a disagreement
/// means one of them changed. This used to be *repaired* by resolving the index
/// a second time, elaborating one AST node twice.
fn debug_assert_key_matches(impl_key: Option<TypeId>, elaborated: TypeId) {
    if let Some(key) = impl_key {
        debug_assert_eq!(
            key, elaborated,
            "indexing impl selected for a key type the index was not elaborated against"
        );
    }
}

/// Peel references off `type_id` and, if it names a struct, return its
/// `(name, defining module, type arguments)`. Shared by the resolve and reify
/// spread-field projections so both classify a base identically.
pub(super) fn peel_to_struct(tt: &TypeTable, type_id: TypeId) -> Option<(StructDef, Vec<TypeId>)> {
    let peeled = tt.peel_refs(type_id);
    match tt.get(peeled) {
        // An anonymous shape names no declaration, so the head is what
        // answers for it — a `DefId` would drop the whole anon-composition
        // path on the floor.
        ResolvedType::Struct { def, type_args } => Some((*def, type_args.clone())),
        _ => None,
    }
}

/// What a `..base` spread of a `type_id` value reads: the struct, through any
/// references, and its `(name, concrete type, declared index)` fields. Resolve
/// and reify both plan the union from it, so the two agree on the shape.
pub(super) fn spread_fields(
    tysys: &TypeSystem,
    lookup: &TypeLookup<'_>,
    type_id: TypeId,
) -> Option<(StructDef, Vec<(String, TypeId, u32)>)> {
    let (head, type_args) = peel_to_struct(&tysys.type_table.borrow(), type_id)?;
    let info = lookup.struct_fields_of_head(head)?;
    let subst = tysys
        .type_table
        .borrow()
        .bind_params(&info.type_param_type_ids, &type_args);
    let fields = info
        .fields
        .iter()
        .enumerate()
        .map(|(i, (name, ty, _))| {
            let concrete = tysys
                .type_table
                .borrow_mut()
                .substitute_type_params(*ty, &subst);
            (name.clone(), concrete, i as u32)
        })
        .collect();
    Some((head, fields))
}

/// The union field plan for anonymous composition `{ ..a, field: v, ..b }`:
/// members in source order, last contributor winning a name collision but
/// keeping the first-occurrence position. Shared by resolve and reify so both
/// agree on the shape. `base_field_lists[i]` is `(name, type, declared index)`.
pub(super) fn compose_union_plan(
    struct_lit: &ast::StructLiteralExpr,
    base_field_lists: &[Vec<(String, TypeId, u32)>],
    explicit_field_types: &[TypeId],
) -> Vec<UnionField> {
    // `IndexMap::insert` keeps an existing key's position and updates its value,
    // giving first-occurrence order with last-contributor value/source.
    let mut merged: IndexMap<String, UnionField> = IndexMap::default();
    let mut apply = |name: String, type_id: TypeId, source: UnionSource| {
        merged.insert(
            name.clone(),
            UnionField {
                name,
                type_id,
                source,
            },
        );
    };

    for member in struct_lit.members() {
        match member {
            ast::LiteralMember::Spread(si, _) => {
                for (fname, fty, fidx) in &base_field_lists[si] {
                    apply(
                        fname.clone(),
                        *fty,
                        UnionSource::Base {
                            base_idx: si,
                            field_index: *fidx,
                        },
                    );
                }
            }
            ast::LiteralMember::Field(pos, field) => {
                apply(
                    field.name.clone(),
                    explicit_field_types[pos],
                    UnionSource::Explicit(pos),
                );
            }
        }
    }
    merged.into_values().collect()
}

/// What retargeting a branch tail touches: the numeric literals that adopt the
/// type, and the nested `if` / `match` nodes whose recorded type reify reads
/// back as their result, so it has to follow. `contextual` holds the other
/// literal tails, which only resolving again under the type can retype.
#[derive(Default)]
struct LiteralTails<'a> {
    literals: Vec<&'a ast::Expr>,
    contextual: Vec<&'a ast::Expr>,
    branches: Vec<AstId>,
}

/// The type a branching expression's branches settled on. `literal_awaits`: a
/// branch of literals took it from its siblings, and is to be resolved again
/// under it.
struct Settled {
    result: TypeId,
    literal_awaits: bool,
}

/// What a branch yields its value from: a match arm or `break` value is an
/// expression, an `if` half or a labeled block's tail a block.
#[derive(Clone, Copy)]
enum BranchBody<'a> {
    Expr(&'a ast::Expr),
    Block(&'a ast::Block),
}

/// Whether every value `body` can yield is written as a literal, through
/// nested blocks, `if`s and `match`es: a branch that takes its type from its
/// siblings, by its text alone.
fn is_literal_tailed(body: BranchBody<'_>) -> bool {
    let tail_is_literal_tailed = |stmt: Option<&ast::Stmt>| match stmt {
        Some(ast::Stmt::Expr(e)) => is_literal_tailed(BranchBody::Expr(&e.expr)),
        Some(ast::Stmt::If(if_expr)) => is_if_literal_tailed(if_expr),
        Some(ast::Stmt::Match(match_expr)) => is_match_literal_tailed(match_expr),
        _ => false,
    };
    match body {
        BranchBody::Block(block) => tail_is_literal_tailed(block.stmts.last()),
        BranchBody::Expr(ast::Expr::Block(block)) => tail_is_literal_tailed(block.stmts.last()),
        BranchBody::Expr(ast::Expr::If(if_expr)) => is_if_literal_tailed(if_expr),
        BranchBody::Expr(ast::Expr::Match(match_expr)) => is_match_literal_tailed(match_expr),
        BranchBody::Expr(expr) => is_literal_expr(expr) || is_numeric_literal_expr(expr),
    }
}

fn is_if_literal_tailed(if_expr: &IfExpr) -> bool {
    if_expr.else_block.as_ref().is_some_and(|else_block| {
        is_literal_tailed(BranchBody::Block(&if_expr.then_block))
            && is_literal_tailed(BranchBody::Block(else_block))
    })
}

fn is_match_literal_tailed(match_expr: &ast::MatchExpr) -> bool {
    match_expr
        .arms
        .iter()
        .all(|arm| is_literal_tailed(BranchBody::Expr(&arm.body)))
}

/// Whether some of `bodies` take their type from the others by their text:
/// a first pass then types those literals by nothing, so what it reports is
/// not yet what the program means.
fn mixes_literal_branches<'a>(bodies: impl IntoIterator<Item = BranchBody<'a>>) -> bool {
    let (mut literal, mut other) = (false, false);
    for body in bodies {
        if is_literal_tailed(body) {
            literal = true;
        } else {
            other = true;
        }
    }
    literal && other
}

/// Whether a branch already produces `target`; `never` fits any of them.
fn agrees_with_target(ty: TypeId, target: TypeId) -> bool {
    ty == target || ty == TypeTable::NEVER
}

/// The reason a cast naming a resource is refused: an extern handle is no
/// number, and only a type pattern moves it down the `extends` chain.
fn handle_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let is_affine_handle = |ty| tt.is_resource_object(tt.representation_head(ty));
    if is_affine_handle(source) != is_affine_handle(target) {
        return Some(
            "an affine resource converts to no other type; `ResourceId::of(&r)` reads its identity"
                .to_string(),
        );
    }
    match (tt.is_extern_handle(source), tt.is_extern_handle(target)) {
        (false, false) => None,
        (true, true) if tt.resource_join(source, target) == Some(target) => None,
        (true, true) if tt.is_resource_narrowing(source, target) => {
            Some("`as` only upcasts a handle; a type pattern narrows one".to_string())
        }
        (true, true) => Some("neither resource extends the other".to_string()),
        (true, false) | (false, true) => Some(
            "an extern handle converts to no other type; `backed_by` makes one of a guest value"
                .to_string(),
        ),
    }
}

/// The reason a cast to or from a cell is refused: a cell cast from a place
/// would alias it, and one cast to a reference would outlive its `&mut`.
fn cell_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    (tt.is_cell(source) || tt.is_cell(target)).then(|| {
        "a cell converts to no other type and from none; `Shared::new(value)` makes one, and \
         `*c` reads what it holds"
            .to_string()
    })
}

/// The reason Rust's `as` refuses a cast between scalars, which Wado refuses
/// too: nothing casts to `bool`, a `bool` casts to no float, and an enum casts
/// to no number and from none.
fn scalar_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let is_number = |id| tt.is_numeric(id) || tt.is_half(id) || tt.is_wide_int(id);
    let enum_name = |id| {
        matches!(
            tt.get(tt.representation_head(id)),
            ResolvedType::Enum { .. }
        )
        .then(|| tt.name(id))
    };
    if tt.representation_head(target) == TypeTable::BOOL {
        return Some("nothing casts to `bool`; compare instead, as `x != 0`".to_string());
    }
    if tt.representation_head(source) == TypeTable::BOOL
        && is_number(target)
        && !tt.is_integer(target)
        && !tt.is_wide_int(target)
    {
        return Some("a `bool` casts only to an integer type".to_string());
    }
    if let Some(name) = enum_name(source)
        && is_number(target)
    {
        return Some(format!(
            "an enum casts to no number; `ReflectEnum::<{name}>::discriminant` reads its tag"
        ));
    }
    if let Some(name) = enum_name(target)
        && is_number(source)
    {
        return Some(format!(
            "a number casts to no enum; `ReflectEnum::<{name}>::from_discriminant` finds its case"
        ));
    }
    None
}

/// Whether a cast from or to `id` has nothing to judge: a diverging operand
/// yields no value, and an error was already reported.
fn imposes_no_representation(tt: &TypeTable, id: TypeId) -> bool {
    matches!(
        tt.get(tt.representation_head(id)),
        ResolvedType::Never | ResolvedType::Error | ResolvedType::Unknown
    )
}

/// The reason a cast with a type parameter or a projection on either side is
/// refused: only a newtype step its bounds prove holds for every type that
/// settles it, and nothing judges the cast again once one does.
fn unsettled_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let unsettled = |id| tt.representation_awaits_substitution(id);
    (unsettled(source) || unsettled(target)).then(|| {
        "a generic type casts only where a `ReflectNewtype` bound makes the cast a newtype step"
            .to_string()
    })
}

/// The reason a cast from `i128` / `u128` is refused: one converts only to a
/// number, which reify lowers (`lower_int128_source_cast`). A `char` target is
/// [`char_cast_hint`]'s to answer.
fn wide_int_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let reaches = tt.is_wide_int(target)
        || tt.is_numeric(target)
        || tt.is_half(target)
        || tt.representation_head(target) == TypeTable::CHAR;
    (tt.is_wide_int(source) && !reaches)
        .then(|| "i128/u128 can only be cast to numeric types".to_string())
}

/// The reason a cast to or from `char` is refused: only a `u8` is always a
/// Unicode scalar value, and a `char` converts only to its code point.
fn char_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let (source, target) = (
        tt.representation_head(source),
        tt.representation_head(target),
    );
    if target == TypeTable::CHAR && source != TypeTable::CHAR && source != TypeTable::U8 {
        return Some(
            "convert to u32, then use char::from_u32() for a scalar value, or char::try_from() for one that may not be"
                .to_string(),
        );
    }
    let integer_target = tt.is_integer(target) || tt.is_wide_int(target);
    (source == TypeTable::CHAR && target != TypeTable::CHAR && !integer_target)
        .then(|| "char can only be cast to integer types".to_string())
}

/// Whether the reference `id` is `&mut`, and its referent.
fn reference_parts(tt: &TypeTable, id: TypeId) -> Option<(bool, TypeId)> {
    match tt.get(tt.representation_head(id)) {
        ResolvedType::Ref(referent) => Some((false, *referent)),
        ResolvedType::MutRef(referent) => Some((true, *referent)),
        _ => None,
    }
}

/// The reason a cast to a reference is refused: only a reference converts to
/// one, whose referent it already is, and `&mut` narrows to `&`. A cast to
/// anything else reads through its operand's references first.
fn ref_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    let (to_mut, to) = reference_parts(tt, target)?;
    match reference_parts(tt, source) {
        Some((false, _)) if to_mut => {
            Some("`as` narrows `&mut` to `&`, never the reverse".to_string())
        }
        Some((_, from)) => representation_refusal(tt, from, to),
        None => Some("only a reference converts to a reference".to_string()),
    }
}

/// A function type's parts, borrowed from the table.
struct FnParts<'a> {
    is_mut: bool,
    params: &'a [TypeId],
    return_type: TypeId,
    effects: &'a [EffectRef],
}

fn fn_parts(tt: &TypeTable, id: TypeId) -> Option<FnParts<'_>> {
    match tt.get(tt.representation_head(id)) {
        ResolvedType::Function {
            is_mut,
            params,
            return_type,
            effects,
        } => Some(FnParts {
            is_mut: *is_mut,
            params,
            return_type: *return_type,
            effects,
        }),
        _ => None,
    }
}

/// The reason a cast naming a function type is refused, or `None` where it
/// names none or is a newtype step. A type parameter is not known to be a
/// function type, so a function never casts to one.
fn fn_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    match (fn_parts(tt, source), fn_parts(tt, target)) {
        (None, None) => None,
        (Some(from), Some(to)) => fn_step_refusal(tt, &from, &to, true),
        _ => Some("a function converts only to a function type".to_string()),
    }
}

/// Why a value of function type `from` is not one of `to`: every parameter
/// and the return type must differ only by newtype steps. `widening` also
/// admits `fn` to `fn mut` and added effects, which a cast may do but a
/// function type nested in a signature may not.
fn fn_step_refusal(
    tt: &TypeTable,
    from: &FnParts<'_>,
    to: &FnParts<'_>,
    widening: bool,
) -> Option<String> {
    if from.params.len() != to.params.len() {
        return Some("the function types take different numbers of parameters".to_string());
    }
    if from.is_mut != to.is_mut {
        if !widening {
            return Some("one function type is `fn mut` and the other `fn`".to_string());
        }
        if from.is_mut {
            return Some("`as` widens `fn` to `fn mut`, never the reverse".to_string());
        }
    }
    // A variable is a row the effect check solves and bounds there.
    let missing = |a: &[EffectRef], b: &[EffectRef]| {
        if a.iter().chain(b).any(EffectRef::is_var) {
            return None;
        }
        a.iter().find(|e| !b.contains(e)).cloned()
    };
    let unmatched = if widening {
        missing(from.effects, to.effects).map(|dropped| (dropped, "`as` cannot drop the effect"))
    } else {
        missing(from.effects, to.effects)
            .or_else(|| missing(to.effects, from.effects))
            .map(|effect| (effect, "only one function type has the effect"))
    };
    if let Some((effect, reason)) = unmatched {
        let ambiguous = from
            .effects
            .iter()
            .chain(to.effects)
            .any(|other| other.name() == effect.name() && *other != effect);
        return Some(format!("{reason} `{}`", effect.display_name(ambiguous)));
    }
    from.params
        .iter()
        .zip(to.params)
        .enumerate()
        .find_map(|(index, (&a, &b))| {
            representation_refusal(tt, a, b)
                .map(|reason| format!("parameter {}: {reason}", index + 1))
        })
        .or_else(|| {
            representation_refusal(tt, from.return_type, to.return_type)
                .map(|reason| format!("the return type: {reason}"))
        })
}

/// Why a value of `a` is not a value of `b` as it stands: the two must differ
/// only by newtype steps, at the top, under a reference, or inside a function
/// type that is otherwise identical.
fn representation_refusal(tt: &TypeTable, a: TypeId, b: TypeId) -> Option<String> {
    if tt.share_common_base(a, b) {
        return None;
    }
    if let (Some(from), Some(to)) = (fn_parts(tt, a), fn_parts(tt, b)) {
        return fn_step_refusal(tt, &from, &to, false);
    }
    match (
        tt.get(tt.representation_head(a)),
        tt.get(tt.representation_head(b)),
    ) {
        (ResolvedType::Ref(x), ResolvedType::Ref(y))
        | (ResolvedType::MutRef(x), ResolvedType::MutRef(y)) => representation_refusal(tt, *x, *y),
        _ => Some(format!(
            "`{}` and `{}` {SHARE_NO_REPRESENTATION}",
            tt.name(a),
            tt.name(b)
        )),
    }
}

const SHARE_NO_REPRESENTATION: &str =
    "share no representation; `as` reinterprets only across a newtype boundary";

/// The reason a cast naming an aggregate is refused: `as` between aggregates
/// is only ever a newtype step, which shares a base.
fn aggregate_cast_hint(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<String> {
    // `i128` / `u128` are stored as structs but are scalars to `as`; the
    // wide-int rules judge them.
    let is_aggregate = |id| {
        !tt.is_wide_int(id)
            && matches!(
                tt.get(tt.representation_head(id)),
                ResolvedType::Struct { .. } | ResolvedType::Tuple(_) | ResolvedType::Variant { .. }
            )
    };
    // Only a settled scalar is known to share nothing with an aggregate: a
    // parameter is judged by its bounds (`unsettled_cast_hint`).
    let source_is_scalar = matches!(
        tt.get(tt.representation_head(source)),
        ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
    );
    if !(is_aggregate(source) || (source_is_scalar && is_aggregate(target))) {
        return None;
    }
    Some(match slice_list_conversion(tt, source, target) {
        Some(method) => {
            format!("a slice is a view and a `List` owns its elements; use `.{method}()` instead")
        }
        None => format!("the two types {SHARE_NO_REPRESENTATION}"),
    })
}

/// The method replacing a rejected `Slice<T>` ↔ `List<T>` cast.
fn slice_list_conversion(tt: &TypeTable, source: TypeId, target: TypeId) -> Option<&'static str> {
    let slice_elem = |id| match tt.get(tt.representation_head(id)) {
        ResolvedType::Struct {
            def: StructDef::Decl(def),
            type_args,
        } if tt.is_compiler_item(*def, CompilerItem::Slice) && type_args.len() == 1 => {
            Some(type_args[0])
        }
        _ => None,
    };
    let list_elem = |id| tt.as_list(tt.representation_head(id));
    let same = |a: Option<TypeId>, b: Option<TypeId>| a.is_some() && a == b;
    if same(slice_elem(source), list_elem(target)) {
        Some("to_list")
    } else if same(slice_elem(target), list_elem(source)) {
        Some("as_slice")
    } else {
        None
    }
}

/// A struct-literal field as the body walk knows it: the name it was written
/// under, its declared position, and the type its value resolved to.
pub(super) struct ResolvedField {
    name: String,
    type_id: TypeId,
    field_index: u32,
    /// Where the value was written, for a diagnostic that names this field.
    span: Span,
}

/// Pair each written field with the declared type of its slot. `fields` is
/// neither ordered nor complete, so the index decides and the name confirms it.
fn declared_pairs<'a>(
    fields: &'a [ResolvedField],
    declared: &'a [TypeId],
    declared_names: &'a [&'a str],
) -> impl Iterator<Item = (&'a ResolvedField, TypeId)> {
    debug_assert_eq!(declared.len(), declared_names.len());
    fields.iter().filter_map(|field| {
        let slot = field.field_index as usize;
        if declared_names.get(slot) != Some(&field.name.as_str()) {
            return None;
        }
        declared.get(slot).map(|&type_id| (field, type_id))
    })
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Resolve an AST expression to its TIR form. Records the resolved
    /// [`TypeId`] in [`super::sem::TypeAnnotations::expression_types`]
    /// before returning so reify can read the type without re-running
    /// inference. All sub-expression recursion routes back through this
    /// entry point, so every visited [`AstId`] leaves an annotation —
    /// including operands of binary ops, call arguments, and trailing
    /// block values.
    pub(super) fn resolve_expr(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let ast_id = expr.id();
        // A travelled walk covers one module's nodes, so the ambient reads
        // under it and the node's own home agree. Splicing a caller's AST into
        // a default would break that, and this is where it would show.
        debug_assert!(
            self.annotate_ctx
                .resolving_home
                .as_ref()
                .is_none_or(|home| *home == self.home_module(ast_id)),
            "a node written in another module reached a travelled walk"
        );
        let expected_type = expected_type.map(|t| self.apply_infer_holes(t));
        let reads = self.tysys.type_table.borrow().effect_vars_read();
        let type_id = if self
            .annotate_ctx
            .question_mark_operand
            .is_some_and(|operand| operand != ast_id)
        {
            util::replaced(
                self,
                |e| &mut e.annotate_ctx.question_mark_operand,
                None,
                |this| this.resolve_expr_inner(expr, ctx, expected_type),
            )
            .0
        } else {
            self.resolve_expr_inner(expr, ctx, expected_type)
        };
        if self.tysys.type_table.borrow().effect_vars_read() > reads {
            let closing = RowClosing {
                span: expr.span(),
                module: self.home_module(ast_id).source_path(),
            };
            self.tysys
                .type_table
                .borrow_mut()
                .close_effect_rows_read_since(reads, &closing);
        }
        self.record_expression_type(ast_id, type_id);
        if matches!(
            expr,
            Expr::Call(_)
                | Expr::TaggedTemplate(_)
                | Expr::MethodCall(_)
                | Expr::StaticMethodCall(_)
        ) {
            self.solve_call_rows(expr);
        }
        type_id
    }

    /// Resolve an expression standing in condition position, which must be
    /// `bool`: nothing but `!` coerces to it.
    pub(super) fn resolve_condition_expr(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let type_id = self.resolve_expr(expr, ctx, Some(TypeTable::BOOL));
        if admits_condition(type_id) {
            return type_id;
        }
        let (expected, found) = self
            .tysys
            .type_table
            .borrow()
            .names_for_mismatch(TypeTable::BOOL, type_id);
        let _ = self.emit(TypeError::TypeMismatch {
            expected,
            found,
            span: expr.span(),
        });
        TypeTable::BOOL
    }

    fn resolve_expr_inner(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // Power-assert capture hook. While `desugar_assert` is resolving
        // an assert condition, the scanner-flagged sub-expressions are
        // extracted into `let $vK = <resolved>;` bindings and replaced
        // with `Local($vK)`. Common case (no assert in flight): a
        // single `Option` discriminant check, so the cost on the hot
        // path is negligible. See `elaborator/assert.rs` for the design.
        if let Some(cap_ctx) = ctx.assert_capture_ctx.as_ref() {
            let ast_id = expr.id();
            if let Some(slot_idx) = cap_ctx.slot_for(ast_id) {
                return self.resolve_with_assert_capture(
                    ast_id,
                    slot_idx,
                    expr,
                    ctx,
                    expected_type,
                );
            }
        }

        // Compound-assign once-eval hook (see `compound_hoist_types`).
        if !ctx.compound_hoist_types.is_empty()
            && let Some(&type_id) = ctx.compound_hoist_types.get(&expr.id())
        {
            return type_id;
        }

        if let Some(target_type) = expected_type
            && let Some(coerced) = self
                .defer_literal_at_var(expr, target_type)
                .or_else(|| self.try_coerce(expr, ctx, target_type))
        {
            return coerced;
        }

        // Main expression dispatch
        match expr {
            Expr::Literal(lit) => self.resolve_literal(lit, expected_type),
            Expr::Ident(ident) => self.resolve_ident(ident, ctx, expected_type),
            Expr::Binary(binary) => self.resolve_binary(binary, ctx, expected_type),
            Expr::Unary(unary) => self.resolve_unary(unary, ctx, expected_type),
            Expr::Assign(assign) => self.resolve_assign(assign, ctx),
            Expr::TupleComprehension(comp) => self.resolve_tuple_comprehension(comp, ctx),
            Expr::Call(call) => {
                let ctx = &mut ctx.scoping_subscripts(None, &call.args);
                let type_id = self.resolve_call(call, ctx, expected_type);
                // A case holds its payload past the expression, so no point is
                // late enough to store one back.
                let constructs_case = self.sem.types.wrapped_cases.contains_key(&call.id)
                    || matches!(&call.callee, Expr::Ident(ident)
                        if self.sem.types.case_owners.contains_key(&ident.id));
                if constructs_case {
                    for index in scoped_subscripts(None, &call.args) {
                        self.refuse_unscoped_element(index);
                    }
                }
                type_id
            }
            Expr::MethodCall(method_call) => {
                let ctx =
                    &mut ctx.scoping_subscripts(Some(&method_call.receiver), &method_call.args);
                self.resolve_method_call(method_call, ctx, expected_type)
            }
            Expr::StaticMethodCall(static_call) => {
                let ctx = &mut ctx.scoping_subscripts(None, &static_call.args);
                self.resolve_static_method_call(static_call, ctx, expected_type)
            }
            Expr::FieldAccess(field_access) => {
                self.resolve_field_access(field_access, ctx, expected_type)
            }
            Expr::Index(index) => {
                let access = if ctx.mut_place_subscripts.contains(&index.id) {
                    IndexAccess::Mutable
                } else {
                    IndexAccess::Value
                };
                self.resolve_index(index, ctx, access, expected_type)
            }
            Expr::Block(block) => {
                // Walk the block for its facts; reify rebuilds the `Block`
                // node. Read the overall type from `expression_types` (AST
                // level) via the shared block-result rule so a trailing
                // `if/else` propagates its branch-agreed type, not `Unit`.
                self.resolve_block_value(block, ctx, expected_type);
                self.ast_block_result_type(block)
            }
            Expr::If(if_expr) => self.resolve_if_expr(if_expr, ctx, expected_type),
            Expr::Match(match_expr) => self.resolve_match_expr(match_expr, ctx, expected_type),
            Expr::Closure(closure) => self.resolve_closure(closure, ctx, expected_type),
            Expr::TemplateString(template) => self.resolve_template_string(template, ctx),
            Expr::TaggedTemplate(tagged) => {
                self.resolve_tagged_template(tagged, ctx, expected_type)
            }
            Expr::Cast(cast) => self.resolve_cast(cast, ctx, expected_type),
            Expr::StructLiteral(struct_lit) => {
                self.resolve_struct_literal(struct_lit, ctx, expected_type)
            }
            Expr::CompoundAssign(compound) => self.resolve_compound_assign(compound, ctx),
            Expr::ComparisonChain(chain) => self.desugar_comparison_chain(chain, ctx),
            Expr::TupleLiteral(tuple_lit) => {
                self.resolve_tuple_literal(tuple_lit, ctx, expected_type)
            }
            Expr::LabeledBlock(lb) => {
                let bodies = break_values(&lb.block, &lb.label)
                    .into_iter()
                    .map(BranchBody::Expr)
                    .chain(std::iter::once(BranchBody::Block(&lb.block)));
                let literal_mix = mixes_literal_branches(bodies);
                self.resolve_branching(expected_type, literal_mix, |this, expected| {
                    let overlays_before = this.tuple_overlay_counts();
                    let mut frame = ctx.enter_labeled_block(lb.label.clone(), expected);
                    // The trailing statement is a branch beside the `break`s.
                    this.resolve_block_value(&lb.block, &mut frame, expected);
                    let target = frame.finish();

                    // Reify rebuilds the `LabeledBlock` from the AST, re-running
                    // the same unification; project only the result type.
                    let settled = this.unify_labeled_block(
                        lb,
                        &target.break_types,
                        expected,
                        &overlays_before,
                    );
                    let mut branches: Vec<TypeId> =
                        target.break_types.iter().map(|&(_, t)| t).collect();
                    branches.push(this.labeled_block_tail_type(lb));
                    (settled, branches)
                })
            }
            Expr::Matches(m) => self.desugar_matches_expr(m, ctx, expected_type),
            Expr::Spread(..) => {
                panic!("Spread expression should only appear inside TupleLiteral handling")
            }
            Expr::TryOp(qm) => self.resolve_question_mark(qm, ctx, expected_type),
            Expr::Range(range) => self.resolve_range(range, ctx, expected_type),
            Expr::WithHandler(w) => self.resolve_with_handler(w, ctx, expected_type),
            // Parser error-recovery placeholder: the syntax error was already
            // reported, so resolve to the error type to suppress cascades.
            Expr::Error(_e) => TypeTable::ERROR,
        }
    }

    /// The expectation a branching expression takes as its result type: one
    /// still holding an inference variable, or still unknown (an unannotated
    /// closure's return), is for its branches to answer.
    pub(super) fn settled_result_expectation(
        &self,
        expected_type: Option<TypeId>,
    ) -> Option<TypeId> {
        expected_type.filter(|&t| {
            !self.type_has_infer_hole(t) && !self.tysys.type_table.borrow().is_indefinite(t)
        })
    }

    /// Whether a branch's type waits on its siblings: one still unresolved,
    /// or one carrying an inference variable the branches are to answer.
    fn is_undecided_branch(&self, branch: TypeId) -> bool {
        self.branch_decidedness(branch) != Decidedness::Decided
    }

    /// The type of a labeled block expression: its `break` values and its
    /// fall-through tail unified into one, every disagreement reported.
    fn unify_labeled_block(
        &mut self,
        lb: &LabeledBlockExpr,
        breaks: &[(Option<AstId>, TypeId)],
        expected_type: Option<TypeId>,
        overlays_before: &IndexMap<AstId, usize>,
    ) -> Settled {
        let expected_type = self.settled_result_expectation(expected_type);
        let mut tail_type = self.labeled_block_tail_type(lb);
        let mut breaks = breaks.to_vec();
        let mut literal_awaits = false;
        if expected_type.is_none() {
            (tail_type, literal_awaits) =
                self.retarget_labeled_literals(lb, &mut breaks, tail_type, overlays_before);
        }
        let mut branch_types: Vec<TypeId> = breaks
            .iter()
            .map(|&(_, ty)| ty)
            .chain(std::iter::once(tail_type))
            .collect();
        self.settle_branch_holes(&mut branch_types, expected_type);
        let result_type = expected_type
            .or_else(|| self.agreed_branch_type(&branch_types))
            .unwrap_or_else(|| self.tysys.representative_branch_type(&branch_types));

        self.report_unresolved_null_breaks(result_type, &lb.block, &lb.label);

        let branches: Vec<(TypeId, Span)> = branch_types
            .into_iter()
            .filter(|&branch_type| branch_type != TypeTable::NEVER)
            .map(|branch_type| (branch_type, lb.span))
            .collect();
        self.check_branch_types(expected_type, result_type, &branches);
        Settled {
            result: result_type,
            literal_awaits,
        }
    }

    /// Give the literal branches of a labeled block the type a sibling fixed,
    /// as [`Self::if_branch_types`] does for an `if`. A `break` with no value
    /// yields `()`, which fixes no literal's type. The type a value fixes is
    /// the one its `break` recorded, since a value inside a tuple for-of has
    /// its facts in that loop's element overlays by now. A retargeted value
    /// updates every record of it in `breaks`. Returns the tail's type, and
    /// whether a literal branch awaits resolving again under the fixed type.
    fn retarget_labeled_literals(
        &mut self,
        lb: &LabeledBlockExpr,
        breaks: &mut [(Option<AstId>, TypeId)],
        tail_type: TypeId,
        overlays_before: &IndexMap<AstId, usize>,
    ) -> (TypeId, bool) {
        let values: Vec<&ast::Expr> = break_values(&lb.block, &lb.label)
            .into_iter()
            .filter(|v| breaks.iter().any(|&(id, _)| id == Some(v.id())))
            .collect();
        let tail = BranchBody::Block(&lb.block);
        let tail_is_literal =
            tail_type != TypeTable::NEVER && self.is_literal_branch(tail, tail_type);
        let fixed = breaks
            .iter()
            .filter_map(|&(id, ty)| {
                let value = values.iter().find(|v| Some(v.id()) == id)?;
                (!self.is_literal_branch(BranchBody::Expr(value), ty)).then_some(ty)
            })
            .chain((!tail_is_literal).then_some(tail_type))
            .find(|&t| t != TypeTable::NEVER && !self.is_undecided_branch(t));
        let Some(target) = fixed else {
            return (tail_type, false);
        };
        let mut awaits = false;
        for &value in &values {
            let body = BranchBody::Expr(value);
            // A value unrolled per element retargets in every element or in
            // none: its records carry one type, and an element left on its own
            // must keep the mismatch it is reported by.
            let mut retargets = true;
            self.in_each_store_of(value.id(), overlays_before, |this| {
                retargets &= this.branch_literal_tails(body, target).is_some();
            });
            if !retargets {
                continue;
            }
            let mut retargeted = None;
            self.in_each_store_of(value.id(), overlays_before, |this| {
                retargeted = this
                    .coerce_numeric_literal_tail(body, target)
                    .or(retargeted);
            });
            let recorded = breaks
                .iter()
                .find(|&&(id, _)| id == Some(value.id()))
                .map(|&(_, ty)| ty)
                .expect("`values` holds only the values `breaks` records");
            let retyped = match retargeted {
                Some(retargeted) => retargeted,
                None if self.literal_branch_awaits(body, recorded, target) => {
                    awaits = true;
                    target
                }
                None => continue,
            };
            for (id, ty) in breaks.iter_mut() {
                if *id == Some(value.id()) {
                    *ty = retyped;
                }
            }
        }
        if !tail_is_literal {
            return (tail_type, awaits);
        }
        if let Some(retargeted) = self.coerce_numeric_literal_tail(tail, target) {
            return (retargeted, awaits);
        }
        if self.literal_branch_awaits(tail, tail_type, target) {
            return (target, true);
        }
        (tail_type, awaits)
    }

    /// Run `f` with each set of body facts that records `id` installed as the
    /// current one: the walk's own, and the element overlays of every tuple
    /// for-of instantiated since `overlays_before` was counted. An unrolled
    /// loop peels its elements' facts off the walk's, so a node inside one is
    /// read and recorded there, once per element. An instantiation counted
    /// before belongs to another walk of the same source, an earlier element
    /// of a loop around this one.
    fn in_each_store_of(
        &mut self,
        id: AstId,
        overlays_before: &IndexMap<AstId, usize>,
        mut f: impl FnMut(&mut Self),
    ) {
        if self.sem.types.expression_types.contains_key(&id) {
            f(self);
        }
        let loops: Vec<AstId> = self.sem.types.tuple_overlays.keys().copied().collect();
        for key in loops {
            let instantiations = self.sem.types.tuple_overlays[&key].len();
            for inst in overlays_before.get(&key).copied().unwrap_or(0)..instantiations {
                for elem in 0..self.sem.types.tuple_overlays[&key][inst].len() {
                    let element = &mut self.sem.types.tuple_overlays[&key][inst][elem];
                    if !element.expression_types.contains_key(&id) {
                        continue;
                    }
                    let mut facts = std::mem::take(element);
                    std::mem::swap(&mut self.sem.types.body, &mut facts);
                    f(self);
                    std::mem::swap(&mut self.sem.types.body, &mut facts);
                    self.sem.types.tuple_overlays[&key][inst][elem] = facts;
                }
            }
        }
    }

    /// How many instantiations each tuple for-of has recorded so far, which
    /// [`Self::in_each_store_of`] takes as the walks a later one is not.
    fn tuple_overlay_counts(&self) -> IndexMap<AstId, usize> {
        self.sem
            .types
            .tuple_overlays
            .iter()
            .map(|(key, instantiations)| (*key, instantiations.len()))
            .collect()
    }

    /// What the path reaching the block's end yields, or `never` when no path
    /// does. A trailing `loop` left only by `break label` reaches no tail. A
    /// trailing value no path reaches is still the block's value, as a dead
    /// tail is an `if` arm's, so it answers to the block's type all the same.
    fn labeled_block_tail_type(&self, lb: &LabeledBlockExpr) -> TypeId {
        if !self.ast_block_always_exits(&lb.block)
            || matches!(lb.block.stmts.last(), Some(ast::Stmt::Expr(_)))
        {
            self.ast_block_result_type(&lb.block)
        } else {
            TypeTable::NEVER
        }
    }

    /// Range-check an integer literal against the `i32` it defaults to, the
    /// boundary chosen by `negated` — `-NUM` is one literal, so `-2147483648`
    /// fits where the bare `2147483648` does not.
    ///
    /// Only the defaulted case. An expectation no coercion took is a type the
    /// literal cannot be, reported as a mismatch, or a variable a call's
    /// inference answers and then re-coerces the literal to, checking the range
    /// against the type it lands on.
    pub(super) fn check_default_int_literal(&self, repr: &str, negated: bool, span: Span) {
        let Some(value) = self.check_int_literal_parses(repr, span) else {
            return;
        };
        let message = util::int_literal_range_error(
            value,
            negated,
            repr,
            TypeTable::I32,
            &self.tysys.type_table.borrow(),
        );
        if let Some(message) = message {
            let _ = self.emit(TypeError::InvalidLiteral { message, span });
        }
    }

    /// The type a cast to `target` gives its operand where the operand is a
    /// numeric literal, bare or negated, that can take one: an integer literal
    /// any numeric type, a float literal any float type. A newtype target
    /// gives its representation, and `char` gives `u8`. A byte literal is a
    /// `u8` of its own, so `None`.
    fn cast_literal_type(&self, operand: &Expr, target: TypeId) -> Option<TypeId> {
        let lit = match operand {
            Expr::Literal(lit) => lit,
            Expr::Unary(unary) => negated_literal(unary)?,
            _ => return None,
        };
        let Literal::Number(repr) = &lit.value else {
            return None;
        };
        let integer = !defaults_to_float(repr);
        let tt = self.tysys.type_table.borrow();
        let head = tt.representation_head(target);
        if head == TypeTable::CHAR {
            return integer.then_some(TypeTable::U8);
        }
        let float_target = tt.is_float(head) || tt.is_half(head);
        (is_numeric_literal_target(&tt, head) && (integer || float_target)).then_some(head)
    }

    /// Parse an integer literal, reporting a malformed or wider-than-`u128`
    /// one. Always this walk's job: nothing downstream reports it, and reify
    /// reads such a literal as `0`.
    pub(super) fn check_int_literal_parses(&self, repr: &str, span: Span) -> Option<u128> {
        match util::parse_u128_literal(repr) {
            Ok(value) => Some(value),
            Err(message) => {
                let _ = self.emit(TypeError::InvalidLiteral { message, span });
                None
            }
        }
    }

    pub(super) fn resolve_literal(
        &self,
        lit: &ast::LiteralExpr,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // Reify rebuilds every literal node from the AST; the
        // body walk only needs the literal's type and its parse / unescape
        // diagnostics. The returned value is a placeholder, so this projects
        // only the type while preserving the validation side effects.
        match &lit.value {
            Literal::Number(repr) => {
                if defaults_to_float(repr) {
                    if let Err(error) = float_literal_bits(repr, FloatFormat::F64) {
                        let _ = self.emit(TypeError::InvalidLiteral {
                            message: error.message(repr),
                            span: lit.span,
                        });
                    }
                    TypeTable::F64
                } else {
                    if expected_type.is_none() {
                        self.check_default_int_literal(repr, false, lit.span);
                    } else {
                        self.check_int_literal_parses(repr, lit.span);
                    }
                    TypeTable::I32
                }
            }
            Literal::Bool(_) => TypeTable::BOOL,
            // The lexer reported a literal whose text denotes no value.
            Literal::Char(_) => TypeTable::CHAR,
            Literal::String(..) => self.get_string_struct_type(),
            Literal::Bytes(..) => self.tysys.type_table.borrow_mut().make_byte_list(),
            Literal::Byte(_) => TypeTable::U8,
            // `Option` of the bottom type: a value of every `Option<T>` and of
            // no other type. `Unknown` here would instead defer every check it
            // meets, which is how a `null` used to reach a non-nullable slot.
            Literal::Null => self
                .tysys
                .type_table
                .borrow_mut()
                .make_option(TypeTable::NEVER),
            Literal::Unit => TypeTable::UNIT,
            Literal::LocationFile => {
                // #file - returns the current module source as a string
                self.get_string_struct_type()
            }
            Literal::LocationLine => {
                // #line - returns the line number (1-indexed)
                TypeTable::I32
            }
            Literal::LocationFunction => {
                // #function - returns the current function name
                self.get_string_struct_type()
            }
            Literal::DataSection => {
                // `#data` is the section of the file that wrote it, which is
                // also the only file the loader read one from. Reify agrees by
                // standing in that module. The same holds for the includes
                // below, whose table is keyed by the writing module.
                let data = self
                    .tysys
                    .signatures
                    .data_section(&self.home_module(lit.id))
                    .map(str::to_owned);
                let string_type = self.get_string_struct_type();
                if data.is_none() {
                    let _ = self.emit(TypeError::InvalidLiteral {
                        message: "`#data` requires a `__DATA__` section in the source file"
                            .to_owned(),
                        span: lit.span,
                    });
                }
                string_type
            }
            Literal::IncludeStr(path) => {
                let key = [self.home_module(lit.id).to_string(), path.value.clone()];
                let string_type = self.get_string_struct_type();
                if let Some(bytes) = self.tysys.included_files.get(&key) {
                    if std::str::from_utf8(bytes).is_err() {
                        let _ = self.emit(TypeError::InvalidLiteral {
                            message: format!("file is not valid UTF-8: {}", path.as_written()),
                            span: lit.span,
                        });
                    }
                } else {
                    let _ = self.emit(TypeError::InvalidLiteral {
                        message: format!("file not found: {}", path.as_written()),
                        span: lit.span,
                    });
                }
                string_type
            }
            Literal::IncludeBytes(path) => {
                let key = [self.home_module(lit.id).to_string(), path.value.clone()];
                let array_u8_type = self.tysys.type_table.borrow_mut().make_byte_list();
                if !self.tysys.included_files.contains_key(&key) {
                    let _ = self.emit(TypeError::InvalidLiteral {
                        message: format!("file not found: {}", path.as_written()),
                        span: lit.span,
                    });
                }
                array_u8_type
            }
        }
    }

    /// Resolve an identifier expression
    pub(super) fn resolve_ident(
        &mut self,
        ident: &ast::IdentExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // The registries are keyed by the `ns$member` alias; the original `id`
        // keeps use→def edges on the user's text.
        let canonical_ident;
        let ident = if let Some(name) = self.canonical_ns_ref_at(&ident.name, ident.id) {
            canonical_ident = ast::IdentExpr {
                name,
                ..ident.clone()
            };
            &canonical_ident
        } else {
            ident
        };

        // Check local variables, including captures from outer scope
        if let Some(var_ref) = ctx.lookup_or_capture(&ident.name) {
            let ty = match var_ref {
                VarRef::Local {
                    index: _,
                    type_id,
                    defining_ast_id,
                } => {
                    self.record_reference_opt(ident.id, defining_ast_id);
                    // Reify rebuilds the `Local` (`reify_ident`);
                    // record the place so `assign_to_target` can classify an
                    // ident l-value without the resolved `kind`.
                    self.record_assign_place(ident.id, AssignPlace::Local);
                    type_id
                }
                VarRef::Capture {
                    index: _,
                    type_id,
                    defining_ast_id,
                } => {
                    self.record_reference_opt(ident.id, defining_ast_id);
                    // Reify rebuilds the `Capture`. A by-value
                    // capture is not an l-value, so no place is recorded.
                    type_id
                }
                VarRef::DerefCapture {
                    index: _,
                    ref_type_id,
                    inner_type_id,
                    defining_ast_id,
                } => {
                    self.record_reference_opt(ident.id, defining_ast_id);
                    // Deref capture: `*self.$capture_N` where the field holds
                    // `&mut T` (mutable closure capture). Reify
                    // rebuilds the `*capture` shape; record the place so the
                    // assign path can validate it (assignable iff the captured
                    // reference is `&mut`, not a shared `&`).
                    let through_mut_ref = !matches!(
                        self.tysys.type_table.borrow().get(ref_type_id),
                        ResolvedType::Ref(_)
                    );
                    self.record_assign_place(
                        ident.id,
                        AssignPlace::DerefCapture { through_mut_ref },
                    );
                    inner_type_id
                }
            };
            // A variable the body answered since the binding was typed reads
            // as its answer, as every later use of the binding means it.
            let ty = self.apply_infer_holes(ty);
            return self.value_without_turbofish(ident, ty);
        }

        if let Some(op) = self.effect_operation_of(ident) {
            let callable = if self.tysys.resolutions.defs().kind(op.decl) == DefKind::Effect {
                CallableKind::Operation
            } else {
                CallableKind::StaticFunction
            };
            let _ = self.emit(TypeError::CallableAsValue {
                name: ident.name.clone(),
                callable,
                span: ident.span,
            });
            return TypeTable::ERROR;
        }

        // Check for associated constants (e.g., f64::PI, i32::MAX). The
        // constant's body is *foreign* AST owned by `const_module`; we
        // re-resolve it here only for the consumer's inference side effects.
        // Its per-`AstId` facts carry the const body's own globally-unique
        // ids, so they cannot clobber a consumer node (the historic
        // cross-module collision, issue #1342). Reify produces the const's
        // TIR under `with_const_module_perspective(const_module)` and does
        // not read these consumer-side entries.
        if let Some(assoc) = self.tysys.associated_constant_of_path(ident) {
            let (Some(owner), Some(member)) = (ident.owner_segment(), ident.segments.last()) else {
                unreachable!("an associated constant path names an owner and a member")
            };
            self.check_inherent_member_visibility(
                assoc.inherent_member(self.tysys.resolutions.defs()),
                MemberOwner::Named(&owner.name),
                &member.name,
                ImplMemberKind::AssociatedConstant,
                Some(ident.id),
                ident.span,
            );
            self.record_type_name_reference(owner.id);
            self.record_reference_to_def(member.id, assoc.decl);
            // Not an l-value.
            self.resolve_associated_const_body(&assoc, ctx);
            if !ident.type_args_on_prefix {
                return self.value_without_turbofish(ident, assoc.ty);
            }
            self.reject_unresolved_args(&ident.type_args);
            // The constant reads no argument, so a `_` among them asks for
            // nothing, as an omitted one does.
            let owner_type = self.with_writable_holes(|e| {
                e.resolve_generic_type(owner.id, &owner.name, &ident.type_args, ident.span)
            });
            self.unwrite_holes_in(owner_type);
            return if owner_type == TypeTable::ERROR {
                TypeTable::ERROR
            } else {
                assoc.ty
            };
        }

        // A case name without parentheses: `Color::Red`, or a bare `Red`.
        if let Some(result) = self.resolve_qualified_case(ident, expected_type) {
            return result;
        }

        // A module-level name belongs to the module that wrote this node. A
        // default expression is resolved wherever the default is taken, so
        // asking here first would let a same-named item of the taking module
        // answer for a name its author never wrote.
        let home = self.home_module(ident.id);
        if home != self.current_module_source
            && let Some(result) = self.resolve_ident_in_module(ident, &home)
        {
            return result;
        }

        // Check for global variables in current module
        if let Some(&(ty, mutable)) = self.sem.decls.current_module_globals.get(&ident.name) {
            self.record_item_reference_by_name(ident.id, &ident.name);
            // Reify rebuilds the `GlobalVarGet`; record the place so
            // `assign_to_target` validates global mutability + emits the
            // `GlobalVarSet` projection without the resolved `kind`.
            self.record_assign_place(
                ident.id,
                AssignPlace::Global {
                    name: ident.name.clone(),
                    mutable,
                },
            );
            return self.value_without_turbofish(ident, ty);
        }

        // Check for imported global variables
        if let Some((original_name, ty, mutable)) = self
            .sem
            .decls
            .imported_globals
            .get(&ident.name)
            .map(|(_src, orig, ty, m)| (orig.clone(), *ty, *m))
        {
            self.record_item_reference_by_name(ident.id, &ident.name);
            // Reify rebuilds the imported `GlobalVarGet` (keyed by
            // the original name); record the place for the assign path. Keep
            // the original (source) name for the immutable-global diagnostic,
            // matching the pre-7-B message that read it off `GlobalVarGet`.
            self.record_assign_place(
                ident.id,
                AssignPlace::Global {
                    name: original_name,
                    mutable,
                },
            );
            return self.value_without_turbofish(ident, ty);
        }

        // Check if it's a known function (function reference)
        if self
            .sem
            .decls
            .function_return_types
            .contains_key(&ident.name)
            || self.sem.decls.imported_functions.contains(&ident.name)
        {
            return self.resolve_func_ref_ident(ident, expected_type);
        }

        // Check if it's a prelude function (panic, unreachable)
        // These are defined in core:rt and re-exported by core:prelude
        if matches!(ident.name.as_str(), "panic" | "unreachable") {
            return TypeTable::UNKNOWN;
        }

        if ident.owner_segment().is_some()
            && let receiver = match ident.segments.as_slice() {
                [.., receiver, _] => self.receiver_at(receiver),
                [] | [_] => None,
            }
            && self
                .lookup_function_signature(&ident.name, receiver.as_ref(), None, Some(ident.id))
                .is_some()
        {
            let _ = self.emit(TypeError::CallableAsValue {
                name: ident.name.clone(),
                callable: CallableKind::StaticFunction,
                span: ident.span,
            });
            return TypeTable::ERROR;
        }

        let name = ident.name.clone();
        let span = ident.span;
        let _ = self.emit(if ctx.declared(&name) {
            TypeError::OutOfScope { name, span }
        } else {
            TypeError::UnknownIdentifier { name, span }
        });
        TypeTable::ERROR
    }

    /// `ty`, or ERROR once a turbofish on `ident` is reported: the value it
    /// names has no type parameters to take one.
    fn value_without_turbofish(&self, ident: &ast::IdentExpr, ty: TypeId) -> TypeId {
        if self.reject_surplus_turbofish(&ident.name, 0, ident.type_args.len(), ident.span) {
            return TypeTable::ERROR;
        }
        ty
    }

    /// Look up an identifier in the global scope of the module that wrote it,
    /// which is what gives a travelled expression its author's module-private
    /// globals and functions. Supports globals and function refs.
    fn resolve_ident_in_module(
        &self,
        ident: &ast::IdentExpr,
        home: &ModuleSource,
    ) -> Option<TypeId> {
        // Reify resolves the global / `FuncRef` its own way; project the type
        // only. A travelled expression is never an assignment target, so no
        // place is recorded.
        if let Some(ty) = self.global_type_in(&ident.name, home) {
            return Some(self.value_without_turbofish(ident, ty));
        }
        let sig = self.tysys.free_function_sig_at(ident.id)?.clone();
        Some(
            self.compute_func_ref_type_from_sig(&sig, &[])
                .unwrap_or(TypeTable::UNKNOWN),
        )
    }

    /// The declared type of the global `name` names as written in `home`. Reads
    /// the signature tables, which answer for any module, rather than
    /// `sem.decls`, which answers only for the one the walk stands in.
    pub(super) fn global_type_in(&self, name: &str, home: &ModuleSource) -> Option<TypeId> {
        let (owner, name) = self.declaring_module_of_ident(name, home);
        self.tysys
            .signatures
            .global(&owner, &name)
            .map(|(ty, _)| ty)
    }

    /// Where `name` is *declared*, as seen from `home`. The signature tables
    /// are keyed by declaring module, so a name `home` merely imported or
    /// re-exported is not found under `home` itself.
    #[expect(
        clippy::disallowed_methods,
        reason = "a global's signature is keyed by the module that declares the name"
    )]
    fn declaring_module_of_ident(&self, name: &str, home: &ModuleSource) -> (ModuleSource, String) {
        if self.tysys.signatures.global(home, name).is_some()
            || self
                .decl_in_module(home, name)
                .is_some_and(|def| self.tysys.signatures.function_sig(def).is_some())
        {
            return (home.clone(), name.to_string());
        }
        // Imports and re-exports are different maps; a default may name either.
        let resolved = self
            .symbols
            .imported(home, name)
            .or_else(|| self.symbols.lookup_in_module(home, name));
        match resolved {
            Some(symbol) => (symbol.module.clone(), symbol.name.clone()),
            None => (home.clone(), name.to_string()),
        }
    }

    /// A turbofish on a case path (`Maybe::<i32>::Nothing`, `Maybe::Just::<i32>`)
    /// must name exactly the declaring type's parameters; an enum or a flags type declares none.
    pub(super) fn check_case_turbofish_arity(
        &self,
        found: usize,
        type_name: &str,
        expected: usize,
        span: Span,
    ) -> bool {
        let fits = found == 0 || found == expected;
        if !fits {
            let _ = self.emit(TypeError::TypeArgumentCount {
                name: type_name.to_string(),
                expected,
                found,
                span,
            });
        }
        fits
    }

    /// Resolve a qualified case reference `Type::Case` — a payload-less variant
    /// case, an enum case, or a flags member. `None` when the prefix names no
    /// such type, so the caller can try other interpretations;
    /// `Some(TypeTable::ERROR)` when it is invalid.
    fn resolve_qualified_case(
        &mut self,
        ident: &ast::IdentExpr,
        expected_type: Option<TypeId>,
    ) -> Option<TypeId> {
        // The prefix was answered for in the module that wrote it, so a
        // reference inside a foreign default resolves in the declaring module.
        // A bare case (`None`, `Leaf`) has none: the expected type supplies it.
        let (owner, spelled) = if ident.owner_segment().is_some() {
            (self.case_owner_of_path(ident)?, ident.name.clone())
        } else {
            match self.bare_case(ident, expected_type) {
                BareCase::Of { owner, spelled } => (self.case_owner_of_decl(owner)?, spelled),
                BareCase::NeedsContext => return Some(TypeTable::ERROR),
                BareCase::None => return None,
            }
        };
        let (prefix, case_name) = spelled.rsplit_once("::")?;
        let lookup = self.type_lookup();
        let variant_info = lookup.variant_cases_of(owner.def).cloned();
        let enum_info = lookup.enum_cases_of(owner.def).cloned();
        let flags_info = lookup.flags_members_of(owner.def).cloned();

        if let Some(variant_info) = variant_info
            && let Some((_, case_data)) = variant_info.case_named(case_name)
        {
            self.record_case_path(ident, owner.def, case_data.ast_id);
            // A payload-less case has no payload to infer from, so what the
            // path writes is the only source besides the expected type.
            let Some(written) = self.case_written(
                &owner,
                [prefix, case_name],
                (&ident.type_args, Self::resolve_turbofish_args),
                ident.span,
            ) else {
                return Some(TypeTable::ERROR);
            };
            let case = CaseSite {
                variant: &variant_info,
                case: case_data,
                written: &written,
                owner: prefix,
                site: ident.id,
                span: ident.span,
            };
            return Some(self.construct_through_case_owner(
                &owner,
                prefix,
                ident.span,
                expected_type,
                |e, expected| e.construct_variant_case(&case, &[], &[], expected),
            ));
        }

        let (case_ast_id, case_type) = if let Some(enum_info) = enum_info
            && let Some(case_data) = enum_info.find_case(case_name)
        {
            let enum_type = self
                .tysys
                .type_table
                .borrow()
                .type_id_of_decl(enum_info.defined_at);
            (case_data.ast_id, enum_type)
        } else if let Some(flags_info) = flags_info
            && let Some(member) = flags_info.members.iter().find(|m| m.name == case_name)
        {
            (member.ast_id, flags_info.type_id)
        } else {
            return None;
        };
        self.record_case_path(ident, owner.def, case_ast_id);
        let fits = self
            .case_written(
                &owner,
                [prefix, case_name],
                (&ident.type_args, Self::resolve_turbofish_args),
                ident.span,
            )
            .is_some_and(|written| {
                self.check_case_turbofish_arity(written.len(), prefix, 0, ident.span)
            });
        if !fits {
            return Some(TypeTable::ERROR);
        }
        // Reify rebuilds the `EnumConstruct` or the flags constant. Not an l-value.
        Some(owner.named.unwrap_or(case_type))
    }

    /// What the bare `ident` is as a case: a type name may be omitted only
    /// where the expected type supplies it.
    pub(super) fn bare_case(&self, ident: &ast::IdentExpr, expected: Option<TypeId>) -> BareCase {
        if let Some((owner, spelled)) = self.bare_case_in(expected, ident.case_name()) {
            return BareCase::Of { owner, spelled };
        }
        if ident.has_inferred_qualifier() {
            let expected = expected
                .filter(|&t| t != TypeTable::ERROR && t != TypeTable::UNKNOWN)
                .map(|t| self.tysys.type_table.borrow().name(t));
            let _ = self.emit(TypeError::InferredCaseUnresolved {
                case: ident.case_name().to_string(),
                expected,
                span: ident.span,
            });
            return BareCase::NeedsContext;
        }
        let Some(qualified) = self.tysys.bare_case_at(ident.id) else {
            return BareCase::None;
        };
        let expected = expected
            .filter(|&t| t != TypeTable::ERROR && t != TypeTable::UNKNOWN)
            .map(|t| self.tysys.type_table.borrow().name(t));
        let _ = self.emit(TypeError::BareCaseNeedsContext {
            case: ident.name.clone(),
            qualified,
            expected,
            span: ident.span,
        });
        BareCase::NeedsContext
    }

    /// The case `name` of the expected type, spelled `Owner::name`.
    fn bare_case_in(&self, expected: Option<TypeId>, name: &str) -> Option<(DefId, String)> {
        let decl = self.tysys.type_table.borrow().decl_of_type(expected?)?;
        let owner = self.tysys.resolutions.defs().of_ast_id(decl)?;
        let lookup = self.type_lookup();
        let members =
            newtype_member_owner(&lookup, &self.tysys, owner).map_or(owner, |(base, _)| base);
        let declared = lookup
            .variant_cases_of(members)
            .is_some_and(|v| v.case_named(name).is_some())
            || lookup
                .enum_cases_of(members)
                .is_some_and(|e| e.find_case(name).is_some())
            || lookup
                .flags_members_of(members)
                .is_some_and(|f| f.members.iter().any(|m| m.name == name));
        declared.then(|| (owner, self.tysys.qualified_case(owner, name)))
    }

    /// Build a function type from a canonical signature. With `type_args`
    /// empty the function must be non-generic (effect-only params count as
    /// non-generic); a non-empty `type_args` substitutes the signature's
    /// `TypeParam` slots positionally.
    pub(super) fn compute_func_ref_type_from_sig(
        &self,
        sig: &FunctionSig,
        type_args: &[TypeId],
    ) -> Option<TypeId> {
        // Every slot must be pinned: a bare reference to a generic function
        // is not a value, and a turbofish must name every slot.
        if type_args.len() != sig.decl.type_params.len() {
            return None;
        }
        let inst = sig.decl.instantiate(&self.tysys.type_table, type_args);
        if inst.param_types.contains(&TypeTable::ERROR) || inst.return_type == TypeTable::ERROR {
            return None;
        }
        Some(self.tysys.type_table.borrow_mut().make_function(
            inst.param_types,
            inst.return_type,
            sig.effects.clone(),
        ))
    }

    /// Resolve a bare identifier naming a user-defined function as a function
    /// reference value. A generic one takes its type params from a turbofish,
    /// else positionally from an expected `fn(…)` type, else gets a dedicated
    /// diagnostic. An aliased import emits a `FuncRef` under the defining-module
    /// name, not the alias, so it keys the same as a direct reference.
    fn resolve_func_ref_ident(
        &mut self,
        ident: &ast::IdentExpr,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        self.record_item_reference_by_name(ident.id, &ident.name);

        // Naming the function without calling it resolves the same declaration
        // a call does, so it gets the same answer: a reason instead of a value.
        if let Some(def) = self.tysys.resolutions.declared_if_walked(ident.id)
            && self.report_unavailable(def, ident.span)
        {
            return TypeTable::ERROR;
        }

        let Some((sig, _def_module, _defining_name)) = self.tysys.lookup_func_sig_for_ref(ident)
        else {
            // Fallback: known function but its signature is unreachable
            // (shouldn't normally happen). Emit a stub FuncRef so downstream
            // stays sane.
            return TypeTable::UNKNOWN;
        };

        let real_type_param_count = sig.decl.type_params.len();

        if real_type_param_count == 0 && ident.type_args.is_empty() {
            return self.func_ref_instance(ident, &sig, &[], expected_type);
        }

        // (a) Turbofish on the identifier: `name::<T, ...>`.
        if !ident.type_args.is_empty() {
            if ident.type_args.len() != real_type_param_count {
                let _ = self.emit(TypeError::TypeArgumentCount {
                    name: ident.name.clone(),
                    expected: real_type_param_count,
                    found: ident.type_args.len(),
                    span: ident.span,
                });
                return TypeTable::ERROR;
            }
            let written = self.resolve_turbofish_args(&ident.type_args);
            if written.iter().any(|&arg| self.holds_written_hole(arg)) {
                return self.func_ref_with_holes(ident, &sig, &written, expected_type);
            }
            return self.func_ref_instance(ident, &sig, &written, expected_type);
        }

        // (b) Generic without turbofish: a function value has no call to infer
        // from, so only `expected_type` settles its type arguments.
        if let Some(expected) = expected_type {
            match self.infer_func_ref_type_args(&ident.name, ident.span, &sig, expected) {
                FuncRefInference::Ok(inferred) => {
                    return self.func_ref_instance(ident, &sig, &inferred, Some(expected));
                }
                FuncRefInference::ArityMismatch {
                    expected_params,
                    found_params,
                } => {
                    let _ = self.emit(TypeError::GenericFunctionRefArityMismatch {
                        name: ident.name.clone(),
                        expected_params,
                        found_params,
                        span: ident.span,
                    });
                    return TypeTable::ERROR;
                }
                FuncRefInference::NotApplicable => {}
            }
        }

        // (c) Generic, no usable type context: dedicated diagnostic.
        let _ = self.emit(TypeError::BareGenericFunctionRef {
            name: ident.name.clone(),
            span: ident.span,
        });
        TypeTable::ERROR
    }

    /// [`Self::func_ref_instance`] at `written`, whose `_`s only the expected
    /// `fn` type can settle: a function value has no call to infer from. One
    /// it leaves open reports as its slot.
    fn func_ref_with_holes(
        &mut self,
        ident: &ast::IdentExpr,
        sig: &FunctionSig,
        written: &[TypeId],
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let owner = InstanceKind::Function.slot_owner(&ident.name);
        for ((param, _), &arg) in sig.decl.type_params.iter().zip(written) {
            self.blame_holes_as_slot(arg, ident.span, param, &owner);
        }
        if let Some(expected) = expected_type
            && let Some(instance) = self.compute_func_ref_type_from_sig(sig, written)
        {
            let expected = self.tysys.type_table.borrow().peel_refs(expected);
            self.equate(instance, expected);
        }
        let args: Vec<TypeId> = written
            .iter()
            .map(|&arg| self.apply_infer_holes(arg))
            .collect();
        self.func_ref_instance(ident, sig, &args, expected_type)
    }

    /// The type of `ident` naming `sig` instantiated at `type_args`, recorded
    /// so reify rebuilds the same `FuncRef`.
    fn func_ref_instance(
        &mut self,
        ident: &ast::IdentExpr,
        sig: &FunctionSig,
        type_args: &[TypeId],
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let type_id = self
            .compute_func_ref_type_from_sig(sig, type_args)
            .unwrap_or(TypeTable::UNKNOWN);
        let type_id = self.settle_own_effects(ident, sig, type_id, expected_type);
        self.record_func_ref_instantiation(ident.id, type_args, type_id);
        type_id
    }

    /// A function value carries no call whose arguments could settle the
    /// function's own effect parameters, and a turbofish names none, so the
    /// `fn(...)` type it is expected to be settles them: each takes the
    /// effects that type's rows meet it with, and none where they meet it
    /// with nothing.
    fn settle_own_effects(
        &self,
        ident: &ast::IdentExpr,
        sig: &FunctionSig,
        type_id: TypeId,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        if sig.decl.own_effects.is_empty()
            || type_id == TypeTable::ERROR
            || type_id == TypeTable::UNKNOWN
        {
            return type_id;
        }
        let expected = expected_type.map(|ty| self.tysys.type_table.borrow().peel_refs(ty));
        let Some(expected) = expected.filter(|&ty| {
            matches!(
                self.tysys.type_table.borrow().get(ty),
                ResolvedType::Function { .. }
            )
        }) else {
            let _ = self.emit(TypeError::BareEffectGenericFunctionRef {
                name: ident.name.clone(),
                span: ident.span,
            });
            return TypeTable::ERROR;
        };
        let mut table = self.tysys.type_table.borrow_mut();
        let rows = table.effect_binding(type_id, expected, &sig.decl.own_effects);
        table.substitute_effect_rows(type_id, &rows)
    }

    /// Record the resolved type arguments and instance type of a generic
    /// function-reference identifier so reify can rebuild the same
    /// `FuncRef { type_args }`. Without the recorded args reify would emit
    /// `FuncRef { type_args: [] }`, leaving the name unmangled after
    /// monomorphization and tripping the `lower::closure` invariant
    /// ("`FuncRef` should be wrapped in a Closure"). Non-generic references
    /// pass an empty `type_args` and are skipped — they need no record.
    fn record_func_ref_instantiation(
        &mut self,
        ident_id: AstId,
        type_args: &[TypeId],
        instance_type: TypeId,
    ) {
        if type_args.is_empty() {
            return;
        }
        let key = ident_id;
        self.sem.types.generic_instantiations.insert(
            key,
            GenericInstantiation {
                type_args: type_args.to_vec(),
                instance_type,
                mangled_name: None,
                is_union: false,
            },
        );
    }

    /// Derive type arguments for a generic function reference from an expected
    /// `fn(…)` type. Only the simple positional case: the expected type must be a
    /// `Function` (possibly behind a ref) of matching arity, and every real type
    /// parameter must end up bound. `ArityMismatch` is separated from
    /// `NotApplicable` so callers can raise a focused diagnostic.
    fn infer_func_ref_type_args(
        &mut self,
        name: &str,
        span: Span,
        sig: &FunctionSig,
        expected: TypeId,
    ) -> FuncRefInference {
        let (expected_params, expected_return) = {
            let table = self.tysys.type_table.borrow();
            // Peel `&fn(...)` / `&mut fn(...)` — function values auto-deref
            // at call sites, so an expected reference-to-fn pins the same
            // signature for inference purposes as a bare `fn(...)` would.
            let mut probe = expected;
            loop {
                match table.get(probe) {
                    ResolvedType::Function {
                        params,
                        return_type,
                        ..
                    } => break (params.clone(), *return_type),
                    ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => probe = *inner,
                    _ => return FuncRefInference::NotApplicable,
                }
            }
        };
        let decl_param_count = sig.decl.param_types.len();
        if expected_params.len() != decl_param_count {
            return FuncRefInference::ArityMismatch {
                expected_params: expected_params.len(),
                found_params: decl_param_count,
            };
        }

        let type_param_ids = sig.decl.type_param_ids();
        let decl_params = &sig.decl.param_types;
        let decl_return = sig.decl.return_type.unwrap_or(TypeTable::UNIT);
        if type_param_ids.is_empty() {
            return FuncRefInference::NotApplicable;
        }

        // The declaration's side first, so a variable it leaves open joins
        // the one the expected type holds rather than taking it in.
        let inst = self.instantiate(
            &type_param_ids,
            &Instantiation {
                kind: InstanceKind::Function,
                name,
                span,
                type_args: &[],
                self_binding: None,
                impl_args: &[],
            },
        );
        for (&decl, &expected) in decl_params.iter().zip(&expected_params) {
            let decl = self.instantiate_type(decl, &inst);
            self.equate(decl, expected);
        }
        let decl_return = self.instantiate_type(decl_return, &inst);
        self.equate(decl_return, expected_return);
        if let Some(inferred) = self.answered_slots(&inst) {
            FuncRefInference::Ok(inferred)
        } else {
            self.abandon(&inst);
            FuncRefInference::NotApplicable
        }
    }

    fn resolve_field_access(
        &mut self,
        field_access: &ast::FieldAccessExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // A field is looked up on a type whose head is known (`wrap(1).v.x`).
        self.resolve_projection(
            &field_access.expr,
            ctx,
            expected_type,
            |this, receiver, _| !this.tysys.type_table.borrow().is_infer_var(receiver),
            |this, receiver, _| this.resolve_field_of(field_access, receiver),
        )
    }

    /// Resolve the field `field_access` names on a receiver of `expr_type`.
    fn resolve_field_of(
        &mut self,
        field_access: &ast::FieldAccessExpr,
        expr_type: TypeId,
    ) -> TypeId {
        if self.tysys.type_table.borrow().is_never(expr_type) {
            return expr_type;
        }
        // Record use→def reference for the field name, pointing at the field
        // definition's AstId in the struct declaration.
        self.record_field_reference(expr_type, &field_access.field, field_access.field_id);

        // Look up field type from struct type (also emits the field-not-found
        // / tuple-index-out-of-bounds diagnostics). Reify re-derives the
        // `field_index` from the receiver type, so only the result type is
        // needed here.
        let (_field_index, field_type) =
            self.lookup_field_type(expr_type, &field_access.field, field_access.span);

        // Check field visibility: non-pub fields cannot be accessed from other modules
        self.check_field_visibility(
            expr_type,
            &field_access.field,
            Some(field_access.id),
            field_access.span,
        );

        self.part_read_through(&field_access.expr, expr_type, field_type)
    }

    /// The type a part of type `part_type` reads as, out of `base` of
    /// `base_type`: a `&mut` behind a `&` reads as a `&`.
    fn part_read_through(&self, base: &ast::Expr, base_type: TypeId, part_type: TypeId) -> TypeId {
        self.read_through(self.reads_through_shared(base, base_type), part_type)
    }

    /// Whether a part of `base` of `base_type` is read behind a `&`. Past a
    /// cell, the path that reached `base` no longer counts.
    fn reads_through_shared(&self, base: &ast::Expr, base_type: TypeId) -> bool {
        self.reference_mutability(base_type) == Some(false)
            || (!self.crosses_cell(base_type, false) && self.place_roots_at_immutable_ref(base))
    }

    pub(super) fn read_through(&self, through_shared: bool, part_type: TypeId) -> TypeId {
        if through_shared {
            self.tysys.shared_view(part_type)
        } else {
            part_type
        }
    }

    /// Record a use→def reference for a struct field access.
    /// `receiver_type` is the type of the struct being accessed;
    /// `field_name` is the accessed field; `use_id` is the `AstId` of the
    /// field-name token at the use site.
    pub(super) fn record_field_reference(
        &mut self,
        receiver_type: TypeId,
        field_name: &str,
        use_id: AstId,
    ) {
        let resolved = self.tysys.type_table.borrow().get(receiver_type).clone();
        let struct_head = match resolved {
            ResolvedType::Struct { def, .. } => Some(def),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                return self.record_field_reference(inner, field_name, use_id);
            }
            ResolvedType::Newtype { base_type, .. } => {
                return self.record_field_reference(base_type, field_name, use_id);
            }
            _ => return,
        };
        if let Some(info) = struct_head.and_then(|head| self.lookup_struct_fields_of(head)) {
            for ((fname, _, _), fid) in info.fields.iter().zip(info.field_ast_ids.iter()) {
                if fname == field_name {
                    self.record_reference_to_def(use_id, *fid);
                    return;
                }
            }
        }
    }

    /// Look up field type from a struct or tuple type
    pub(super) fn lookup_field_type(
        &mut self,
        struct_type: TypeId,
        field_name: &str,
        span: Span,
    ) -> (u32, TypeId) {
        // Clone the type to avoid borrow issues
        let resolved = self.tysys.type_table.borrow().get(struct_type).clone();
        match resolved {
            // Generic instance - look up field from generic struct definition
            // and substitute type parameters with concrete type args.
            ResolvedType::Struct {
                def: StructDef::Decl(decl),
                type_args,
            } if !type_args.is_empty() => {
                let name = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(struct_type)
                    .expect("a generic instance names a declaration")
                    .0;
                // Clone fields to avoid borrow issues. The declaration the
                // instance names answers first: a function-local generic
                // struct's fields are keyed by its identity, and the spelling
                // reaches them only through the local-item render index.
                let fields_clone = self.struct_fields_of_type(struct_type).cloned();
                if let Some(struct_info) = fields_clone {
                    for (index, (fname, ftype, _)) in struct_info.fields.iter().enumerate() {
                        if fname == field_name {
                            // Substitute type parameters with concrete types
                            let concrete_type = self.substitute_in_frame(*ftype, decl, &type_args);
                            return (index as u32, concrete_type);
                        }
                    }
                    return self.field_not_found(&name, field_name, span);
                }
            }
            // Struct field access
            ResolvedType::Struct { def, .. } => {
                let hit = self.lookup_struct_fields_of(def).map(|info| {
                    info.fields
                        .iter()
                        .enumerate()
                        .find(|(_, (fname, _, _))| fname == field_name)
                        .map(|(index, (_, ftype, _))| (index as u32, *ftype))
                });
                match hit {
                    Some(Some(found)) => return found,
                    Some(None) => {
                        let name = self.tysys.type_table.borrow().name(struct_type);
                        return self.field_not_found(&name, field_name, span);
                    }
                    None => {}
                }
            }
            // A reference or a cell: look through to what it holds.
            ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner)
            | ResolvedType::Shared(inner) => {
                return self.lookup_field_type(inner, field_name, span);
            }
            // Newtype - look through to base type for field access
            ResolvedType::Newtype { base_type, .. } => {
                return self.lookup_field_type(base_type, field_name, span);
            }
            ResolvedType::Tuple(elems) => {
                if let Ok(index) = field_name.parse::<usize>() {
                    if self.reports_open_pack(struct_type, "read its element", span) {
                        return (0, TypeTable::ERROR);
                    }
                    match self.tysys.tuple_literal_index_type(&elems, index) {
                        Ok(elem) => return (index as u32, elem),
                        Err(message) => {
                            let _ = self.emit(TypeError::InvalidLiteral { message, span });
                            return (0, TypeTable::UNKNOWN);
                        }
                    }
                }
            }
            // A variable may settle later, past the access typed without it.
            ResolvedType::InferVar(_) => {
                let answered = self.apply_infer_holes(struct_type);
                if answered != struct_type {
                    return self.lookup_field_type(answered, field_name, span);
                }
                let name = self.tysys.type_table.borrow().name(struct_type);
                let _ = self.emit(TypeError::CannotInferType {
                    message: format!(
                        "cannot infer `{name}` far enough to read its field `{field_name}`; annotate it"
                    ),
                    span,
                });
                self.close_infer_var(struct_type);
                return (0, TypeTable::ERROR);
            }
            // The rest are either reported already or accepted anywhere.
            ResolvedType::Unknown | ResolvedType::Error | ResolvedType::Never => {
                return (0, TypeTable::UNKNOWN);
            }
            // Read on each instance the body is monomorphized at.
            ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackVar { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. } => return (0, TypeTable::UNKNOWN),
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Function { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::BuiltinArray(_) => {}
        }
        let type_name = self.tysys.type_table.borrow().name(struct_type);
        let _ = self.emit(TypeError::FieldOfFieldless {
            type_name,
            field_name: field_name.to_string(),
            span,
        });
        (0, TypeTable::UNKNOWN)
    }

    /// Report an access to a field the struct does not declare. Answering
    /// `Unknown` instead lets the access reach codegen with no type to lower
    /// from, and silently turns any pattern matched against it irrefutable.
    fn field_not_found(&self, struct_name: &str, field_name: &str, span: Span) -> (u32, TypeId) {
        let _ = self.emit(TypeError::ExtraField {
            struct_name: struct_name.to_string(),
            field_name: field_name.to_string(),
            span,
        });
        (0, TypeTable::UNKNOWN)
    }

    /// The module a visibility question is asked from: the one that wrote
    /// `node`. `None` judges here, for a site carrying no id.
    pub(super) fn visibility_vantage(&self, node: Option<ast::AstId>) -> ModuleSource {
        match node {
            Some(id) => self.home_module(id),
            None => self.current_module_source.clone(),
        }
    }

    /// Enforce an inherent impl member's rung of the visibility ladder.
    /// `owner` names the declaring type, resolved only to fill a diagnostic.
    /// `member` is `None` where the member does not decide its own reach.
    pub(super) fn check_inherent_member_visibility(
        &self,
        member: Option<DefId>,
        owner: MemberOwner<'_>,
        member_name: &str,
        member_kind: ImplMemberKind,
        node: Option<ast::AstId>,
        span: Span,
    ) {
        let Some(reach) = member.and_then(|member| self.barrier(member, node)) else {
            return;
        };
        let type_name = match owner {
            MemberOwner::Type(id) => self.tysys.type_id_to_string(id),
            MemberOwner::Named(name) => name.to_string(),
            MemberOwner::Written(Some(ty)) => self.get_type_name(ty),
            MemberOwner::Written(None) => member_name.to_string(),
        };
        let _ = self.emit(TypeError::PrivateMemberAccess {
            type_name,
            member_name: member_name.to_string(),
            member_kind,
            reach,
            span,
        });
    }

    /// How far `def` reaches, where that leaves out the module `node` is read
    /// in.
    fn barrier(&self, def: DefId, node: Option<ast::AstId>) -> Option<Reach> {
        let reach = self.tysys.resolutions.reach(def);
        let admitted = self
            .symbols
            .reaches()
            .admits(&reach, &self.visibility_vantage(node));
        (!admitted).then_some(reach)
    }

    /// [`Self::barrier`] of the field `field_name` of the struct `struct_def`.
    fn field_barrier(
        &self,
        struct_def: DefId,
        field_name: &str,
        node: Option<ast::AstId>,
    ) -> Option<Reach> {
        let defs = self.tysys.resolutions.defs();
        let field = *defs
            .members(struct_def)
            .iter()
            .find(|&&member| defs.name(member) == field_name)?;
        self.barrier(field, node)
    }

    pub(super) fn check_field_visibility(
        &mut self,
        struct_type: TypeId,
        field_name: &str,
        node: Option<ast::AstId>,
        span: Span,
    ) {
        let resolved = self.tysys.type_table.borrow().get(struct_type).clone();
        let (struct_name, _) = match resolved {
            ResolvedType::Struct { .. } => self
                .tysys
                .type_table
                .borrow()
                .nominal_head(struct_type)
                .expect("a nominal type names a declaration"),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                self.check_field_visibility(inner, field_name, node, span);
                return;
            }
            ResolvedType::Newtype { base_type, .. } => {
                self.check_field_visibility(base_type, field_name, node, span);
                return;
            }
            _ => return,
        };

        let Some(struct_def) = self.tysys.type_table.borrow().nominal_def(struct_type) else {
            return;
        };
        if let Some(reach) = self.field_barrier(struct_def, field_name, node) {
            let _ = self.emit(TypeError::PrivateFieldAccess {
                struct_name,
                field_name: field_name.to_string(),
                reach,
                span,
            });
        }
    }

    /// [`Self::resolve_index`] for a subscript reached outside
    /// [`Self::resolve_expr`], which is otherwise the only place a visited
    /// [`AstId`] is annotated. `&xs[i]` and `&mut xs[i]` resolve the subscript
    /// by access mode, so they come through here instead.
    pub(super) fn resolve_index_access(
        &mut self,
        index: &ast::IndexExpr,
        ctx: &mut FunctionContext,
        access: IndexAccess,
    ) -> TypeId {
        let type_id = self.resolve_index(index, ctx, access, None);
        self.record_expression_type(index.id, type_id);
        type_id
    }

    /// Resolve an index expression. A by-value subscript projects as a method
    /// does: `same(one(1)[0], x)` gives the literal `x`'s type where one
    /// `IndexValue` impl takes the key.
    pub(super) fn resolve_index(
        &mut self,
        index: &ast::IndexExpr,
        ctx: &mut FunctionContext,
        access: IndexAccess,
        expected: Option<TypeId>,
    ) -> TypeId {
        // A subscript selects its impl by key type, so the key is synthesized
        // before the impl is chosen — the ordering an overloaded method call
        // has, answered the same way. Only a struct receiver selects one.
        let key_class = OnceCell::new();
        self.resolve_projection(
            &index.expr,
            ctx,
            expected,
            |this, receiver, ctx| {
                // A constant subscript reads a tuple's element as `.N` does.
                let base = this.tysys.through_ref(receiver);
                if this.tysys.type_table.borrow().is_tuple(base) {
                    return true;
                }
                if access != IndexAccess::Value {
                    return false;
                }
                let class = key_class.get_or_init(|| this.synthesize_arg_class(&index.index, ctx));
                this.index_key_type(receiver, class, KeyedAccess::Read)
                    .and_then(|key| this.subscript_trait(CompilerItem::IndexValue, key))
                    .is_some_and(|required| {
                        this.receiver_waits(receiver, "index_value", index.span, Some(&required))
                    })
            },
            |this, receiver, ctx| this.resolve_index_of(index, receiver, ctx, access, &key_class),
        )
    }

    /// Index a receiver of `expr_type` by `index`'s key, whose class
    /// `key_class` holds once synthesized.
    fn resolve_index_of(
        &mut self,
        index: &ast::IndexExpr,
        expr_type: TypeId,
        ctx: &mut FunctionContext,
        access: IndexAccess,
        key_class: &OnceCell<ArgClass>,
    ) -> TypeId {
        // No receiver reaches the subscript, so the key is checked but never
        // evaluated.
        if self.tysys.type_table.borrow().is_never(expr_type) {
            self.resolve_expr(&index.index, ctx, None);
            return expr_type;
        }
        let base_type_id = self.tysys.through_ref(expr_type);
        let base_type = self.tysys.type_table.borrow().get(base_type_id).clone();

        // Handle tuple indexing: t[0] is equivalent to t.0
        if let ResolvedType::Tuple(ref elements) = base_type {
            // Tuple indexing requires a constant integer index
            if let ast::Expr::Literal(ast::LiteralExpr {
                value: ast::Literal::Number(repr),
                ..
            }) = &index.index
                && let Some(digits) = util::integer_digits(repr)
                && let Ok(idx) = digits.parse::<usize>()
            {
                match self.tysys.tuple_literal_index_type(elements, idx) {
                    Ok(elem) => return self.part_read_through(&index.expr, expr_type, elem),
                    Err(message) => {
                        let _ = self.emit(TypeError::InvalidLiteral {
                            message,
                            span: index.span,
                        });
                        return TypeTable::UNKNOWN;
                    }
                }
            }
            // Unrolling fixes the index to a literal per element.
            if let Some(walk) = ctx.variadic_enumerate_walk(&index.index)
                && let Some(elem) = self.tysys.pack_element_type(elements, walk)
            {
                return self.part_read_through(&index.expr, expr_type, elem);
            }
            // Non-constant index on tuple
            let _ = self.emit(TypeError::InvalidLiteral {
                message: "tuple index must be a constant integer".to_string(),
                span: index.span,
            });
            return TypeTable::UNKNOWN;
        }

        let through_shared = self.reads_through_shared(&index.expr, expr_type);
        if let Some(read) = self.dispatch_index_through_bounds(index, base_type_id, access, ctx) {
            return self.read_through(through_shared, read);
        }

        // For List and custom types, look for Index or IndexValue trait implementation
        // (List implements IndexValue<i32> with type Output = T)
        // For newtypes, the base type also answers the trait impl lookup
        let lookup_type_id = self.tysys.newtype_base_lookup(base_type_id);

        if self.tysys.has_struct_head(base_type_id) {
            // Only a key synthesis cannot type (a compound literal, whose type
            // the impl supplies) falls back to pre-selecting an impl for its
            // expected type.
            let key_class = key_class.get_or_init(|| self.synthesize_arg_class(&index.index, ctx));
            let expected_key = self
                .index_key_type_at(expr_type, key_class, access.keyed(), index.index.span())
                .or_else(|| {
                    self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                        s.find_index_value_trait_impl(t, None)
                    })
                    .and_then(|(i, _)| i.index_type)
                });
            let index_type = self.resolve_expr(&index.index, ctx, expected_key);
            if index_type == TypeTable::ERROR {
                return TypeTable::ERROR;
            }

            // Reject &T/&mut T used as index expression (would ICE in codegen)
            if let Some(expected) = self.tysys.pointee_of(index_type) {
                self.typecheck(index_type, expected, index.index.span());
            }

            if let Some(item) = self.index_waits(base_type_id, access, index_type) {
                let result = self.mint_infer_var_named("Output");
                self.wait_for_operator(PendingOperator {
                    op: PendingOp::Index {
                        receiver: expr_type,
                        access,
                        key: index_type,
                        through_shared,
                    },
                    item,
                    left: base_type_id,
                    span: index.span,
                    origin: index.id,
                    result,
                });
                return result;
            }
            let read = self.dispatch_index(index.id, index.span, expr_type, access, index_type);
            return self.read_through(through_shared, read);
        }

        self.report_not_indexable(expr_type, index.span)
    }

    /// The trait the subscript `access` on `base` would select an impl of,
    /// where which impl waits on a variable `base` holds.
    fn index_waits(&self, base: TypeId, access: IndexAccess, key: TypeId) -> Option<CompilerItem> {
        // Every trait [`Self::dispatch_index`] may answer `access` with.
        let items: &[CompilerItem] = match access {
            IndexAccess::Value => &[CompilerItem::IndexValue, CompilerItem::IndexRef],
            IndexAccess::Mutable => &[
                CompilerItem::IndexRefMut,
                CompilerItem::IndexRef,
                CompilerItem::IndexValue,
            ],
            IndexAccess::Shared => &[CompilerItem::IndexRef, CompilerItem::IndexValue],
        };
        items
            .iter()
            .copied()
            .find(|&item| self.selection_waits(base, item, Some(key)))
    }

    fn report_not_indexable(&self, receiver: TypeId, span: Span) -> TypeId {
        if receiver == TypeTable::ERROR {
            return TypeTable::ERROR;
        }
        let type_name = self.tysys.type_table.borrow().name(receiver);
        let _ = self.emit(TypeError::MissingTraitImpl {
            type_name,
            trait_name: "IndexValue or IndexRef".to_string(),
            span,
        });
        TypeTable::ERROR
    }

    /// A `&mut` subscript resolved through `IndexRef` reaches a copy of the
    /// element, and only the container's `IndexAssign` stores it back. A
    /// container with none is a read-only view (a `Slice`), yet a copy still
    /// shares what the element holds, so a write through it would land in
    /// storage the view may have been lent through a `&`. An in-place element
    /// is refused by `place_roots_at_immutable_ref` instead.
    pub(super) fn refuse_mut_element_of_read_only_view(
        &self,
        container: TypeId,
        stores_back: bool,
        element: TypeId,
        span: Span,
    ) {
        if !self.mutates_in_place(element) && !stores_back {
            let _ = self.emit(TypeError::CannotMutate {
                message: format!(
                    "cannot take &mut of an element of read-only '{}': it has no IndexAssign to store the element back",
                    self.tysys.type_id_to_string(container)
                ),
                span,
            });
        }
    }

    /// The element `&mut index` reaches, through `IndexRefMut`.
    pub(super) fn resolve_mut_ref_element(
        &mut self,
        index: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let type_id = self.resolve_index_access(index, ctx, IndexAccess::Mutable);
        if !ctx.scoped_subscripts.contains(&index.id) {
            self.refuse_unscoped_element(index);
        }
        type_id
    }

    /// Refuse `&mut index` where it outlives a call: its element is a copy the
    /// container stores back only once the call that takes it returns.
    pub(super) fn refuse_unscoped_element(&self, index: &ast::IndexExpr) {
        // An element `index_ref` hands out is the container's own object, a
        // detached one whose whole-value writes the lowering refuses.
        let copied = self
            .sem
            .types
            .operator_dispatch
            .get(&index.id)
            .and_then(|read| read.function_ref.method_info.as_ref())
            .is_some_and(|method| method.method_name == "index_value");
        if copied && self.sem.types.index_assign_dispatch.contains_key(&index.id) {
            let _ = self.emit(TypeError::CannotMutate {
                message: "a `&mut` to an element the container hands out as a copy lasts for \
                          one call: pass it as an argument, or keep the element in a `Shared` cell"
                    .to_string(),
                span: index.span,
            });
        }
    }

    /// Dispatch the subscript `id` on a struct-headed `receiver` by a key of
    /// `index_type` to the indexing impl `access` reaches.
    pub(super) fn dispatch_index(
        &mut self,
        id: AstId,
        span: Span,
        receiver: TypeId,
        access: IndexAccess,
        index_type: TypeId,
    ) -> TypeId {
        let base_type_id = self.tysys.through_ref(receiver);
        let lookup_type_id = self.tysys.newtype_base_lookup(base_type_id);
        {
            // A `&mut` subscript asks `IndexRefMut` first so the element arrives
            // as `&mut T` from a `&mut` container. Its `Output: RefMut` bound is
            // what turns a replace-on-assign element back to the shared lookup.
            // Looked up once: the by-value arm below reuses this instead of
            // asking again. Only a value read needs it up front — a reference
            // access that resolves never reaches the by-value lowering.
            let value_impl = (access == IndexAccess::Value)
                .then(|| {
                    self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                        s.find_index_value_trait_impl(t, Some(index_type))
                    })
                })
                .flatten();
            let index_trait_info = (access == IndexAccess::Mutable)
                .then(|| {
                    self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                        s.find_index_mut_trait_impl_as_ref(t, Some(index_type))
                    })
                    .map(|found| (found, "index_ref_mut"))
                })
                .flatten()
                .or_else(|| {
                    // A value read prefers the copy `IndexValue` gives it, so a
                    // container offering both keeps its by-value shape; one that
                    // only aliases is still read through `IndexRef` plus a deref.
                    let aliases_only = access != IndexAccess::Value || value_impl.is_none();
                    aliases_only
                        .then(|| {
                            self.index_lookup_or_newtype_base(
                                base_type_id,
                                lookup_type_id,
                                |s, t| s.find_index_trait_impl(t, Some(index_type)),
                            )
                            .map(|found| (found, "index_ref"))
                        })
                        .flatten()
                });
            // Any other route to a `&mut` element reads a copy, which only the
            // container's `IndexAssign` stores back. A cell is the exception: a
            // write through it reaches the one object every copy names.
            let store_back = (access == IndexAccess::Mutable
                && !matches!(index_trait_info, Some((_, "index_ref_mut"))))
            .then(|| {
                self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                    s.find_index_assign_trait_impl(t, Some(index_type))
                })
            })
            .flatten();
            if let Some((assign, _)) = &store_back
                && !self.tysys.type_table.borrow().is_cell(assign.output_type)
            {
                self.record_index_assign(id, span, assign);
            }
            if let Some(((trait_info, _), index_method)) = index_trait_info {
                debug_assert_key_matches(trait_info.index_type, index_type);
                if access == IndexAccess::Mutable && index_method == "index_ref" {
                    self.refuse_mut_element_of_read_only_view(
                        base_type_id,
                        store_back.is_some(),
                        trait_info.output_type,
                        span,
                    );
                }

                // `index_ref` returns `&Output`; `index_ref_mut` returns `&mut Output`.
                let ref_output_type = {
                    let mut tt = self.tysys.type_table.borrow_mut();
                    if index_method == "index_ref_mut" {
                        tt.make_mut_ref(trait_info.output_type)
                    } else {
                        tt.make_ref(trait_info.output_type)
                    }
                };

                let func = self.indexing_function_ref(&trait_info, index_method, span);

                // Record the
                // operator dispatch keyed off the `IndexExpr`'s
                // `AstId`. Reify reads `operator_dispatch[index.id]`
                // to reproduce the `*<method-call>` shape — the
                // `Ref(Output)` `return_type` is the signal that the
                // outer `Deref` wrap is needed.
                self.record_operator_dispatch(
                    id,
                    OperatorDispatch {
                        function_ref: func,
                        method_def: Some(trait_info.method_def),
                        self_kind: trait_info.self_kind,
                        arg_ref_wraps: vec![false],
                        return_type: ref_output_type,
                        needs_deref: true,
                    },
                );

                return trait_info.output_type;
            }

            let index_value_info = value_impl.or_else(|| {
                self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                    s.find_index_value_trait_impl(t, Some(index_type))
                })
            });
            if let Some((trait_info, _)) = index_value_info {
                debug_assert_key_matches(trait_info.index_type, index_type);
                if access == IndexAccess::Mutable {
                    self.refuse_mut_element_of_read_only_view(
                        base_type_id,
                        store_back.is_some(),
                        trait_info.output_type,
                        span,
                    );
                }

                let func = self.indexing_function_ref(&trait_info, "index_value", span);

                // Record the
                // operator dispatch keyed off the `IndexExpr`'s
                // `AstId`. The `return_type` (the `Output` directly,
                // not wrapped in `Ref`) is reify's signal that no
                // outer `Deref` wrap is needed — the IndexValue
                // shape returns the value by copy.
                self.record_operator_dispatch(
                    id,
                    OperatorDispatch {
                        function_ref: func,
                        method_def: Some(trait_info.method_def),
                        self_kind: trait_info.self_kind,
                        arg_ref_wraps: vec![false],
                        return_type: trait_info.output_type,
                        needs_deref: false,
                    },
                );

                return trait_info.output_type;
            }

            if self.report_unmet_trait_impl_bound(
                base_type_id,
                &[
                    CompilerItem::IndexValue,
                    CompilerItem::IndexRef,
                    CompilerItem::IndexRefMut,
                ],
                Some(index_type),
                span,
            ) {
                return TypeTable::ERROR;
            }
        }
        self.report_not_indexable(receiver, span)
    }

    /// The key type of the `Index` / `IndexAssign` impl dispatching
    /// `index_expr`'s receiver (`Index<K>` and `IndexAssign<K>` share `K`), or
    /// `None` when there is none. Lets a compound assign resolve a hoisted
    /// subscript against its key type before the target is walked.
    pub(super) fn compound_index_key_type(
        &mut self,
        index_expr: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        let recv_type = self.resolve_expr(&index_expr.expr, ctx, None);
        let base_type_id = self.tysys.through_ref(recv_type);
        if !self.tysys.has_struct_head(base_type_id) {
            return None;
        }
        let lookup_type_id = self.tysys.newtype_base_lookup(base_type_id);
        self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
            s.find_index_trait_impl(t, None)
        })
        .and_then(|(i, _)| i.index_type)
        .or_else(|| {
            self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
                s.find_index_assign_trait_impl(t, None)
            })
            .and_then(|(i, _)| i.index_type)
        })
    }

    /// Resolve an if expression
    pub(super) fn resolve_if_expr(
        &mut self,
        if_expr: &IfExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let bodies = std::iter::once(&if_expr.then_block)
            .chain(&if_expr.else_block)
            .map(BranchBody::Block);
        let literal_mix = mixes_literal_branches(bodies);
        self.resolve_branching(expected_type, literal_mix, |this, expected| {
            let settled = this.resolve_if_once(if_expr, ctx, expected);
            let mut branches = vec![this.ast_block_result_type(&if_expr.then_block)];
            branches.extend(
                if_expr
                    .else_block
                    .as_ref()
                    .map(|b| this.ast_block_result_type(b)),
            );
            (settled, branches)
        })
    }

    /// A branching expression's type by `resolve`, which answers it beside
    /// each branch's, resolved again under that type where a branch still
    /// needs it. A literal branch took the type from its siblings, its
    /// literals typed by nothing. An indefinite branch was resolved before a
    /// sibling settled the type, so it typed its parts by an unresolved
    /// `null`'s `Option<!>`: a tuple, a generic struct or a payload holding a
    /// `null`. Only the expectation reaches those parts, as an annotation does.
    ///
    /// `literal_mix`: some branches are written as literals and others not
    /// ([`mixes_literal_branches`]). With nothing expected, the first pass then
    /// holds its errors back: a nested `if` of literals would report its own
    /// disagreement before learning the type its sibling fixes. A pass kept
    /// reports them; one resolved again under the agreed type reports afresh.
    /// Only a new expectation resolves again, so nesting adds no pass.
    fn resolve_branching(
        &mut self,
        expected_type: Option<TypeId>,
        literal_mix: bool,
        mut resolve: impl FnMut(&mut Self, Option<TypeId>) -> (Settled, Vec<TypeId>),
    ) -> TypeId {
        let overlays_before = self.tuple_overlay_counts();
        let settled = self.settled_result_expectation(expected_type);
        let logger = self.logger;
        let deferred = (literal_mix && settled.is_none()).then(|| logger.defer());
        let (
            Settled {
                result: agreed,
                literal_awaits,
            },
            branches,
        ) = resolve(self, expected_type);
        let held = deferred.map(DeferScope::finish);
        let retyped = literal_awaits
            || branches
                .iter()
                .any(|&branch| self.retyped_branch(settled, agreed, branch));
        if !retyped {
            if let Some(held) = held {
                let _ = logger.replay(held);
            }
            return agreed;
        }
        // The next pass records each tuple for-of inside again; reify pairs an
        // instantiation with each walk it makes, so the first pass's go.
        for (key, instantiations) in &mut self.sem.types.tuple_overlays {
            instantiations.truncate(overlays_before.get(key).copied().unwrap_or(0));
        }
        resolve(self, Some(agreed)).0.result
    }

    /// Whether [`Self::resolve_branching`] resolves `branch` again under
    /// `agreed`, which the branches agreed on with no `settled` expectation.
    /// Its check waits for that pass.
    fn retyped_branch(&self, settled: Option<TypeId>, agreed: TypeId, branch: TypeId) -> bool {
        let table = self.tysys.type_table.borrow();
        settled.is_none() && !table.is_indefinite(agreed) && table.is_indefinite(branch)
    }

    /// [`Self::check_branch_type`] for each branch the agreed `result` does
    /// not resolve again.
    fn check_branch_types(
        &mut self,
        settled: Option<TypeId>,
        result: TypeId,
        branches: &[(TypeId, Span)],
    ) {
        for &(branch, span) in branches {
            if !self.retyped_branch(settled, result, branch) {
                self.check_branch_type(branch, result, span);
            }
        }
    }

    fn resolve_if_once(
        &mut self,
        if_expr: &IfExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> Settled {
        match &if_expr.condition {
            Condition::LetChain { elements, .. } => {
                self.record_desugar(if_expr.id, DesugarKind::IfLetChain);
                // The chain bindings are not visible in `else`, so resolve it
                // in the outer scope.
                if let Some(b) = &if_expr.else_block {
                    self.resolve_block_value(b, ctx, expected_type);
                }

                let scope = &mut ctx.enter_scope();
                self.resolve_let_chain_operands(elements, scope);
                self.resolve_block_with_position(&if_expr.then_block, scope, expected_type, true);

                // The then block resolved under the same expectation, so a
                // mismatch there is already diagnosed.
                self.settle_if_result(if_expr, expected_type, true)
            }
            Condition::Expr(expr) => {
                // Resolve the condition and both blocks for their facts; reify
                // rebuilds the `If` node. The result type is inferred from the
                // AST (`ast_block_result_type`) below.
                self.resolve_condition_expr(expr, ctx);
                self.resolve_block_value(&if_expr.then_block, ctx, expected_type);
                if let Some(b) = &if_expr.else_block {
                    self.resolve_block_value(b, ctx, expected_type);
                }
                self.settle_if_result(if_expr, expected_type, false)
            }
        }
    }

    /// The type a walked `if` yields: the settled expectation, else what the
    /// branches agree on. `then_checked`: the then block already met the expectation.
    fn settle_if_result(
        &mut self,
        if_expr: &IfExpr,
        expected_type: Option<TypeId>,
        then_checked: bool,
    ) -> Settled {
        let expected_type = self.settled_result_expectation(expected_type);
        let mut literal_awaits = false;
        // `None` once a mismatch is reported: the branches are not checked again.
        let (type_id, check_then) = if let Some(ty) = expected_type {
            (ty, Some(!then_checked))
        } else {
            let (then_type, else_type, awaits) = self.if_branch_types(if_expr);
            literal_awaits = awaits;
            // `never` is the bottom type and an indefinite branch defers to its
            // sibling, so either takes the other branch's type.
            match (
                self.agreed_branch_type(&[then_type, else_type]),
                &if_expr.else_block,
            ) {
                (Some(agreed), _) => (agreed, Some(true)),
                (None, None) => {
                    if then_type != TypeTable::UNIT {
                        let type_name = self.tysys.type_table.borrow().name(then_type);
                        let _ = self.emit(TypeError::TypeMismatch {
                            expected: UNIT_TYPE_NAME.to_string(),
                            found: type_name,
                            span: if_expr.then_block.span,
                        });
                    }
                    (TypeTable::UNIT, None)
                }
                (None, Some(else_block)) => {
                    let (then_name, else_name) = self
                        .tysys
                        .type_table
                        .borrow()
                        .names_for_mismatch(then_type, else_type);
                    let _ = self.emit(TypeError::TypeMismatch {
                        expected: then_name,
                        found: else_name,
                        span: else_block.span,
                    });
                    (then_type, None)
                }
            }
        };

        let mut blocks: Vec<&ast::Block> = vec![&if_expr.then_block];
        if let Some(eb) = &if_expr.else_block {
            blocks.push(eb);
        }
        self.report_unresolved_null_tails_in_blocks(type_id, &blocks);

        // A settled expectation skipped agreement, so each branch is checked here
        // lest one push the wrong type. An agreed type may be a join neither
        // branch was, whose row the check makes each branch's flow into. `Unit`
        // is statement position, where none is kept. A literal branch awaiting
        // `type_id` is checked by the pass resolving it again.
        if let Some(check_then) = check_then
            && type_id != TypeTable::UNIT
            && !literal_awaits
        {
            let mut branches = Vec::new();
            if check_then {
                let then_type = self.ast_block_result_type(&if_expr.then_block);
                branches.push((then_type, if_expr.then_block.span));
            }
            branches.push(match &if_expr.else_block {
                Some(eb) => (self.ast_block_result_type(eb), eb.span),
                // The implicit `else { () }` cannot produce a non-Unit type.
                None => (TypeTable::UNIT, if_expr.span),
            });
            self.check_branch_types(expected_type, type_id, &branches);
        }
        Settled {
            result: type_id,
            literal_awaits,
        }
    }

    /// Emit a `TypeMismatch` error when a branch's block-result type
    /// is incompatible with the surrounding context's expected type.
    /// `never` and `unknown` (and unresolved type-params) defer via
    /// `check_assignable`'s `Deferred` / `Compatible` rules. Used by
    /// `resolve_if_expr` (`Condition::Expr` arm) to validate then /
    /// else branches when an outer type annotation pinned the
    /// expected result type; the same rule lives inline in
    /// `resolve_match_expr` for arm bodies.
    pub(super) fn check_branch_type(&mut self, actual: TypeId, expected: TypeId, span: Span) {
        let result = self.assignable(actual, expected, span);
        if matches!(result, TypeCheckResult::Incompatible) {
            let (expected_name, found_name) = self
                .tysys
                .type_table
                .borrow()
                .names_for_mismatch(expected, actual);
            let _ = self.emit(TypeError::TypeMismatch {
                expected: expected_name,
                found: found_name,
                span,
            });
        }
    }

    /// Reports each `null` branch value that could not be reconciled with a
    /// branch construct's resolved (non-`Option`) result type. `null` is an
    /// `Option`, so against e.g. `i32` it is a type mismatch — surfaced here
    /// because `check_assignable` treats the still-`UNKNOWN` `null` leniently.
    fn report_unresolved_nulls(&self, unresolved: &[Span], result_type: TypeId) {
        for &span in unresolved {
            let expected = self.tysys.type_table.borrow().name(result_type);
            let _ = self.emit(TypeError::TypeMismatch {
                expected,
                found: "null".to_string(),
                span,
            });
        }
    }

    /// Report each unresolved-`null` tail in `blocks` against a resolved
    /// non-`Option` `result_type` (AST replacement for the
    /// `patch_unresolved_null_in_block` + `report_unresolved_nulls` pass).
    /// A `null` tail is an `Option`, so when `result_type` is itself an
    /// `Option` every tail fits and nothing is reported.
    fn report_unresolved_null_tails_in_blocks(&self, result_type: TypeId, blocks: &[&ast::Block]) {
        if self
            .tysys
            .type_table
            .borrow()
            .as_option(result_type)
            .is_some()
        {
            return;
        }
        let mut spans = Vec::new();
        let ctx = self.ctrl_flow_ctx();
        for block in blocks {
            collect_unresolved_null_tails_in_block(ctx, block, &mut spans);
        }
        self.report_unresolved_nulls(&spans, result_type);
    }

    /// Report each unresolved-`null` arm body of `match_expr` against a
    /// resolved non-`Option` `result_type` (AST replacement for the
    /// per-arm `patch_unresolved_null` + `report_unresolved_nulls` pass).
    fn report_unresolved_null_match_arms(&self, result_type: TypeId, match_expr: &ast::MatchExpr) {
        if self
            .tysys
            .type_table
            .borrow()
            .as_option(result_type)
            .is_some()
        {
            return;
        }
        let mut spans = Vec::new();
        let ctx = self.ctrl_flow_ctx();
        for arm in &match_expr.arms {
            collect_unresolved_null_tails(ctx, &arm.body, &mut spans);
        }
        self.report_unresolved_nulls(&spans, result_type);
    }

    /// Report each `break <label>: null` value inside `block` against a
    /// resolved non-`Option` `result_type` (AST replacement for the
    /// `NullBreakPatcher` pass).
    fn report_unresolved_null_breaks(&self, result_type: TypeId, block: &ast::Block, label: &str) {
        if self
            .tysys
            .type_table
            .borrow()
            .as_option(result_type)
            .is_some()
        {
            return;
        }
        let spans = {
            let ctx = self.ctrl_flow_ctx();
            collect_unresolved_null_breaks(ctx, block, label)
        };
        self.report_unresolved_nulls(&spans, result_type);
    }

    /// The types an `if`'s two branches settle on, after a literal branch
    /// adopts its sibling's type, and whether one awaits resolving again under
    /// it. `if let` agrees its branches here too.
    fn if_branch_types(&mut self, if_expr: &IfExpr) -> (TypeId, TypeId, bool) {
        let mut then_type = self.ast_block_result_type(&if_expr.then_block);
        let mut else_type = if_expr
            .else_block
            .as_ref()
            .map_or(TypeTable::UNIT, |b| self.ast_block_result_type(b));
        let mut awaits = false;

        if then_type != else_type
            && let Some(eb) = &if_expr.else_block
        {
            let then_body = BranchBody::Block(&if_expr.then_block);
            let else_body = BranchBody::Block(eb);
            if let Some(t) = self.coerce_numeric_literal_tail(else_body, then_type) {
                else_type = t;
            } else if let Some(t) = self.coerce_numeric_literal_tail(then_body, else_type) {
                then_type = t;
            } else if !self.is_literal_branch(then_body, then_type)
                && self.literal_branch_awaits(else_body, else_type, then_type)
            {
                else_type = then_type;
                awaits = true;
            } else if !self.is_literal_branch(else_body, else_type)
                && self.literal_branch_awaits(then_body, then_type, else_type)
            {
                then_type = else_type;
                awaits = true;
            }
        }
        let mut branches = [then_type, else_type];
        self.settle_branch_holes(&mut branches, None);
        (branches[0], branches[1], awaits)
    }

    /// Give a numeric-literal branch tail the type a sibling branch fixed, as
    /// the coercion in `let x: T = <branch>` does. `None` when none applied.
    fn coerce_numeric_literal_tail(
        &mut self,
        body: BranchBody<'_>,
        target: TypeId,
    ) -> Option<TypeId> {
        let tails = self.branch_literal_tails(body, target)?;
        if !self.numeric_tails_land_on(&tails, target) {
            return None;
        }
        for literal in tails.literals {
            // A refusal leaves the earlier literals retargeted, which is
            // harmless: the caller's mismatch aborts before WIR build.
            self.try_coerce_numeric_literal(literal, target)?;
        }
        for branch in tails.branches {
            self.record_expression_type(branch, target);
        }
        Some(target)
    }

    /// The tails `body` has to retarget to land on `target`. `None` when one
    /// of them is neither a literal nor already `target`: the caller then
    /// retargets nothing and reports the branches as written.
    fn branch_literal_tails<'a>(
        &self,
        body: BranchBody<'a>,
        target: TypeId,
    ) -> Option<LiteralTails<'a>> {
        let mut tails = LiteralTails::default();
        let all_collected = match body {
            BranchBody::Expr(expr) => self.collect_literal_tails(expr, target, &mut tails),
            BranchBody::Block(block) => self.collect_block_literal_tails(block, target, &mut tails),
        };
        all_collected.then_some(tails)
    }

    fn collect_literal_tails<'a>(
        &self,
        expr: &'a ast::Expr,
        target: TypeId,
        out: &mut LiteralTails<'a>,
    ) -> bool {
        match expr {
            ast::Expr::Block(block) => self.collect_block_literal_tails(block, target, out),
            ast::Expr::If(if_expr) => self.collect_if_literal_tails(if_expr, target, out),
            ast::Expr::Match(match_expr) => {
                self.collect_match_literal_tails(match_expr, target, out)
            }
            _ if is_numeric_literal_expr(expr) => {
                out.literals.push(expr);
                true
            }
            _ if is_literal_expr(expr) => {
                out.contextual.push(expr);
                true
            }
            _ => self
                .ast_expr_type(expr)
                .is_some_and(|ty| agrees_with_target(ty, target)),
        }
    }

    fn collect_block_literal_tails<'a>(
        &self,
        block: &'a ast::Block,
        target: TypeId,
        out: &mut LiteralTails<'a>,
    ) -> bool {
        match block.stmts.last() {
            Some(ast::Stmt::Expr(e)) => self.collect_literal_tails(&e.expr, target, out),
            // `block_result_type` reads a trailing `if` / `match` statement as
            // the block's value, so `else { if … }` retargets like `else if …`.
            Some(ast::Stmt::If(if_expr)) => self.collect_if_literal_tails(if_expr, target, out),
            Some(ast::Stmt::Match(match_expr)) => {
                self.collect_match_literal_tails(match_expr, target, out)
            }
            // No expression tail to retarget, so the block has to agree already.
            _ => agrees_with_target(self.ast_block_result_type(block), target),
        }
    }

    /// Whether a branch has no type of its own for the result to be read from:
    /// every tail is written as a literal, or is a numeric literal or already
    /// of the type those take.
    fn is_literal_branch(&self, body: BranchBody<'_>, body_type: TypeId) -> bool {
        is_literal_tailed(body)
            || self
                .branch_literal_tails(body, body_type)
                .is_some_and(|tails| self.numeric_tails_land_on(&tails, body_type))
    }

    /// Whether retargeting `tails`' numeric literals lands the branch on
    /// `target`: there is one to retarget, and every other literal tail is
    /// `target` already.
    fn numeric_tails_land_on(&self, tails: &LiteralTails<'_>, target: TypeId) -> bool {
        !tails.literals.is_empty()
            && tails
                .contextual
                .iter()
                .all(|&tail| self.ast_expr_type(tail) == Some(target))
    }

    /// Whether a branch of `body_type` written wholly as literals is to be
    /// resolved again under `fixed`, the type its other branches agree on. Its
    /// literals were typed with nothing expected, and resolving again types
    /// them as `let x: T = <literal>` does. An undecided `fixed` would type
    /// them by nothing again, and under `()` only `()` resolves, which agrees
    /// already.
    fn literal_branch_awaits(
        &self,
        body: BranchBody<'_>,
        body_type: TypeId,
        fixed: TypeId,
    ) -> bool {
        body_type != fixed
            && fixed != TypeTable::NEVER
            && fixed != TypeTable::UNIT
            && !self.is_undecided_branch(fixed)
            && is_literal_tailed(body)
    }

    /// The two halves of an `if`. A missing `else` is `()`, which no numeric
    /// target accepts.
    fn collect_if_literal_tails<'a>(
        &self,
        if_expr: &'a IfExpr,
        target: TypeId,
        out: &mut LiteralTails<'a>,
    ) -> bool {
        let Some(else_block) = &if_expr.else_block else {
            return false;
        };
        out.branches.push(if_expr.id);
        self.collect_block_literal_tails(&if_expr.then_block, target, out)
            && self.collect_block_literal_tails(else_block, target, out)
    }

    fn collect_match_literal_tails<'a>(
        &self,
        match_expr: &'a ast::MatchExpr,
        target: TypeId,
        out: &mut LiteralTails<'a>,
    ) -> bool {
        out.branches.push(match_expr.id);
        match_expr
            .arms
            .iter()
            .all(|arm| self.collect_literal_tails(&arm.body, target, out))
    }

    /// The type a set of branches agrees on, `None` when they disagree — the
    /// caller reports that in its own terms. The one place branch agreement is
    /// decided: `if`, `if let` and `match` all route here.
    pub(super) fn agreed_branch_type(&self, branches: &[TypeId]) -> Option<TypeId> {
        let mut agreed: Option<TypeId> = None;
        for &branch in branches {
            agreed = Some(match agreed {
                None => branch,
                Some(acc) => self.agree_two_branches(acc, branch)?,
            });
        }
        agreed
    }

    /// Solve the inference holes `branches` carry against the expected type, or
    /// else a settled sibling, and apply them.
    pub(super) fn settle_branch_holes(
        &mut self,
        branches: &mut [TypeId],
        expected_type: Option<TypeId>,
    ) {
        if !branches.iter().any(|&t| self.type_has_infer_hole(t)) {
            return;
        }
        let target = expected_type
            .filter(|&t| t != TypeTable::UNKNOWN)
            .or_else(|| {
                branches
                    .iter()
                    .copied()
                    .find(|&t| t != TypeTable::NEVER && !self.is_undecided_branch(t))
            });
        if let Some(target) = target {
            for &branch in &*branches {
                self.equate(branch, target);
            }
        } else {
            // No branch is decided alone, yet each may decide what another
            // leaves open: `Ok(v)` settles `Result`'s `T`, `Err("x")` its `E`.
            // One branch gathers what every other decides, then hands it back.
            let at = branches
                .iter()
                .position(|&t| t != TypeTable::NEVER)
                .expect("a branch carrying a hole is not `!`");
            let others = || (0..branches.len()).filter(move |&i| i != at);
            for i in others() {
                let sibling = self.apply_infer_holes(branches[i]);
                self.equate(branches[at], sibling);
            }
            let hub = self.apply_infer_holes(branches[at]);
            for i in others() {
                self.equate(branches[i], hub);
            }
        }
        for branch in branches {
            *branch = self.apply_infer_holes(*branch);
        }
    }

    fn agree_two_branches(&self, a: TypeId, b: TypeId) -> Option<TypeId> {
        if a == b {
            return Some(a);
        }
        if a == TypeTable::NEVER {
            return Some(b);
        }
        if b == TypeTable::NEVER {
            return Some(a);
        }
        // An indefinite branch defers to one carrying an inference variable,
        // which defers to a decided one: `if c { null } else { Some(1) }`
        // with the literal still pending is an `Option` of its variable.
        match self.branch_decidedness(a).cmp(&self.branch_decidedness(b)) {
            Ordering::Less => Some(b),
            Ordering::Greater => Some(a),
            Ordering::Equal => self.tysys.type_table.borrow_mut().branch_join(a, b),
        }
    }

    /// How far a branch's type is decided.
    fn branch_decidedness(&self, branch: TypeId) -> Decidedness {
        if self.tysys.type_table.borrow().is_indefinite(branch) {
            Decidedness::Indefinite
        } else if self.type_has_infer_hole(branch) {
            Decidedness::Holey
        } else {
            Decidedness::Decided
        }
    }

    /// A pattern's scrutinee, where a `&mut xs[i]` is a scoped `&mut` the
    /// match stores back.
    pub(super) fn resolve_scrutinee(
        &mut self,
        scrutinee: &ast::Expr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let ctx = &mut ctx.scoping_subscripts(None, std::slice::from_ref(scrutinee));
        self.resolve_expr(scrutinee, ctx, None)
    }

    pub(super) fn resolve_match_expr(
        &mut self,
        match_expr: &ast::MatchExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let bodies = match_expr
            .arms
            .iter()
            .map(|arm| BranchBody::Expr(&arm.body));
        let literal_mix = mixes_literal_branches(bodies);
        self.resolve_branching(expected_type, literal_mix, |this, expected| {
            let settled = this.resolve_match_once(match_expr, ctx, expected);
            let arms = match_expr
                .arms
                .iter()
                .filter_map(|arm| this.ast_expr_type(&arm.body))
                .collect();
            (settled, arms)
        })
    }

    fn resolve_match_once(
        &mut self,
        match_expr: &ast::MatchExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> Settled {
        let mut scrutinee_type = self.resolve_scrutinee(&match_expr.expr, ctx);

        // Resolve each arm for its facts (binding + guard + body). Surface only
        // the arm bodies' `(type_id, span)` — reify rebuilds the match node, so
        // no `TirMatchArm` is retained.
        let mut arm_bodies: Vec<(TypeId, Span)> = match_expr
            .arms
            .iter()
            .map(|arm| self.resolve_match_arm(arm, scrutinee_type, ctx, expected_type))
            .collect();
        let expected_type = self.settled_result_expectation(expected_type);

        let mut arm_types: Vec<TypeId> = arm_bodies.iter().map(|&(t, _)| t).collect();
        self.settle_branch_holes(&mut arm_types, expected_type);
        for ((t, _), settled) in arm_bodies.iter_mut().zip(arm_types) {
            *t = settled;
        }
        // A hole from a generic scrutinee (`match gen() { … }`) flows through
        // the bindings into the arm bodies (same `TypeId`).
        scrutinee_type = self.apply_infer_holes(scrutinee_type);

        self.check_match_exhaustiveness(&match_expr.arms, scrutinee_type, match_expr.span);

        // A literal arm holds its default type for want of a sibling saying
        // otherwise, so it is in no position to fix the result: without this,
        // `match k { 1 => 0, _ => a }` resolves to `i32` and rejects the `u64`
        // arm, while the same match with its arms swapped compiles.
        let literal_arms: Vec<bool> = match_expr
            .arms
            .iter()
            .zip(&arm_bodies)
            .map(|(arm, &(arm_type, _))| {
                self.is_literal_branch(BranchBody::Expr(&arm.body), arm_type)
            })
            .collect();

        let type_id = expected_type.unwrap_or_else(|| {
            // Skip `never`-typed arms: `never` is the bottom type and is compatible
            // with any type, so the match result type is determined by the non-never arms.
            //
            // Also skip arms whose type is indefinite: a sibling arm with a
            // fully-resolved type (e.g. `Option::Some(s)` where `s: String`)
            // wins, and we patch the unresolved arm bodies below.
            let tt = self.tysys.type_table.borrow();
            arm_bodies
                .iter()
                .zip(&literal_arms)
                .filter(|&(_, is_literal)| !*is_literal)
                .map(|((t, _), _)| *t)
                .find(|&t| t != TypeTable::NEVER && !tt.is_indefinite(t))
                .or_else(|| {
                    arm_bodies
                        .iter()
                        .map(|(t, _)| *t)
                        .find(|&t| t != TypeTable::NEVER && !tt.is_indefinite(t))
                })
                .or_else(|| {
                    arm_bodies
                        .iter()
                        .map(|(t, _)| *t)
                        .find(|&t| t != TypeTable::NEVER)
                })
                .unwrap_or_else(|| {
                    // All arms return `never` — the match itself is `never`.
                    arm_bodies
                        .first()
                        .map(|(t, _)| *t)
                        .unwrap_or(TypeTable::UNIT)
                })
        });

        // Whichever order the arms are written in: the first-arm pick above
        // would make a parent-typed later arm a mismatch.
        let type_id = if expected_type.is_some() {
            type_id
        } else {
            arm_bodies.iter().fold(type_id, |acc, (arm_type, _)| {
                self.agreed_branch_type(&[acc, *arm_type]).unwrap_or(acc)
            })
        };

        self.report_unresolved_null_match_arms(type_id, match_expr);

        // Retarget literal arms to the unified type before the arm-agreement
        // check below would reject their `i32`/`f64` default. One a
        // non-literal arm fixed is resolved again under it where it cannot be
        // retargeted in place.
        let fixed_by_non_literal = arm_bodies
            .iter()
            .zip(&literal_arms)
            .any(|(&(arm_type, _), &is_literal)| !is_literal && arm_type == type_id);
        let mut literal_awaits = false;
        for (i, arm) in match_expr.arms.iter().enumerate() {
            let body = BranchBody::Expr(&arm.body);
            if arm_bodies[i].0 == type_id {
                continue;
            }
            if let Some(t) = self.coerce_numeric_literal_tail(body, type_id) {
                arm_bodies[i].0 = t;
            } else if expected_type.is_none()
                && fixed_by_non_literal
                && self.literal_branch_awaits(body, arm_bodies[i].0, type_id)
            {
                literal_awaits = true;
            }
        }

        // Reject arms whose body type disagrees with the match's result type;
        // otherwise the wasm result is picked from one arm while another pushes
        // something else. Skipped at `Unit`, which is statement position —
        // `translate_match` drops each arm's value there — and where a literal
        // arm awaits the pass that checks it.
        if type_id != TypeTable::UNIT && !literal_awaits {
            self.check_branch_types(expected_type, type_id, &arm_bodies);
        }

        // No analysis reads a resolved match structure — missing-return walks
        // the arms off the AST in `control_flow.rs`.
        Settled {
            result: type_id,
            literal_awaits,
        }
    }

    /// Resolve one match arm for its facts: bind the arm pattern into `ctx`,
    /// resolve the optional guard, and resolve the body. Returns the body's
    /// `(type_id, span)` so `resolve_match_expr` can compute the match result
    /// type and run arm-agreement diagnostics. No `TirMatchArm` / `TirPattern`
    /// is built — reify rebuilds the match node from the AST, and
    /// exhaustiveness now reads the AST arms directly.
    pub(super) fn resolve_match_arm(
        &mut self,
        arm: &MatchArm,
        scrutinee_type: TypeId,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> (TypeId, Span) {
        let ctx = &mut ctx.enter_scope();
        self.resolve_if_pattern(&arm.pattern, scrutinee_type, ctx, arm.span);
        if let Some(g) = arm.guard.as_ref() {
            self.resolve_condition_expr(g, ctx);
        }
        let body_type = self.resolve_expr(&arm.body, ctx, expected_type);
        (body_type, arm.body.span())
    }

    /// Report the values no guardless arm covers, and the arms no value can
    /// reach. A guarded arm covers nothing.
    fn check_match_exhaustiveness(
        &mut self,
        arms: &[MatchArm],
        scrutinee_type: TypeId,
        span: Span,
    ) {
        // An ill-typed scrutinee was reported where it was typed; its patterns
        // classify as nothing.
        if matches!(scrutinee_type, TypeTable::ERROR | TypeTable::UNKNOWN) {
            return;
        }
        // An arm that failed to resolve was reported there, and coverage over
        // the rest would report its absence again.
        let Some(classified) = arms
            .iter()
            .map(|arm| {
                let pattern = self.exh_pattern(&arm.pattern, scrutinee_type)?;
                Some((arm.guard.is_none(), pattern))
            })
            .collect::<Option<Vec<(bool, Pat)>>>()
        else {
            return;
        };
        let reached = exhaustiveness::reached_arms(&classified);
        self.check_range_overlaps(&classified, &reached, span);
        self.check_unreachable_arms(arms, &classified, &reached);

        let guardless: Vec<&Pat> = classified
            .iter()
            .filter(|(guardless, _)| *guardless)
            .map(|(_, pattern)| pattern)
            .collect();
        let missing = exhaustiveness::uncovered(&guardless);
        if missing.is_empty() {
            return;
        }
        let message = if matches!(missing.as_slice(), [Witness::Wild]) {
            let tt = self.tysys.type_table.borrow();
            let is_resource = matches!(
                tt.get(tt.scrutinee_structure_head(scrutinee_type)),
                ResolvedType::Resource { .. }
            );
            if is_resource {
                "non-exhaustive match: type patterns cannot cover every type the host may \
                 hand back; add a final `_` arm"
            } else {
                "non-exhaustive match: add a final `_` arm"
            }
            .to_string()
        } else {
            let rendered: Vec<String> = missing.iter().map(ToString::to_string).collect();
            format!(
                "non-exhaustive match: missing {}",
                Self::format_missing_cases(&rendered)
            )
        };
        let _ = self.emit(TypeError::InvalidPattern { message, span });
    }

    /// Project an AST pattern onto the shape coverage reads, asked of the
    /// structure its type wraps. `None` for a pattern that failed to resolve.
    fn exh_pattern(&mut self, pattern: &ast::Pattern, written_type: TypeId) -> Option<Pat> {
        let scrutinee_type = self
            .tysys
            .type_table
            .borrow()
            .scrutinee_structure_head(written_type);
        // A float type's limit is the one value it holds.
        if let Some(point) = util::float_limit_pattern(pattern, &self.tysys.resolutions) {
            return self.exh_instance_pattern(&point, scrutinee_type);
        }
        Some(match pattern {
            ast::Pattern::Error(_) => return None,
            ast::Pattern::Wildcard => Pat::Wild,
            ast::Pattern::Ident { .. } | ast::Pattern::MutIdent { .. } => Pat::Wild,
            ast::Pattern::Literal(lit) => return self.exh_literal(lit, scrutinee_type),
            ast::Pattern::Variant {
                variant_name,
                variant_qualifier,
                bindings,
                ..
            } => {
                return self.exh_variant(
                    variant_name,
                    variant_qualifier.as_ref(),
                    bindings,
                    written_type,
                );
            }
            ast::Pattern::Or(alternatives) => Pat::Or(
                alternatives
                    .iter()
                    .map(|alt| self.exh_pattern(alt, written_type))
                    .collect::<Option<_>>()?,
            ),
            ast::Pattern::Range {
                start, end, kind, ..
            } => return self.exh_range(start, end, *kind, scrutinee_type),
            // A global shows its value only when the match runs.
            ast::Pattern::Equal { operand, .. } => match &**operand {
                ast::Pattern::Ident { .. } => Pat::Opaque,
                _ => return self.exh_pattern(operand, written_type),
            },
            ast::Pattern::Tuple(patterns, _) => {
                let types = self
                    .tysys
                    .type_table
                    .borrow()
                    .tuple_representation(scrutinee_type)?;
                let elements = types
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| {
                        patterns
                            .get(i)
                            .map_or(Some(Pat::Wild), |p| self.exh_pattern(p, ty))
                    })
                    .collect::<Option<_>>()?;
                Pat::Product {
                    fields: None,
                    elements,
                }
            }
            ast::Pattern::Struct { fields, .. } => {
                let declared = self.struct_field_types(scrutinee_type)?;
                let elements = declared
                    .iter()
                    .map(|(name, ty)| {
                        fields
                            .iter()
                            .find(|f| f.field_name == *name)
                            .map_or(Some(Pat::Wild), |f| self.exh_pattern(&f.pattern, *ty))
                    })
                    .collect::<Option<_>>()?;
                Pat::Product {
                    fields: Some(declared.into_iter().map(|(name, _)| name).collect()),
                    elements,
                }
            }
            ast::Pattern::Typed {
                id, pattern: inner, ..
            } => {
                let target = *self.sem.types.pattern_ascriptions.get(id).expect(
                    "a match arm's type pattern is resolved before its exhaustiveness is checked",
                );
                if self
                    .tysys
                    .type_table
                    .borrow()
                    .is_resource_narrowing(scrutinee_type, target)
                {
                    Pat::Narrow(target)
                } else {
                    return self.exh_pattern(inner, target);
                }
            }
        })
    }

    /// A struct's fields in declaration order, typed at this instance.
    pub(super) fn struct_field_types(&self, struct_type: TypeId) -> Option<Vec<(String, TypeId)>> {
        let resolved = self.tysys.type_table.borrow().get(struct_type).clone();
        let (info, frame) = match resolved {
            ResolvedType::Struct {
                def: StructDef::Decl(decl),
                type_args,
            } if !type_args.is_empty() => (
                self.struct_fields_of_type(struct_type)?,
                Some((decl, type_args)),
            ),
            ResolvedType::Struct { def, .. } => (self.lookup_struct_fields_of(def)?, None),
            _ => return None,
        };
        Some(
            info.fields
                .iter()
                .map(|(name, ty, _)| {
                    let ty = match &frame {
                        Some((decl, args)) => self.tysys.substitute_type_params(*ty, *decl, args),
                        None => *ty,
                    };
                    (name.clone(), ty)
                })
                .collect(),
        )
    }

    /// Whether `ty` has no value: `!`, or a type each of whose values would hold one.
    pub(super) fn is_uninhabited(&self, ty: TypeId) -> bool {
        self.is_uninhabited_within(ty, &mut CutWalk::new(true))
    }

    /// `walk` holds the types being asked about further out. One met again
    /// inside itself has no finite value, so it answers `true`.
    fn is_uninhabited_within(&self, ty: TypeId, walk: &mut CutWalk<TypeId>) -> bool {
        let (head, elems) = {
            let tt = self.tysys.type_table.borrow();
            let head = tt.representation_head(ty);
            if tt.is_never(head) {
                return true;
            }
            (head, tt.as_tuple(head))
        };
        walk.visit(head, |walk| {
            if let Some(elems) = elems {
                elems.iter().any(|&t| self.is_uninhabited_within(t, walk))
            } else if let Some(fields) = self.struct_field_types(head) {
                fields
                    .iter()
                    .any(|&(_, t)| self.is_uninhabited_within(t, walk))
            } else if let Some(payloads) = self.tysys.case_payload_types(head) {
                payloads
                    .iter()
                    .all(|&t| self.is_uninhabited_within(t, walk))
            } else {
                false
            }
        })
        .answer
    }

    /// Report the arms no value reaches. Coverage reads no types, so a
    /// type-pattern arm an earlier narrowing already takes is found by type.
    fn check_unreachable_arms(
        &self,
        arms: &[MatchArm],
        classified: &[(bool, Pat)],
        reached: &[bool],
    ) {
        let messages: Vec<(Span, String)> = classified
            .iter()
            .enumerate()
            .filter_map(|(later, (_, pattern))| {
                let message = self
                    .narrowed_past(&classified[..later], pattern)
                    .or_else(|| {
                        (!reached[later]).then(|| {
                            "unreachable arm: the arms before it take every value it matches"
                                .to_string()
                        })
                    })?;
                Some((arms[later].span, message))
            })
            .collect();
        for (span, message) in messages {
            let _ = self.emit(TypeError::InvalidPattern { message, span });
        }
    }

    /// Why `pattern` is dead when an earlier guardless narrowing takes every
    /// value of its type.
    fn narrowed_past(&self, earlier: &[(bool, Pat)], pattern: &Pat) -> Option<String> {
        let Pat::Narrow(target) = pattern else {
            return None;
        };
        let tt = self.tysys.type_table.borrow();
        earlier
            .iter()
            .find_map(|(guardless, earlier)| match earlier {
                Pat::Narrow(earlier)
                    if *guardless
                        && (earlier == target || tt.is_resource_narrowing(*earlier, *target)) =>
                {
                    Some(format!(
                        "unreachable arm: every `{}` is `{}`, which an earlier arm already takes",
                        tt.name(*target),
                        tt.name(*earlier)
                    ))
                }
                _ => None,
            })
    }

    fn exh_literal(&mut self, lit: &Literal, scrutinee_type: TypeId) -> Option<Pat> {
        // A literal that names no value of the scrutinee was reported where it
        // was lexed or resolved.
        let pattern = match lit {
            Literal::Number(..) | Literal::Byte(_) | Literal::Char(_) | Literal::Bool(_) => {
                util::literal_pattern(lit).ok()?
            }
            Literal::String(..) => {
                return (!self.string_pattern_mismatch(scrutinee_type)).then_some(Pat::Opaque);
            }
            // `null` is the `None` case where the scrutinee has one.
            Literal::Null => {
                let none = self
                    .tysys
                    .type_table
                    .borrow()
                    .compiler_variant_case_name(CompilerItem::OptionNone)
                    .to_string();
                return if self.is_known_case_of_type(scrutinee_type, &none, None) {
                    self.exh_case(scrutinee_type, &none, None)
                } else {
                    Some(Pat::Opaque)
                };
            }
            _ => return Some(Pat::Opaque),
        };
        self.exh_instance_pattern(&pattern, scrutinee_type)
    }

    /// A literal, float or range pattern as coverage reads it. `None` for one
    /// that names no value of `scrutinee_type`, reported where it resolved.
    fn exh_instance_pattern(
        &self,
        pattern: &InstancePattern,
        scrutinee_type: TypeId,
    ) -> Option<Pat> {
        // What a pattern on a type parameter names is decided per instance.
        if !util::settles_literal_patterns(&self.tysys.type_table.borrow(), scrutinee_type) {
            return util::unsettled_pattern_errors(pattern)
                .is_empty()
                .then_some(Pat::Opaque);
        }
        let settled =
            util::settle_instance_pattern(pattern, scrutinee_type, &self.tysys.type_table.borrow())
                .ok()?;
        if let util::SettledPattern::Literal(TirLiteralPattern::Bool(b)) = settled {
            return Some(Pat::Bool(b));
        }
        let (lo, hi) = settled.keys();
        self.tysys.exh_int(lo, hi, scrutinee_type)
    }

    /// The case `name` of the enum or variant `scrutinee_type`, its payload
    /// pattern classified at the payload's type.
    fn exh_case(
        &mut self,
        scrutinee_type: TypeId,
        name: &str,
        payload: Option<&ast::Pattern>,
    ) -> Option<Pat> {
        if let Some(enum_info) = self.tysys.enum_of_type(scrutinee_type) {
            let cases: Rc<[Case]> = enum_info
                .cases
                .iter()
                .map(|c| Case {
                    name: c.name.clone(),
                    has_payload: false,
                    inhabited: true,
                    is_null: false,
                })
                .collect();
            let index = cases.iter().position(|c| c.name == name)?;
            return Some(Pat::Case {
                cases,
                index,
                payload: None,
            });
        }
        let variant_info = self.tysys.variant_of_type(scrutinee_type).cloned()?;
        let (index, _) = variant_info.case_named(name)?;
        let payload_types = self.tysys.case_payload_types(scrutinee_type)?;
        let is_option = self
            .tysys
            .type_table
            .borrow()
            .as_option(scrutinee_type)
            .is_some();
        let cases: Rc<[Case]> = variant_info
            .cases
            .iter()
            .zip(&payload_types)
            .map(|(c, &payload_type)| {
                let has_payload = c.has_payload(&self.tysys.type_table.borrow());
                Case {
                    name: c.name.clone(),
                    has_payload,
                    inhabited: !self.is_uninhabited(payload_type),
                    is_null: is_option && !has_payload,
                }
            })
            .collect();
        // A case no value reaches was reported where its pattern was resolved.
        if !cases[index].inhabited {
            return None;
        }
        let payload = match payload.filter(|_| cases[index].has_payload) {
            Some(p) => Some(Box::new(self.exh_pattern(p, payload_types[index])?)),
            None => None,
        };
        Some(Pat::Case {
            cases,
            index,
            payload,
        })
    }

    fn exh_variant(
        &mut self,
        variant_name: &str,
        variant_qualifier: Option<&ast::Type>,
        bindings: &[ast::Pattern],
        written_type: TypeId,
    ) -> Option<Pat> {
        let scrutinee_type = self
            .tysys
            .type_table
            .borrow()
            .scrutinee_structure_head(written_type);
        let normalized = self
            .strip_ns_prefix(variant_name)
            .unwrap_or(variant_name)
            .to_string();

        // A path that is no case: an associated constant is its value, a
        // namespaced global an opaque constant.
        if bindings.is_empty()
            && !self.is_known_case_of_type(written_type, &normalized, variant_qualifier)
        {
            let Some(AssocConstSig {
                value: const_expr, ..
            }) = self
                .tysys
                .associated_constant_qualified(variant_qualifier, variant_name)
            else {
                if self
                    .namespaced_constant(variant_qualifier, variant_name)
                    .is_some()
                {
                    return Some(Pat::Opaque);
                }
                let is_bare =
                    variant_qualifier.is_none() && split_local_method(variant_name).is_none();
                return is_bare.then_some(Pat::Wild);
            };
            return Some(match &const_expr {
                ast::Expr::Literal(lit) if !matches!(lit.value, Literal::Null) => {
                    match self.exh_literal(&lit.value, scrutinee_type) {
                        Some(pattern @ (Pat::Int { .. } | Pat::Bool(_))) => pattern,
                        _ => Pat::Opaque,
                    }
                }
                _ => Pat::Opaque,
            });
        }

        // A mismatched qualifier was reported where the pattern was resolved.
        if !self.pattern_qualifier_matches_scrutinee(written_type, variant_qualifier) {
            return None;
        }
        self.exh_case(scrutinee_type, &normalized, bindings.first())
    }

    fn exh_range(
        &self,
        start: &ast::Pattern,
        end: &ast::Pattern,
        kind: ast::RangeKind,
        scrutinee_type: TypeId,
    ) -> Option<Pat> {
        // Bad or empty bounds were reported where the pattern was resolved.
        let inclusive = matches!(kind, ast::RangeKind::Inclusive);
        let Some(pattern) = util::range_pattern(start, end, inclusive, &self.tysys.resolutions)
        else {
            // A constant bound's value shows only when the match runs.
            let resolved = [start, end].into_iter().all(|bound| {
                util::range_bound(bound, &self.tysys.resolutions).is_some_and(|b| b.is_ok())
                    || self.names_pattern_constant(bound)
            });
            return resolved.then_some(Pat::Opaque);
        };
        self.exh_instance_pattern(&pattern.ok()?, scrutinee_type)
    }

    fn format_missing_cases(cases: &[String]) -> String {
        match cases.len() {
            1 => format!("case `{}`", cases[0]),
            2 => format!("cases `{}` and `{}`", cases[0], cases[1]),
            _ => {
                let last = &cases[cases.len() - 1];
                let rest: Vec<String> = cases[..cases.len() - 1]
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect();
                format!("cases {}, and `{last}`", rest.join(", "))
            }
        }
    }

    fn collect_ranges_from_pattern(pattern: &Pat) -> Vec<(i128, i128)> {
        match pattern {
            Pat::Int { lo, hi, .. } => vec![(*lo, *hi)],
            Pat::Or(alts) => alts
                .iter()
                .flat_map(Self::collect_ranges_from_pattern)
                .collect(),
            _ => vec![],
        }
    }

    /// Report two reachable guardless arms taking some value in common. An
    /// arm taking none of its own is unreachable, reported as such.
    fn check_range_overlaps(&self, classified: &[(bool, Pat)], reached: &[bool], span: Span) {
        let mut ranges: Vec<(i128, i128, usize)> = classified
            .iter()
            .enumerate()
            .filter(|&(arm, (guardless, _))| *guardless && reached[arm])
            .flat_map(|(arm, (_, pat))| {
                Self::collect_ranges_from_pattern(pat)
                    .into_iter()
                    .map(move |(lo, hi)| (lo, hi, arm))
            })
            .collect();
        ranges.sort_unstable();
        // Until two arms overlap, another arm reaching `lo` would overlap the
        // furthest-reaching range too, so that range alone decides.
        let mut furthest: Option<(i128, usize)> = None;
        for (lo, hi, arm) in ranges {
            if let Some((end, other)) = furthest {
                if other != arm && lo <= end {
                    let _ = self.emit(TypeError::InvalidPattern {
                        message: "overlapping range patterns in match arms".to_string(),
                        span,
                    });
                    return;
                }
                if hi <= end {
                    continue;
                }
            }
            furthest = Some((hi, arm));
        }
    }

    /// The outer bindings `closure` may write, its nested closures included. A
    /// place names its root ident (`point.x`, `arr[i]` name the root).
    pub(super) fn collect_capture_writes(closure: &ast::ClosureExpr) -> CaptureWrites {
        let mut collector = CaptureWritesCollector {
            writes: CaptureWrites::default(),
            shadowed: Vec::new(),
        };
        collector.closure_body(closure);
        collector.writes
    }

    /// Whether the cast is the one `Shared::new` makes a cell with: a `&mut T`
    /// to the `Shared<T>` it is stored as, in the module declaring `Shared`.
    /// Anywhere else it would let a cell alias a variable.
    fn cast_is_shared_new(&self, source: TypeId, target: TypeId) -> bool {
        let tt = self.tysys.type_table.borrow();
        matches!(tt.get(target), ResolvedType::Shared(_))
            && tt.cast_makes_cell(source, target)
            && tt.impl_home(target).as_ref() == Some(&self.current_module_source)
    }

    /// Whether the cast holds whatever the hints would say: an operand that
    /// yields no value or already failed, a newtype step, or one a
    /// `ReflectNewtype` bound proves for every type that settles it.
    fn cast_needs_no_judgment(&mut self, source: TypeId, target: TypeId) -> bool {
        let (source, target) = {
            let tt = self.tysys.type_table.borrow();
            let (mut source, mut target) = (source, target);
            let mut outermost = true;
            loop {
                if imposes_no_representation(&tt, source)
                    || imposes_no_representation(&tt, target)
                    || tt.share_common_base(source, target)
                {
                    return true;
                }
                // A newtype step a bound proves holds behind a reference too.
                // Only the outermost `&mut` narrows to `&`, as `ref_cast_hint`
                // judges: through an inner one, a `&` stored in the slot would
                // still read as `&mut` from the source.
                match (reference_parts(&tt, source), reference_parts(&tt, target)) {
                    (Some((from_mut, from)), Some((to_mut, to)))
                        if from_mut == to_mut || (outermost && from_mut) =>
                    {
                        (source, target) = (from, to);
                        outermost = false;
                    }
                    _ => break (source, target),
                }
            }
        };
        [(source, target), (target, source)]
            .into_iter()
            .any(|(newtype, other)| {
                self.newtype_base_bound(newtype).is_some_and(|base| {
                    self.tysys
                        .type_table
                        .borrow()
                        .share_common_base(base, other)
                })
            })
    }

    /// The `Base` a `ReflectNewtype<Base = …>` bound on the type parameter
    /// `ty` names, or `None` where `ty` carries no such bound.
    fn newtype_base_bound(&mut self, ty: TypeId) -> Option<TypeId> {
        let base = self
            .bound_assoc_bindings(ty, CompilerItem::ReflectNewtype, REFLECT_NEWTYPE_BASE)
            .into_iter()
            .next()?;
        Some(self.resolve_type(&base))
    }

    pub(super) fn resolve_cast(
        &mut self,
        cast: &ast::CastExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // A cast names its own result type, so nothing downstream reports an
        // unresolved target: reify's `ann_expression_types` filters the
        // recorded `UNKNOWN` out and its `.expect` is what fails instead.
        if self.reject_unresolved_annotation(&cast.target_type) {
            return TypeTable::ERROR;
        }
        let target_type = self.with_writable_holes(|e| e.resolve_type(&cast.target_type));
        if target_type == TypeTable::UNKNOWN {
            let _ = self.emit(TypeError::UnknownType {
                name: self.get_type_name_full(&cast.target_type),
                span: cast.target_type.span(),
            });
            return TypeTable::ERROR;
        }
        // A target naming a type that did not resolve was reported where it
        // was written, and no conversion reaches it.
        if self.tysys.type_table.borrow().mentions_error(target_type) {
            self.resolve_expr(&cast.expr, ctx, Some(target_type));
            return TypeTable::ERROR;
        }
        if !self.holds_written_hole(target_type) {
            return self.resolve_cast_to(cast, ctx, target_type);
        }
        // The expected type answers a `_` before the operand reads the target,
        // and what the cast leaves open is reported here: a cast names its
        // own type, and judges the conversion to it now.
        if let Some(expected) = expected_type {
            self.equate(target_type, expected);
        }
        let errors_before = self.logger.offered_error_count();
        let resolved = if self.is_bare_written_hole(target_type) {
            self.resolve_expr(&cast.expr, ctx, None);
            TypeTable::ERROR
        } else {
            let target_type = self.apply_infer_holes(target_type);
            self.resolve_cast_to(cast, ctx, target_type)
        };
        let open = self.written_holes_in(target_type);
        if open.is_empty() {
            return self.apply_infer_holes(resolved);
        }
        // An operand that reported its own error is the whole fault, and that
        // report covers the `_`s of its statement.
        if self.logger.offered_error_count() == errors_before {
            self.close_uninferred(&open);
        }
        TypeTable::ERROR
    }

    /// [`Self::resolve_cast`] to `target_type`, whose `_`s the operand
    /// settles.
    fn resolve_cast_to(
        &mut self,
        cast: &ast::CastExpr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> TypeId {
        // `[1, 2, 3] as List<i32>`, `[1, 2, 3] as SeqVec<i32>`
        if let Some(coerced) = self.try_coerce_tuple_to_sequence(&cast.expr, ctx, target_type) {
            return coerced;
        }

        // `{ a: 1, b: 2 } as TreeMap<String, i32>`
        if let Some(coerced) = self.try_coerce_struct_to_map(&cast.expr, ctx, target_type) {
            return coerced;
        }

        // `[1, 2, 3, 4] as Quad`
        if let Some(coerced) = self.try_coerce_composite_newtype(&cast.expr, ctx, target_type) {
            return coerced;
        }

        // `[1, 2] as [i64, i64]`: each element takes the target's own element
        // type, as the annotated form does.
        let has_spread = matches!(&cast.expr, ast::Expr::TupleLiteral(t)
            if t.elements.iter().any(|e| matches!(e, ast::Expr::Spread(..))));
        let expected_elems = self.tysys.type_table.borrow().as_tuple(target_type);
        if let ast::Expr::TupleLiteral(tuple_lit) = &cast.expr
            && !has_spread
            && let Some(expected_elems) = expected_elems
        {
            if tuple_lit.elements.len() != expected_elems.len() {
                let from_name = self.tysys.type_table.borrow().name(target_type);
                let _ = self.emit(TypeError::InvalidCast {
                    from: format!("a {}-element tuple", tuple_lit.elements.len()),
                    to: from_name,
                    hint: "the two tuples have different arities".to_string(),
                    span: cast.span,
                });
                return target_type;
            }
            for (elem, expected) in tuple_lit.elements.iter().zip(expected_elems) {
                let resolved = self.resolve_expr(elem, ctx, Some(expected));
                self.typecheck_value(elem, resolved, expected);
            }
            self.sem
                .types
                .expression_types
                .insert(cast.expr.id(), target_type);
            return target_type;
        }
        // A spread needs the general literal path, which expands it; the
        // typecheck reports a widening that expansion cannot do.
        if matches!(&cast.expr, ast::Expr::TupleLiteral(_))
            && has_spread
            && expected_elems.is_some()
        {
            let resolved = self.resolve_expr(&cast.expr, ctx, Some(target_type));
            self.typecheck_value(&cast.expr, resolved, target_type);
            return target_type;
        }

        // A cast types a literal operand as an annotation of its target would,
        // range check included, wherever the literal can take that type. As
        // in Rust, an integer literal cast to `char` is a `u8`.
        let literal_type = self.cast_literal_type(&cast.expr, target_type);
        if let Some(literal_type) = literal_type {
            self.try_coerce_numeric_literal(&cast.expr, literal_type)
                .expect("a cast literal type is a numeric literal target");
            if literal_type == target_type {
                return target_type;
            }
        }

        let source_type = literal_type.unwrap_or_else(|| {
            let expected = match &cast.expr {
                // A closure takes its parameter types from the function type
                // it is cast to, as it would from an annotation.
                ast::Expr::Closure(_) => Some(target_type),
                // Its base where the target is a newtype: `Pair { a: 1 } as
                // Wide` crosses the boundary a cast may.
                named if names_its_type(named) => Some(
                    self.tysys
                        .type_table
                        .borrow()
                        .representation_head(target_type),
                ),
                _ => None,
            };
            self.resolve_expr(&cast.expr, ctx, expected)
        });

        if source_type == TypeTable::ERROR {
            return TypeTable::ERROR;
        }
        // A `_` the expected type left in the target takes what the operand
        // has there, at the target or across a newtype at its base.
        let target_type = if self.holds_written_hole(target_type) {
            let base = self
                .tysys
                .type_table
                .borrow()
                .representation_head(target_type);
            self.equate(target_type, source_type);
            self.equate(base, source_type);
            self.apply_infer_holes(target_type)
        } else {
            target_type
        };
        let source_type = self
            .tysys
            .type_table
            .borrow()
            .cast_operand_type(source_type, target_type);

        let refused_cast = if self.cast_needs_no_judgment(source_type, target_type)
            || self.cast_is_shared_new(source_type, target_type)
        {
            None
        } else {
            let tt = self.tysys.type_table.borrow();
            cell_cast_hint(&tt, source_type, target_type)
                .or_else(|| handle_cast_hint(&tt, source_type, target_type))
                .or_else(|| scalar_cast_hint(&tt, source_type, target_type))
                .or_else(|| ref_cast_hint(&tt, source_type, target_type))
                .or_else(|| fn_cast_hint(&tt, source_type, target_type))
                .or_else(|| aggregate_cast_hint(&tt, source_type, target_type))
                .or_else(|| unsettled_cast_hint(&tt, source_type, target_type))
                .or_else(|| wide_int_cast_hint(&tt, source_type, target_type))
                .or_else(|| char_cast_hint(&tt, source_type, target_type))
                .map(|hint| {
                    let (from, to) = tt.names_for_mismatch(source_type, target_type);
                    (from, to, hint)
                })
        };
        if let Some((from, to, hint)) = refused_cast {
            let _ = self.emit(TypeError::InvalidCast {
                from,
                to,
                hint,
                span: cast.span,
            });
            return target_type;
        }
        self.record_row_flows(source_type, target_type, cast.span, SlotFrame::Own);

        // Reify rebuilds the `Cast` from `cast.expr` + the target
        // type recorded in `expression_types[cast.id]`; the char-cast
        // diagnostics above are the record-only work.
        target_type
    }

    /// The struct declaration an unnamed literal's target names, or `None` where
    /// it declares none or builds from key-value pairs.
    pub(super) fn implicit_struct_target(&self, expected_type: Option<TypeId>) -> Option<DefId> {
        match self.tysys.type_table.borrow().get(expected_type?) {
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if type_args.is_empty() => Some(*def),
            &ResolvedType::Struct {
                def: StructDef::Decl(def),
                ..
            } => {
                let from_pairs = self
                    .tysys
                    .compiler_trait_def(CompilerItem::From)
                    .is_some_and(|from| self.tysys.trait_env.converts_from_pairs(def, from));
                (!from_pairs && self.lookup_struct_fields_of_decl(def).is_some()).then_some(def)
            }
            _ => None,
        }
    }

    /// The instance a named literal of a generic struct builds over fresh
    /// variables, one per parameter, where the literal names none of them and
    /// a field it writes mentions each. A literal taking its fields from a
    /// `..base` has none: the base answers them. Nor does one leaving a
    /// parameter to the declaration (`Phantom { n: 1 }`), which the plain
    /// path answers or reports.
    pub(super) fn open_struct_literal_instance(
        &mut self,
        struct_lit: &ast::StructLiteralExpr,
    ) -> Option<(TypeId, Instantiated)> {
        let written = struct_lit.name.as_deref()?;
        if !struct_lit.type_args.is_empty() || !struct_lit.spreads.is_empty() {
            return None;
        }
        let def = self.tysys.resolutions.declared(struct_lit.name_id?)?;
        let info = self.lookup_struct_fields_of_decl(def)?;
        let slots = info.type_param_type_ids.clone();
        let every_slot_written = {
            let tt = self.tysys.type_table.borrow();
            slots.iter().all(|&slot| {
                let param = tt.declared_param(slot);
                info.fields.iter().any(|(name, declared, _)| {
                    struct_lit.fields.iter().any(|f| &f.name == name)
                        && tt.mentions_param(*declared, param)
                })
            })
        };
        if slots.is_empty() || !every_slot_written {
            return None;
        }
        let inst = self.instantiate(
            &slots,
            &Instantiation {
                kind: InstanceKind::Struct,
                name: written,
                span: struct_lit.span,
                type_args: &[],
                self_binding: None,
                impl_args: &[],
            },
        );
        let open = self
            .tysys
            .type_table
            .borrow_mut()
            .make_generic_instance(def, inst.vars.clone());
        Some((open, inst))
    }

    pub(super) fn resolve_struct_literal(
        &mut self,
        struct_lit: &ast::StructLiteralExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        if let Some(resolved) = self.resolve_open_struct_literal(struct_lit, ctx, expected_type) {
            return resolved;
        }
        // A literal with no name is a shape — unless the target declares a
        // struct, in which case `{ x: 1 }` *is* `Point { x: 1 }`. One body
        // decides that; how the declaration was reached is the only difference.
        let implicit_decl = if struct_lit.name.is_some() {
            None
        } else {
            let Some(def) = self.implicit_struct_target(expected_type) else {
                return self.resolve_anonymous_struct_literal(struct_lit, ctx, expected_type);
            };
            Some(def)
        };

        // `ns::Struct` canonicalizes to its `ns$Struct` alias for the registry
        // lookups below (struct_fields, symbols, …).
        let name: Option<String> = struct_lit.name.as_ref().map(|raw| {
            self.sem
                .imports
                .canonical_ns_ref(raw)
                .unwrap_or_else(|| raw.clone())
        });

        if let Some(name_id) = struct_lit.name_id {
            self.record_type_name_reference(name_id);
        }

        // Which declaration the written name means is the resolve pass's
        // answer, keyed on the name's own site: the module that wrote it is
        // the vantage that decides, aliases and `ns::Type` included, and a
        // literal inside a *foreign* default resolves in the module that wrote
        // the default rather than the one splicing it in. Everything below
        // reads the declaration; the name and module are renderings of it, for
        // the mangled instance name and the diagnostics.
        let struct_decl = implicit_decl.or_else(|| {
            struct_lit
                .name_id
                .and_then(|id| self.tysys.resolutions.declared(id))
        });
        let declared = struct_decl.and_then(|def| self.lookup_struct_fields_of_decl(def));
        // The canonical name, not the import alias — and for a function-local
        // `struct` its mangled storage name, which is what makes the
        // instance's `TypeId` its own.
        let (struct_name, struct_module_source) = if let Some(info) = declared {
            (info.name.clone(), info.module_source.clone())
        } else {
            // The name is not a struct, or reaches no declaration at all.
            // Diagnose rather than silently falling back — that fallback
            // creates a TypeId whose key does not match the registered struct
            // in WIR build, which used to surface as a downstream
            // `StructLiteral expected Ref WirType` panic. The best-effort pair
            // is still returned so later passes have something.
            // Reachable only for a written name: an implicit literal took its
            // declaration from the target's head, which has fields.
            let written = name.clone().unwrap_or_default();
            let _ = self.emit(TypeError::UnknownType {
                name: written.clone(),
                span: struct_lit.span,
            });
            (written, self.current_module_source.clone())
        };
        // `struct_name` is the storage name, carrying a local struct's
        // `@AstId`. A diagnostic says what the programmer wrote (§9).
        let display_name = struct_decl
            .map(|def| self.tysys.resolutions.defs().name(def).to_string())
            .unwrap_or_else(|| struct_name.clone());

        // `Box::<i32> { … }` says what `let b: Box<i32> = …` says, so it
        // resolves as that annotation and takes its place, arity and bound
        // checks included.
        let turbofish_type = (!struct_lit.type_args.is_empty()).then(|| {
            let (site, written) = struct_lit
                .name_id
                .zip(name.as_deref())
                .expect("only a named literal parses a turbofish");
            self.reject_unresolved_args(&struct_lit.type_args);
            self.with_writable_holes(|e| {
                e.resolve_generic_type(site, written, &struct_lit.type_args, struct_lit.span)
            })
        });
        if let (Some(written), Some(expected)) = (turbofish_type, expected_type) {
            self.settle_written_holes_from(written, expected);
        }
        let turbofish_type = turbofish_type.map(|t| self.apply_infer_holes(t));
        let expected_type = turbofish_type.or(expected_type);

        let named_spread = struct_lit.spreads.first();
        let spread_base_type: Option<TypeId> =
            named_spread.map(|spread| self.resolve_expr(&spread.expr, ctx, expected_type));

        // Get expected field types using (name, module_source) lookup.
        //
        // An annotation naming this struct's instantiation pins the declared
        // parameters, so substitute them: `let c: P<u32> = P { left: 8, … }`
        // must expect `u32` for `left`, not the bare `T` a literal cannot be
        // typed by — it would settle on the default `i32` and then mismatch.
        // A `..base` is a complete instance, so it pins them as well.
        let instance_args = |ty: TypeId| match self.tysys.type_table.borrow().get(ty) {
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if !type_args.is_empty() && Some(*def) == struct_decl => Some(type_args.clone()),
            _ => None,
        };
        let expected_args = expected_type
            .and_then(instance_args)
            .or_else(|| spread_base_type.and_then(instance_args));
        let written_args = turbofish_type.and_then(instance_args).unwrap_or_default();
        let resolved_struct_fields: Option<Vec<(String, TypeId)>> =
            self.struct_fields_of_written_decl(struct_decl).map(|info| {
                let params = info.type_param_type_ids.clone();
                let fields: Vec<(String, TypeId)> = info
                    .fields
                    .iter()
                    .map(|(name, type_id, _)| (name.clone(), *type_id))
                    .collect();
                let Some(args) = expected_args.filter(|a| a.len() == params.len()) else {
                    return fields;
                };
                let mut tt = self.tysys.type_table.borrow_mut();
                let substitution = tt.bind_params(&params, &args);
                fields
                    .into_iter()
                    .map(|(name, type_id)| {
                        (name, tt.substitute_type_params(type_id, &substitution))
                    })
                    .collect()
            });
        // A struct that did not resolve has unknown fields, not zero of them —
        // its own diagnostic covers that, and the field checks below must stay
        // quiet. A struct that resolved to zero fields accepts none.
        let struct_fields_known = resolved_struct_fields.is_some();
        let struct_field_types: Vec<(String, TypeId)> = resolved_struct_fields.unwrap_or_default();
        // A value is typed at this site's variables, never at the declaration's
        // own parameters, which mean nothing here (#2574).
        let inst = self
            .struct_fields_of_written_decl(struct_decl)
            .filter(|info| !info.type_param_type_ids.is_empty())
            .cloned()
            .map(|info| self.instantiate_struct_slots(&info, &written_args, struct_lit.span));
        let site_field_types: Vec<TypeId> = {
            let declared: Vec<TypeId> = struct_field_types.iter().map(|&(_, t)| t).collect();
            match &inst {
                Some(inst) => {
                    let site = self.instantiate_types(&declared, inst);
                    self.apply_infer_holes_each(&site)
                }
                None => declared,
            }
        };

        // A named struct base is a complete `S`, so any field before the spread
        // (or a second spread) is fully overwritten and unused.
        if let Some(second) = struct_lit.spreads.get(1) {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: "a named struct literal allows at most one `..base` spread".to_string(),
                span: second.span,
            });
        }
        if let Some(spread) = named_spread
            && spread.field_pos > 0
        {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: "a field before `..base` is overwritten and never used; \
                          put `..base` first"
                    .to_string(),
                span: spread.span,
            });
        }
        // A spread with no other fields is a deep copy of `base`; use `base`.
        if let Some(spread) = named_spread
            && struct_lit.fields.is_empty()
        {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: "`{ ..base }` with no other fields just copies `base`; \
                          use `base` directly"
                    .to_string(),
                span: spread.span,
            });
        }
        // Record use→def references for each field name, pointing at the
        // field definition's AstId in the struct declaration.
        let field_refs: Vec<(AstId, AstId)> = self
            .struct_fields_of_written_decl(struct_decl)
            .map(|info| {
                struct_lit
                    .fields
                    .iter()
                    .filter_map(|f| {
                        info.fields
                            .iter()
                            .zip(info.field_ast_ids.iter())
                            .find(|((fname, _, _), _)| fname == &f.name)
                            .map(|(_, def_id)| (f.name_id, *def_id))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (use_id, def_id) in field_refs {
            self.record_reference_to_def(use_id, def_id);
        }

        // A generic struct's field waits for the second pass, where the type
        // arguments inferred from the field values are in hand. Indexes into
        // `struct_lit.fields`, not into `fields`, which is sorted into
        // declaration order before that pass reads it.
        let mut deferred_fields: Vec<usize> = Vec::new();
        let fields: Vec<ResolvedField> = struct_lit
            .fields
            .iter()
            .enumerate()
            .map(|(provided_idx, field)| {
                let is_tuple_literal = matches!(&field.value, ast::Expr::TupleLiteral(_));

                let declared_at = struct_field_types
                    .iter()
                    .position(|(name, _)| name == &field.name);
                let expected_field_type = declared_at.map(|i| struct_field_types[i].1);

                // A tuple literal under a field type naming a slot (`List<T>`)
                // resolves as a plain tuple: the coercion needs the argument
                // these very values are about to fix.
                let needs_deferred_coercion = is_tuple_literal
                    && expected_field_type
                        .is_some_and(|t| self.tysys.type_table.borrow().contains_type_param(t));
                let effective_expected = if needs_deferred_coercion {
                    None
                } else {
                    declared_at.map(|i| site_field_types[i])
                };

                let type_id = self.resolve_expr(&field.value, ctx, effective_expected);

                // Read from the AST, because a spread tuple used to resolve to
                // a block and so was never deferred.
                let tuple_is_spread_free = matches!(
                    &field.value,
                    ast::Expr::TupleLiteral(t)
                        if !t.elements.iter().any(|e| matches!(e, Expr::Spread(..)))
                );
                let coercion_deferred = needs_deferred_coercion && tuple_is_spread_free;
                // A field whose declared type names a slot is not a constraint
                // on the value; the value is what fixes the slot. Fields
                // sharing a slot are compared to each other in
                // `infer_struct_type_args`.
                let field_names_slot = expected_field_type
                    .is_some_and(|t| self.tysys.type_table.borrow().contains_rigid_param(t));
                let check_deferred = coercion_deferred || field_names_slot;
                if check_deferred {
                    deferred_fields.push(provided_idx);
                }

                if struct_fields_known && expected_field_type.is_none() {
                    let _ = self.emit(TypeError::ExtraField {
                        struct_name: display_name.clone(),
                        field_name: field.name.clone(),
                        span: field.span,
                    });
                }

                // A deferred field still holds its literal shape, so checking it
                // here would compare `[…]` against the sequence it is about to
                // become. The second pass checks it once coerced.
                if !check_deferred && let Some(expected_type_id) = expected_field_type {
                    self.typecheck_value(&field.value, type_id, expected_type_id);
                }

                let decl_idx = declared_at.unwrap_or(provided_idx);

                ResolvedField {
                    name: field.name.clone(),
                    type_id,
                    field_index: decl_idx as u32,
                    span: field.value.span(),
                }
            })
            .collect();

        // A field left out takes its default, walked in the struct's module; one
        // with none must be written.
        let mut fields = fields;
        // Captured before defaults are added, so a defaulted field is not read as written.
        let provided_names: IndexSet<String> = fields.iter().map(|f| f.name.clone()).collect();
        // A non-pub field may be neither set nor spread-read from another module;
        // omitting one with a default is fine, the default running in its own module.
        let (struct_field_defaults, hidden_fields): (
            Vec<Option<ast::Expr>>,
            IndexMap<String, Reach>,
        ) = match self.struct_fields_of_written_decl(struct_decl) {
            Some(info) => {
                let struct_def =
                    struct_decl.expect("a written struct's fields come from its declaration");
                let hidden = info
                    .fields
                    .iter()
                    .filter_map(|(name, ..)| {
                        let reach = self.field_barrier(struct_def, name, Some(struct_lit.id))?;
                        Some((name.clone(), reach))
                    })
                    .collect();
                (info.field_defaults.clone(), hidden)
            }
            None => (Vec::new(), IndexMap::default()),
        };
        let mut omitted_hidden: Vec<String> = Vec::new();
        let mut omitted_defaults: Vec<(usize, ast::Expr)> = Vec::new();
        if !struct_field_types.is_empty() && struct_lit.spreads.is_empty() {
            for (idx, (expected_name, _)) in struct_field_types.iter().enumerate() {
                if provided_names.contains(expected_name) {
                    continue;
                }
                if let Some(default_expr) = struct_field_defaults.get(idx).and_then(Option::clone) {
                    omitted_defaults.push((idx, default_expr));
                } else if hidden_fields.contains_key(expected_name) {
                    omitted_hidden.push(expected_name.clone());
                } else {
                    let _ = self.emit(TypeError::MissingField {
                        struct_name: display_name.clone(),
                        field_name: expected_name.clone(),
                        span: struct_lit.span,
                    });
                }
            }
            fields.sort_by_key(|f| f.field_index);
        }
        if !omitted_hidden.is_empty() {
            let _ = self.emit(TypeError::HiddenFieldsOmitted {
                struct_name: display_name.clone(),
                field_names: omitted_hidden,
                span: struct_lit.span,
            });
        }

        for (field_name, reach) in &hidden_fields {
            if provided_names.contains(field_name) || !struct_lit.spreads.is_empty() {
                let _ = self.emit(TypeError::PrivateFieldAccess {
                    struct_name: display_name.clone(),
                    field_name: field_name.clone(),
                    reach: reach.clone(),
                    span: struct_lit.span,
                });
            }
        }

        let (struct_type, _mangled_struct_name, _fields) = if let Some(inst) = inst {
            // `expected_type` lets the caller's annotation (e.g.
            // `let x: Container<i32> = Container { value: 0 }`) fill phantom
            // parameters that never appear in a field, matching the
            // behaviour of plain function calls.
            let type_args = self.infer_struct_type_args(
                struct_decl,
                inst,
                &fields,
                expected_type.or(spread_base_type),
                struct_lit.span,
            );
            self.walk_field_defaults(
                struct_decl,
                &type_args,
                &struct_field_types,
                omitted_defaults,
                struct_module_source,
                struct_lit,
                ctx,
            );

            // Substitute type parameters in field value types.
            // This is necessary for empty array literals in self-referential fields
            // (e.g., `children: []` in `Node<K> { children: List<&Node<K>> }`)
            // which get typed with TypeParams before inference.
            let slots = self
                .struct_fields_of_written_decl(struct_decl)
                .map(|info| info.type_param_type_ids.clone())
                .unwrap_or_default();
            let subst = self
                .tysys
                .type_table
                .borrow()
                .bind_params(&slots, &type_args);
            let mut fields: Vec<ResolvedField> = fields
                .into_iter()
                .map(|mut field| {
                    field.type_id = self
                        .tysys
                        .type_table
                        .borrow_mut()
                        .substitute_type_params(field.type_id, &subst);
                    field
                })
                .collect();

            // Second pass: coerce and check what the first pass deferred, now
            // that the type arguments are known. `[10, 20, 30]` in
            // `Container<i32> { items: [10, 20, 30] }` needs its `List<i32>`
            // coercion, which the first pass saw only as `List<T>`. Every
            // deferred field is revisited, coercion or not: a deferral that
            // reaches no second pass is no check at all.
            for &ast_idx in &deferred_fields {
                let ast_field = &struct_lit.fields[ast_idx];
                let Some(concrete_type) = struct_field_types
                    .iter()
                    .find(|(name, _)| name == &ast_field.name)
                    .map(|(_, type_id)| self.substitute_map_in_frame(&subst, *type_id))
                else {
                    continue;
                };
                let Some(field_idx) = fields.iter().position(|f| f.name == ast_field.name) else {
                    continue;
                };
                if let Some(coerced) =
                    self.try_coerce_tuple_to_sequence(&ast_field.value, ctx, concrete_type)
                {
                    fields[field_idx].type_id = coerced;
                }
                // Either side still naming a slot this literal could fill is
                // the case the first pass was skipping: comparing it reads back
                // an inferred argument rather than this literal's answer.
                let value_type = fields[field_idx].type_id;
                let settled = {
                    let table = self.tysys.type_table.borrow();
                    !table.contains_fillable_slot(concrete_type)
                        && !table.contains_fillable_slot(value_type)
                };
                if settled {
                    self.typecheck_value(&ast_field.value, value_type, concrete_type);
                }
            }

            // Check trait bounds on inferred type arguments
            if let Some(def) = struct_decl {
                self.check_type_decl_arg_bounds(def, &type_args, struct_lit.span);
            }

            // The declaration comes from the node that declares it where the
            // walk can see one — a function-local generic struct's storage
            // name is mangled, and no declaration is registered under that
            // spelling. A literal may still name nothing at all: the
            // undefined-struct diagnostic is emitted above, and the walk
            // continues on `unknown` rather than stopping at the first
            // unresolved name.
            let declared_at = self
                .struct_fields_of_written_decl(struct_decl)
                .map(|info| info.defined_at);
            let struct_type = {
                let def = declared_at.and_then(|ast| self.tysys.resolutions.defs().of_ast_id(ast));
                match def {
                    Some(def) => self
                        .tysys
                        .type_table
                        .borrow_mut()
                        .make_generic_instance(def, type_args.clone()),
                    None => TypeTable::UNKNOWN,
                }
            };
            let arg_names: Vec<String> = type_args
                .iter()
                .map(|&t| {
                    self.tysys
                        .type_table
                        .borrow()
                        .mangle_type_arg_for_generic(t)
                })
                .collect();
            let mangled_name = mangle_generic_name(&struct_name, &arg_names);
            // WEP 2026-05-26: record the inferred
            // type_args + the resulting instance + the mangled
            // name so reify can emit `TirExprKind::StructLiteral { struct_type,
            // struct_name, … }` without re-running `infer_struct_type_args`
            // or `mangle_generic_name`.
            self.record_generic_instantiation_with_mangle(
                struct_lit.id,
                type_args,
                struct_type,
                Some(mangled_name.clone()),
            );
            (struct_type, mangled_name, fields)
        } else {
            self.walk_field_defaults(
                struct_decl,
                &[],
                &struct_field_types,
                omitted_defaults,
                struct_module_source,
                struct_lit,
                ctx,
            );
            let defined_at = self
                .struct_fields_of_written_decl(struct_decl)
                .map(|info| info.defined_at);
            let struct_type = defined_at.map_or(TypeTable::UNKNOWN, |defined_at| {
                self.tysys.type_table.borrow().type_id_of_decl(defined_at)
            });
            (struct_type, struct_name, fields)
        };

        if let (Some(base_ty), Some(spread)) = (spread_base_type, named_spread) {
            self.typecheck(base_ty, struct_type, spread.span);
            self.record_widening(spread.expr.id(), base_ty, struct_type);
        }

        // Reify rebuilds the `StructLiteral` (`reify_struct_literal`)
        // from the AST + the recorded `generic_instantiations` mangled name /
        // instance type; the body walk resolved the fields (and applied any
        // deferred tuple-to-sequence coercion) for their fact-recording side
        // effects. Project only the struct type.
        struct_type
    }

    /// Diagnose an anonymous composition: a member whose every field is
    /// overwritten by a later member is dead, and a spread may not read a field
    /// unreachable across a module boundary. Called only from the resolve pass.
    fn check_union_composition(
        &self,
        struct_lit: &ast::StructLiteralExpr,
        base_types: &[TypeId],
        base_info: &[BaseSpreadInfo],
    ) {
        let base_names: Vec<Vec<String>> = base_info
            .iter()
            .map(|(_, f)| {
                f.as_ref()
                    .map(|(_, fs)| fs.iter().map(|(n, ..)| n.clone()).collect())
                    .unwrap_or_default()
            })
            .collect();

        // Dead-write: a member whose every field is contributed by a later member.
        let members: Vec<(Span, Vec<String>)> = struct_lit
            .members()
            .iter()
            .map(|m| match m {
                ast::LiteralMember::Spread(si, sp) => (sp.span, base_names[*si].clone()),
                ast::LiteralMember::Field(_, f) => (f.span, vec![f.name.clone()]),
            })
            .collect();
        for i in 0..members.len() {
            let names = &members[i].1;
            if names.is_empty() {
                continue;
            }
            let fully_shadowed = names
                .iter()
                .all(|n| members[i + 1..].iter().any(|(_, later)| later.contains(n)));
            if fully_shadowed {
                let _ = self.emit(TypeError::InvalidLiteral {
                    message: "this member is fully overwritten by a later spread/field \
                              and has no effect"
                        .to_string(),
                    span: members[i].0,
                });
            }
        }

        // A base field is read only where that base is its final contributor;
        // an overridden field is never read, so it needs no reachability check.
        let mut final_base_src: IndexMap<String, usize> = IndexMap::default();
        for m in struct_lit.members() {
            match m {
                ast::LiteralMember::Spread(si, _) => {
                    for name in &base_names[si] {
                        final_base_src.insert(name.clone(), si);
                    }
                }
                ast::LiteralMember::Field(_, f) => {
                    final_base_src.shift_remove(&f.name);
                }
            }
        }
        for (name, &base_idx) in &final_base_src {
            let Some(base_def) = base_info[base_idx]
                .1
                .as_ref()
                .and_then(|(head, _)| head.decl())
            else {
                continue;
            };
            if let Some(reach) = self.field_barrier(base_def, name, Some(struct_lit.id)) {
                let _ = self.emit(TypeError::PrivateFieldAccess {
                    struct_name: self.tysys.type_id_to_string(
                        self.tysys
                            .type_table
                            .borrow()
                            .peel_refs(base_types[base_idx]),
                    ),
                    field_name: name.clone(),
                    reach,
                    span: struct_lit.span,
                });
            }
        }
    }

    /// Resolve an anonymous struct literal `{ x: 1, y: 2 }` by inferring a struct type
    /// from the field names and types.
    fn resolve_anonymous_struct_literal(
        &mut self,
        struct_lit: &ast::StructLiteralExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // Gather each base's field list once, reused below. A `TreeMap` is a
        // struct too, so a `From<Array<[K, V]>>` impl marks it as a map rather
        // than a composable struct.
        let spread_base_types: Vec<TypeId> = struct_lit
            .spreads
            .iter()
            .map(|spread| self.resolve_expr(&spread.expr, ctx, None))
            .collect();
        let base_info: Vec<BaseSpreadInfo> = spread_base_types
            .iter()
            .map(|&t| {
                let is_map = self.is_key_value_literal_target(t);
                let fields = if is_map {
                    None
                } else {
                    spread_fields(&self.tysys, &self.type_lookup(), t)
                };
                (is_map, fields)
            })
            .collect();

        let has_spread = !struct_lit.spreads.is_empty();
        let compose_union = has_spread && base_info.iter().all(|(m, f)| !m && f.is_some());
        let all_map = base_info.iter().all(|(m, _)| *m);
        let expected_is_map = expected_type.is_some_and(|t| self.is_key_value_literal_target(t));
        // A pure key-value merge with a map-typed target is the only valid
        // non-composition spread.
        let is_kv_merge = has_spread && all_map && expected_is_map;
        // A single spread with no other members deep-copies `base` (a multi-spread
        // composition of distinct bases does not).
        let is_copy = struct_lit.spreads.len() == 1 && struct_lit.fields.is_empty();
        // A base that already errored is skipped, to avoid a cascading diagnostic.
        let base_errored = spread_base_types
            .iter()
            .any(|&t| t == TypeTable::ERROR || t == TypeTable::UNKNOWN);

        if !base_errored {
            if is_copy {
                let _ = self.emit(TypeError::InvalidLiteral {
                    message: "`{ ..base }` with no other members just copies `base`; \
                              use `base` directly"
                        .to_string(),
                    span: struct_lit.spreads[0].span,
                });
            } else if has_spread && !compose_union && !is_kv_merge {
                let _ = self.emit(TypeError::InvalidLiteral {
                    message: "a `..base` spread must be a struct value (composition) or a \
                              key-value map with a map-typed target; a non-struct base or a \
                              mix of struct and map spreads is not allowed"
                        .to_string(),
                    span: struct_lit.spreads[0].span,
                });
            }
        }

        let resolved_fields: Vec<ResolvedField> = struct_lit
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| ResolvedField {
                name: field.name.clone(),
                type_id: self.resolve_expr(&field.value, ctx, None),
                field_index: index as u32,
                span: field.value.span(),
            })
            .collect();
        // Read once every field is resolved, and every selection they decided
        // is made: a later field answers a slot an earlier one left open.
        self.run_obligations();
        self.settle_pending_selections(Undecided::Wait);
        // A composition's shape is the union of its bases and explicit fields;
        // otherwise just the explicit fields.
        let mut effective_fields: Vec<(String, TypeId)> = if compose_union {
            self.check_union_composition(struct_lit, &spread_base_types, &base_info);
            let base_field_lists: Vec<Vec<(String, TypeId, u32)>> = base_info
                .iter()
                .map(|(_, f)| f.as_ref().map(|(_, fs)| fs.clone()).unwrap_or_default())
                .collect();
            let explicit_types: Vec<TypeId> = resolved_fields.iter().map(|f| f.type_id).collect();
            compose_union_plan(struct_lit, &base_field_lists, &explicit_types)
                .into_iter()
                .map(|uf| (uf.name, uf.type_id))
                .collect()
        } else {
            resolved_fields
                .iter()
                .map(|f| (f.name.clone(), f.type_id))
                .collect()
        };
        // The literal's type is the shape these fields make, and an open
        // variable names none. A member another overrides is not among them,
        // so the rest of the body may still settle it.
        let mut shaped = true;
        for (_, field_type) in &mut effective_fields {
            *field_type = self.apply_infer_holes(*field_type);
            shaped &= !self.closes_open_vars(*field_type);
        }
        if !shaped {
            return TypeTable::ERROR;
        }

        // An anonymous struct literal names no declaration: its head is the
        // shape its fields make, so two literals of one shape intern to one
        // type, and the mangled spelling is derived from that shape.
        let shape = self.tysys.type_table.borrow_mut().intern_anon_struct(
            self.current_module_source.clone(),
            effective_fields
                .iter()
                .map(|(fname, fty)| (fname.clone(), *fty))
                .collect(),
        );
        let head = StructDef::Anon(shape);
        let anon_name = self.tysys.type_table.borrow().anon_struct_mangle(shape);

        let existing_type = self.tysys.type_table.borrow().find_struct_type(head);
        if let Some(existing_type) = existing_type {
            self.record_generic_instantiation_with_mangle(
                struct_lit.id,
                vec![],
                existing_type,
                Some(anon_name),
            );
            self.mark_generic_instantiation_union(struct_lit.id, compose_union);
            // Reify rebuilds the anonymous `StructLiteral`
            // (`reify_anonymous_struct_literal`); project only the type.
            return existing_type;
        }

        let struct_type = self.mint_anonymous_struct(
            shape,
            &anon_name,
            &effective_fields,
            struct_lit.id,
            struct_lit.span,
        );

        self.record_generic_instantiation_with_mangle(
            struct_lit.id,
            vec![],
            struct_type,
            Some(anon_name),
        );
        self.mark_generic_instantiation_union(struct_lit.id, compose_union);

        // Reify rebuilds the anonymous `StructLiteral`; the body walk
        // registered the struct type, field info, and pending TirStruct above
        // for their side effects. Project only the type.
        struct_type
    }

    /// Mint the type of an interned anonymous shape on its first sighting:
    /// the `TypeId`, the field info every field access reads, and the
    /// `TirStruct` reify drains into the module. A struct literal and a
    /// tagged template both reach their type here.
    pub(super) fn mint_anonymous_struct(
        &mut self,
        shape: AnonStructId,
        anon_name: &str,
        fields: &[(String, TypeId)],
        defined_at: AstId,
        span: Span,
    ) -> TypeId {
        let head = StructDef::Anon(shape);
        let struct_type = self.tysys.type_table.borrow_mut().make_struct(head);

        let field_info = StructFieldInfo {
            name: anon_name.to_string(),
            module_source: self.current_module_source.clone(),
            // A shape has no `StructDecl`; the expression minting it is the
            // closest thing to a declaration site and is unique per site,
            // which is what matters here.
            defined_at,
            visibility: Visibility::Public,
            fields: fields
                .iter()
                .map(|(fname, fty)| (fname.clone(), *fty, Visibility::Public))
                .collect(),
            field_ast_ids: Vec::new(),
            field_defaults: vec![None; fields.len()],
            type_params: RealTypeParams::default(),
            type_param_type_ids: Vec::new(),
        };
        self.sem.decls.anon_struct_fields.insert(shape, field_info);

        self.sem
            .decls
            .pending_anonymous_structs
            .push(TirStruct::anonymous(
                shape,
                anon_name.to_string(),
                self.current_module_source.clone(),
                fields,
                span,
            ));

        struct_type
    }

    /// Flag the anonymous instantiation at `ast_id` as a union composition so
    /// reify projects union fields from the spread bases.
    fn mark_generic_instantiation_union(&mut self, ast_id: AstId, is_union: bool) {
        if is_union && let Some(gi) = self.sem.types.generic_instantiations.get_mut(&ast_id) {
            gi.is_union = true;
        }
    }

    /// Walk the defaults of the fields a literal left out, against the type
    /// arguments inference answered from the fields it wrote. A default is no
    /// evidence for a slot: it is checked against the slot's answer. An answer
    /// that is the slot itself, which inference leaves for a phantom, binds
    /// nothing, so a default naming one is not sent down the abstract path with
    /// no caller to monomorphize it.
    #[allow(clippy::too_many_arguments)]
    fn walk_field_defaults(
        &mut self,
        struct_decl: Option<DefId>,
        type_args: &[TypeId],
        struct_field_types: &[(String, TypeId)],
        omitted: Vec<(usize, ast::Expr)>,
        home: ModuleSource,
        struct_lit: &ast::StructLiteralExpr,
        ctx: &mut FunctionContext,
    ) {
        if omitted.is_empty() {
            return;
        }
        let (declared, struct_name) = self
            .struct_fields_of_written_decl(struct_decl)
            .map(|info| (info.type_param_type_ids.clone(), info.name.clone()))
            .unwrap_or_default();
        let scope_params = self.scope_type_param_ids();
        let (slots, args): (Vec<TypeId>, Vec<TypeId>) = {
            let table = self.tysys.type_table.borrow();
            declared
                .iter()
                .copied()
                .zip(self.apply_infer_holes_each(type_args))
                .filter(|&(slot, arg)| arg != slot || scope_params.owns(&table, arg))
                .unzip()
        };
        // Inference reported the slot it answered with `error`.
        if args.contains(&TypeTable::ERROR) {
            return;
        }
        // A hole a later use may solve has no type to walk a default at yet;
        // one a pending literal answers defers the walk below instead.
        let mut holes: Vec<TypeId> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for (&slot, &arg) in slots.iter().zip(&args) {
            let open: Vec<TypeId> = self
                .tysys
                .type_table
                .borrow()
                .infer_vars_in(arg)
                .into_iter()
                .filter(|&var| self.pending_owner_index(var).is_none())
                .collect();
            if open.is_empty() {
                continue;
            }
            holes.extend(open);
            let table = self.tysys.type_table.borrow();
            let name =
                util::bound_param_name(&table, slot).expect("a struct slot is a type parameter");
            names.push(name.to_string());
        }
        if !holes.is_empty() {
            let message = TypeError::cannot_infer_message(
                &names,
                &format!("struct `{struct_name}`"),
                &format!("`{struct_name}::<...> {{ … }}`"),
            );
            self.leave_defaults_unwalked(holes, struct_lit.span, message);
            return;
        }
        let settled = self.tysys.type_table.borrow().bind_params(&slots, &args);
        let defaults = omitted
            .into_iter()
            .map(|(idx, expr)| WalkedDefault {
                binds: None,
                expr,
                expected: self
                    .tysys
                    .type_table
                    .borrow_mut()
                    .substitute_type_params(struct_field_types[idx].1, &settled),
                check_at: Some(struct_lit.span),
            })
            .collect();
        // The default is the struct module's AST, and its scope, its import
        // aliases and the vantage its visibility is judged from are all that
        // module's.
        let walk = DefaultWalk {
            site: Some(struct_lit.id),
            home: Some(home),
            self_binding: None,
            bindings: slot_type_bindings(&self.tysys.type_table, &slots, &args),
            written: Vec::new(),
            defaults,
        };
        self.walk_defaults(walk, ctx);
    }

    /// A struct literal's own variables for the declaration's slots.
    fn instantiate_struct_slots(
        &mut self,
        info: &StructFieldInfo,
        written: &[TypeId],
        span: Span,
    ) -> Instantiated {
        self.instantiate(
            &info.type_param_type_ids,
            &Instantiation {
                kind: InstanceKind::Struct,
                name: &info.name,
                span,
                type_args: written,
                self_binding: None,
                impl_args: &[],
            },
        )
    }

    /// Solve a generic struct literal's variables `inst` from its field values.
    /// An `expected_type` that is an instance of the same struct is unified in
    /// too, so a phantom parameter still lands concrete.
    pub(super) fn infer_struct_type_args(
        &mut self,
        struct_decl: Option<DefId>,
        inst: Instantiated,
        fields: &[ResolvedField],
        expected_type: Option<TypeId>,
        span: Span,
    ) -> Vec<TypeId> {
        let struct_info = self
            .struct_fields_of_written_decl(struct_decl)
            .cloned()
            .expect("an instantiated struct literal names its declaration");
        let decl_field_types: Vec<TypeId> = struct_info.fields.iter().map(|(_, t, _)| *t).collect();
        let field_types = self.instantiate_types(&decl_field_types, &inst);
        let field_types = self.apply_infer_holes_each(&field_types);
        let decl_field_names: Vec<&str> = struct_info
            .fields
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect();

        // Two fields mentioning one slot are each other's evidence: the slot
        // takes what the first of them says, so a later one has to agree.
        // Nothing else compares them — the first-pass check is skipped for a
        // field naming a slot (the value is what fixes the slot), and checking
        // against the *inferred* argument instead cannot work here, because the
        // caller's expected type fills the same slot: that is what turned the
        // prelude's `IterChain { first: *self, second: other }` into `expected
        // StrCharIter, found J`. Only the literal's own fields are consulted.
        for (struct_field, expected_field_type) in
            declared_pairs(fields, &field_types, &decl_field_names)
        {
            let mut met = Meetings::default();
            meetings(
                struct_field.type_id,
                expected_field_type,
                &self.tysys.type_table.borrow(),
                MeetRules::PLAIN,
                &mut met,
            );
            for (value, slot) in met.pairs {
                let first = self.apply_infer_holes(slot);
                let disagrees = {
                    let table = self.tysys.type_table.borrow();
                    !table.contains_undecided(first)
                        && !table.contains_undecided(value)
                        && matches!(
                            check_assignable(value, first, &table),
                            TypeCheckResult::Incompatible
                        )
                };
                if disagrees {
                    let _ = self.emit(TypeError::TypeMismatch {
                        expected: self.tysys.type_table.borrow().name(first),
                        found: self.tysys.type_table.borrow().name(value),
                        span: struct_field.span,
                    });
                }
            }
            self.equate(struct_field.type_id, expected_field_type);
        }

        let (mut values, mut declared): (Vec<TypeId>, Vec<TypeId>) =
            declared_pairs(fields, &field_types, &decl_field_names)
                .map(|(field, declared)| (field.type_id, declared))
                .unzip();
        // An instance of this same struct the caller expects answers what the
        // fields leave open, a phantom parameter among them.
        if let Some(expected) = expected_type {
            let expected_resolved = self.tysys.type_table.borrow().get(expected).clone();
            if let ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args: expected_args,
            } = expected_resolved
                && !expected_args.is_empty()
                && Some(def) == struct_decl
                && expected_args.len() == struct_info.type_param_type_ids.len()
            {
                for (&var, &expected_arg) in inst.vars.iter().zip(expected_args.iter()) {
                    self.equate(var, expected_arg);
                    declared.push(var);
                    values.push(expected_arg);
                }
            }
        }
        self.answer_open_params_with_never(&declared, &values);

        let mut inferred = self.apply_infer_holes_each(&inst.vars);
        // A phantom parameter — one no field mentions — is not an inference
        // failure: the declaration answers it, with its `= Default` if it wrote
        // one, and the bound is checked against that answer. A slot a field does
        // mention and nothing solved is a failure, so its variable stays put.
        //
        // Recorded before the answers are, so a phantom's variable is solved
        // to that parameter rather than left unsolved and pinned to `error`
        // at finalize behind no diagnostic.
        for slot in 0..inferred.len() {
            let decl_param = struct_info.type_param_type_ids[slot];
            let is_phantom = {
                let table = self.tysys.type_table.borrow();
                let Some(param) = table.type_param_id(decl_param) else {
                    continue;
                };
                !decl_field_types
                    .iter()
                    .any(|&f| table.mentions_param(f, param))
            };
            if inst.vars.get(slot) != inferred.get(slot) || !is_phantom {
                continue;
            }
            inferred[slot] = struct_decl
                .and_then(|def| self.declared_default_type_arg(def, slot, &inferred[..slot]))
                .unwrap_or(decl_param);
        }
        self.report_uninferred_struct_type_args(&struct_info, &mut inferred, span);
        self.record_instantiation(&inst, &inferred);
        inferred
    }

    /// Report a struct literal's type parameter that nothing settled, as a call
    /// site reports its own, and answer it with `error` so no later use
    /// reports the declaration's own parameter a second time.
    fn report_uninferred_struct_type_args(
        &self,
        struct_info: &StructFieldInfo,
        inferred: &mut [TypeId],
        span: Span,
    ) {
        // A body that declares the same parameter is forwarding its own, not
        // leaving one unanswered: `List { … }` inside `impl<T> List<T>`.
        let scope_params = self.scope_type_param_ids();
        let mut names: Vec<String> = Vec::new();
        for (&decl_param, answer) in struct_info
            .type_param_type_ids
            .iter()
            .zip(inferred.iter_mut())
        {
            // The declaration's own parameter standing as its own answer is what
            // marks a slot unsettled. An answer that is some *other* variable is
            // still open, and a later constraint fills it (`Paired { v: null, k:
            // 1 }` settles `T` from `k` after `v` left a hole).
            if *answer != decl_param || scope_params.owns(&self.tysys.type_table.borrow(), *answer)
            {
                continue;
            }
            *answer = TypeTable::ERROR;
            let tt = self.tysys.type_table.borrow();
            let name =
                util::bound_param_name(&tt, decl_param).expect("a struct slot is a type parameter");
            names.push(name.to_string());
        }
        if names.is_empty() {
            return;
        }
        let struct_name = &struct_info.name;
        let _ = self.emit(TypeError::cannot_infer(
            &names,
            &format!("struct `{struct_name}`"),
            &format!("`{struct_name}::<...> {{ … }}`"),
            span,
        ));
    }

    /// Resolve `[for let v of tuple { expr }]`.
    ///
    /// Only a pack-typed tuple is walkable: a concrete tuple's elements have
    /// unrelated types, so the body would need resolving once per element.
    /// The result is the mapped pack `[..body_type]` — one element per source
    /// element, each carrying the body's type at that element.
    pub(super) fn resolve_tuple_comprehension(
        &mut self,
        comp: &ast::TupleComprehensionExpr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let (source, is_enumerate) = util::split_enumerate(&comp.iterable);
        let iterable_type = self.resolve_expr(source, ctx, None);
        let Some((pack, elem_type)) = self.tysys.comprehension_pack(iterable_type, ctx.pack_walks)
        else {
            let type_name = self.tysys.type_table.borrow().name(iterable_type);
            let _ = self.emit(TypeError::InvalidPattern {
                message: format!(
                    "a tuple comprehension walks a variadic tuple (`[..T]`); `{type_name}` is not one"
                ),
                span: comp.span,
            });
            return TypeTable::UNKNOWN;
        };

        let binding_type = if is_enumerate {
            self.tysys
                .type_table
                .borrow_mut()
                .make_tuple(vec![TypeTable::I32, elem_type])
        } else {
            elem_type
        };

        let mut scope = ctx.enter_scope();
        self.check_pack_binding(&comp.binding, binding_type, comp.span);
        self.bind_pack_binding(&comp.binding, binding_type, false, &mut scope);
        let index_binding = util::enumerate_index_local(is_enumerate, &comp.binding, &scope);
        let body_type = self.resolve_expr(
            &comp.body,
            &mut scope.enter_enumerate_body(index_binding).enter_pack_walk(),
            None,
        );

        // A body that yields the element unchanged reproduces the source shape;
        // anything else maps the pack through the body's type.
        if body_type == elem_type {
            return iterable_type;
        }
        let mut type_table = self.tysys.type_table.borrow_mut();
        let mapped = type_table.map_pack(pack, body_type);
        type_table.make_tuple(vec![mapped])
    }

    /// Resolve a tuple literal expression: `[1, 2, 3]` or `[1, "hello", true]`
    pub(super) fn resolve_tuple_literal(
        &mut self,
        tuple_lit: &ast::TupleLiteralExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // Spreads first: their element counts place every other element, so
        // each takes its own expected type wherever the spreads are concrete.
        // A literal operand counts its elements without being resolved, and
        // waits for its own slice of the expected type.
        let slots: Vec<TupleSlot> = tuple_lit
            .elements
            .iter()
            .map(|elem| match elem {
                Expr::Spread(inner, _) => match literal_tuple_arity(inner) {
                    Some(arity) => TupleSlot::LiteralSpread(inner, arity),
                    None => TupleSlot::Spread(self.resolve_spread_elems(elem, inner, ctx, None)),
                },
                _ => TupleSlot::Single,
            })
            .collect();
        let arity = slots
            .iter()
            .map(|slot| match slot {
                TupleSlot::Single => Some(1),
                TupleSlot::Spread(SpreadElems::Fixed(elems)) => Some(elems.len()),
                TupleSlot::LiteralSpread(_, arity) => Some(*arity),
                TupleSlot::Spread(SpreadElems::Open(_)) => None,
            })
            .sum::<Option<usize>>();
        let expected_elem_types: Option<Vec<TypeId>> =
            expected_type.zip(arity).and_then(|(ty, arity)| {
                if let Some(elems) =
                    self.open_shape_at_pending_var(Some(ty), arity, TypeTable::make_tuple)
                {
                    return Some(elems);
                }
                let mut table = self.tysys.type_table.borrow_mut();
                let elems = table.as_tuple(ty)?;
                let runs: Vec<usize> = (0..elems.len())
                    .filter(|&i| table.is_pack_like(elems[i]))
                    .collect();
                // A pack places nothing by position until it is answered,
                // unless it is the only one and repeats one type: the elements
                // around it are fixed, and every one inside is that type.
                match runs[..] {
                    [] => (elems.len() == arity).then_some(elems),
                    [run] => {
                        let repeated = table.run_element(elems[run])?;
                        let inside = (arity + 1).checked_sub(elems.len())?;
                        let mut expected = elems[..run].to_vec();
                        expected.extend(std::iter::repeat_n(repeated, inside));
                        expected.extend(&elems[run + 1..]);
                        Some(expected)
                    }
                    [_, _, ..] => None,
                }
            });

        // Reify's `reify_tuple_literal` owns the element / spread-expansion /
        // single-evaluation-temporary construction (with its own `ctx`), so
        // this records only the types, which match what reify builds.
        let mut elem_types: Vec<TypeId> = Vec::new();
        for (elem, slot) in tuple_lit.elements.iter().zip(slots) {
            match slot {
                TupleSlot::Spread(SpreadElems::Fixed(elems) | SpreadElems::Open(elems)) => {
                    elem_types.extend(elems);
                }
                TupleSlot::LiteralSpread(inner, arity) => {
                    let start = elem_types.len();
                    let expected = expected_elem_types.as_ref().map(|expected| {
                        let slice = expected[start..start + arity].to_vec();
                        self.tysys.type_table.borrow_mut().make_tuple(slice)
                    });
                    let (SpreadElems::Fixed(elems) | SpreadElems::Open(elems)) =
                        self.resolve_spread_elems(elem, inner, ctx, expected);
                    elem_types.extend(elems);
                }
                TupleSlot::Single => {
                    let elem_expected = expected_elem_types
                        .as_ref()
                        .map(|expected| expected[elem_types.len()]);
                    let resolved = self.resolve_expr(elem, ctx, elem_expected);
                    // A diverging element takes the type the tuple is expected to hold.
                    let diverges = self.tysys.type_table.borrow().is_never(resolved);
                    elem_types.push(elem_expected.filter(|_| diverges).unwrap_or(resolved));
                }
            }
        }

        self.tysys.type_table.borrow_mut().make_tuple(elem_types)
    }

    /// The element types a spread `..inner` splices into a tuple literal.
    fn resolve_spread_elems(
        &mut self,
        spread: &Expr,
        inner: &Expr,
        ctx: &mut FunctionContext,
        expected: Option<TypeId>,
    ) -> SpreadElems {
        let spread_type_id = self.resolve_expr(inner, ctx, expected);
        if self
            .tysys
            .type_table
            .borrow()
            .contains_type_pack(spread_type_id)
        {
            // A tuple carrying packs (`[..rest]` where `rest: [..T]`) splices
            // its own elements, so each pack lands directly in the literal's
            // type and monomorphize expands it there. A bare `TypePack`
            // (`[..T::method()]`) is already one.
            return SpreadElems::Open(
                self.tysys
                    .type_table
                    .borrow()
                    .elem_types_or_self(spread_type_id),
            );
        }
        if let Some(mapped) = self.spread_pack_map_type(inner, spread_type_id) {
            // Pack-map `..F::method()` whose return type is pack-independent:
            // a homogeneous pack of the return type, arity `|F|`, expanded at
            // monomorphization.
            return SpreadElems::Open(vec![mapped]);
        }
        let spread_elems = self.tysys.type_table.borrow().as_tuple(spread_type_id);
        let Some(inner_elems) = spread_elems else {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: "spread operator `..` can only be used with tuple types".to_string(),
                span: spread.span(),
            });
            return SpreadElems::Open(vec![spread_type_id]);
        };
        SpreadElems::Fixed(inner_elems)
    }

    /// The type pack a spread operand's static call is made on: `F::method()`
    /// parses as a `Call` whose callee is a two-segment path `F::method`;
    /// returns `Some` when `F` is a type pack in scope.
    pub(super) fn call_pack_subject(&self, inner: &Expr) -> Option<TypeId> {
        let Expr::Call(call) = inner else {
            return None;
        };
        let Expr::Ident(id) = &call.callee else {
            return None;
        };
        if id.segments.len() != 2 {
            return None;
        }
        let receiver = &id.segments[0];
        let subject = self.binder_at(receiver.id, &receiver.name)?;
        self.tysys
            .type_table
            .borrow()
            .is_type_pack(subject)
            .then_some(subject)
    }

    /// If `inner` is a static call on a type-pack subject (`F::method()`) whose
    /// return type `result_type` is pack-independent, build the mapped pack
    /// `..F::method()` — `result_type` repeated `|F|` times.
    fn spread_pack_map_type(&mut self, inner: &Expr, result_type: TypeId) -> Option<TypeId> {
        let pack = self.call_pack_subject(inner)?;
        // Only this scope knows `F` is a pack rather than a plain type param,
        // so record the answer for reify instead of leaving it to re-derive one.
        self.sem.types.pack_spread_subjects.insert(inner.id(), pack);
        Some(
            self.tysys
                .type_table
                .borrow_mut()
                .map_pack(pack, result_type),
        )
    }

    /// Reconstruct the operand's expected type for `?` from the `?`-stripped
    /// expected payload `u` and the function's return type: `Option<u>` or
    /// `Result<u, F>`. `None` when there is no payload or the return type is not
    /// an Option/Result (a `?`-misuse `resolve_question_mark` reports).
    fn question_mark_operand_expected(
        &self,
        expected_payload: Option<TypeId>,
        return_type: TypeId,
    ) -> Option<TypeId> {
        let u = expected_payload?;
        if u == TypeTable::UNKNOWN || u == TypeTable::ERROR {
            return None;
        }
        // `None` error slot => Option wrapper; `Some(err)` => Result<_, err>.
        let result_err = {
            let tt = self.tysys.type_table.borrow();
            if tt.as_option(return_type).is_some() {
                None
            } else if let ResolvedType::Variant { type_args, .. } = tt.get(return_type)
                && tt.is_result(return_type)
                && type_args.len() == 2
            {
                Some(type_args[1])
            } else {
                return None;
            }
        };
        let mut tt = self.tysys.type_table.borrow_mut();
        Some(match result_err {
            None => tt.make_option(u),
            Some(err) => tt.make_result(u, err),
        })
    }

    /// Resolve the postfix `?`, desugaring `expr?` into a match that unwraps the
    /// success case and returns early on failure: `Result<T, E>` in a function
    /// returning `Result<U, F>` becomes
    /// `match expr { Ok(v) => v, Err(e) => return Result::Err(F::from(e)) }`,
    /// and `Option<T>` becomes `match expr { Some(v) => v, null => return null }`.
    pub(super) fn resolve_question_mark(
        &mut self,
        qm: &ast::TryOpExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // Propagate the `?`-stripped expected type backward to the operand, so a
        // generic call whose `T` is only in the Ok/Some payload infers from an
        // LHS annotation (`let v: U = call()?`) without a turbofish.
        let operand_expected = self.question_mark_operand_expected(expected_type, ctx.return_type);
        let inner_type = util::replaced(
            self,
            |e| &mut e.annotate_ctx.question_mark_operand,
            Some(qm.expr.id()),
            |this| this.resolve_expr(&qm.expr, ctx, operand_expected),
        )
        .0;
        let tt = self.tysys.type_table.borrow();
        // The type `?` evaluates to, also what a rejected `?` still types as so
        // that one fault is reported once and not again by every use of it.
        let (is_option, payload) = match (tt.as_option(inner_type), tt.as_result(inner_type)) {
            (Some(some), _) => (true, some),
            (None, Some((ok, _))) => (false, ok),
            (None, None) => {
                let type_name = tt.name(inner_type);
                drop(tt);
                let _ = self.emit(TypeError::InvalidQuestionMark {
                    message: format!("cannot use ? on type {type_name}"),
                    span: qm.span,
                });
                return TypeTable::UNIT;
            }
        };
        let ret_is_option = tt.as_option(ctx.return_type).is_some();
        let ret_is_result = tt.is_result(ctx.return_type);
        drop(tt);

        if ctx.is_async {
            let _ = self.emit(TypeError::TryInAsync { span: qm.span });
            return payload;
        }
        if ctx.in_handler_method {
            let _ = self.emit(TypeError::TryInHandler { span: qm.span });
            return payload;
        }
        let mismatch = match (is_option, ret_is_option, ret_is_result) {
            (true, true, _) | (false, _, true) => None,
            (true, false, true) => Some("cannot use ? on Option in a function returning Result"),
            (false, true, false) => Some("cannot use ? on Result in a function returning Option"),
            (_, false, false) => Some("? requires function to return Result or Option"),
        };
        if let Some(message) = mismatch {
            let _ = self.emit(TypeError::InvalidQuestionMark {
                message: message.to_string(),
                span: qm.span,
            });
            return payload;
        }

        if is_option {
            self.resolve_question_mark_option(inner_type, ctx)
        } else {
            self.resolve_question_mark_result(inner_type, ctx, qm.id, qm.span)
        }
    }

    fn resolve_question_mark_option(
        &self,
        inner_type: TypeId,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let some_type = self
            .tysys
            .type_table
            .borrow()
            .as_option(inner_type)
            .unwrap();

        // Allocate a local for the Some payload binding (walk-order parity).
        ctx.enter_scope()
            .add_local("$qm_v".to_string(), some_type, false, None);

        // Reify rebuilds the `Option` `?` desugar
        // (`reify_question_mark_option`) from the AST, allocating its own
        // `$qm_v` local. The body walk keeps the scope/local allocation
        // (walk-order parity) and projects the unwrapped `Some` payload type.
        some_type
    }

    fn resolve_question_mark_result(
        &mut self,
        inner_type: TypeId,
        ctx: &mut FunctionContext,
        qm_id: AstId,
        qm_span: Span,
    ) -> TypeId {
        let return_type = ctx.return_type;

        // Extract T, E from inner Result<T, E>
        let tt = self.tysys.type_table.borrow();
        let (ok_type, inner_err_type) = match tt.get(inner_type) {
            ResolvedType::Variant { type_args, .. } if type_args.len() == 2 => {
                (type_args[0], type_args[1])
            }
            _ => panic!("? operand must be Result<T, E>"),
        };
        // Extract F from return Result<U, F>
        let outer_err_type = match tt.get(return_type) {
            ResolvedType::Variant { type_args, .. } if type_args.len() == 2 => type_args[1],
            _ => panic!("? return type must be Result<U, F>"),
        };
        drop(tt);

        // The `$qm_v` local is allocated for walk-order parity; reify rebuilds
        // the `?` desugar and its own bindings, so the index is not kept here.
        let mut scope = ctx.enter_scope();
        scope.add_local("$qm_v".to_string(), ok_type, false, None);
        scope.add_local("$qm_e".to_string(), inner_err_type, false, None);

        // A conversion an impl supplies records `FromCallFacts` keyed by the
        // `?`, which reify replays as the call. One that needs no impl, to the
        // same type or across a newtype boundary, records nothing, and reify
        // casts. Reported here rather than at the call, so an unreached
        // function is held to it too.
        // A side naming a type that did not resolve is already reported, and
        // no impl converts to or from it.
        let needs_impl = {
            let tt = self.tysys.type_table.borrow();
            !tt.converts_without_impl(outer_err_type, inner_err_type)
                && !tt.mentions_error(outer_err_type)
                && !tt.mentions_error(inner_err_type)
        };
        if needs_impl {
            let from = {
                let tt = self.tysys.type_table.borrow();
                tt.compiler_trait_fq(CompilerItem::From)
                    .with_args(vec![tt.fq_type_name(inner_err_type)])
            };
            if self
                .tysys
                .type_implements_trait(&self.annotate_ctx, outer_err_type, &from)
            {
                self.resolve_from_call(outer_err_type, inner_err_type, &from, qm_id);
            } else {
                let (outer, inner) = {
                    let tt = self.tysys.type_table.borrow();
                    tt.names_for_mismatch(outer_err_type, inner_err_type)
                };
                let _ = self.emit(TypeError::InvalidQuestionMark {
                    message: format!(
                        "`?` cannot convert the error `{inner}` into `{outer}`: `{outer}` does not implement `From<{inner}>`"
                    ),
                    span: qm_span,
                });
            }
        }

        // Reify rebuilds the `Result` `?` desugar
        // (`reify_question_mark_result`) from the AST + the recorded
        // `FromCallFacts`. The body walk keeps the scope / local allocation
        // and the `resolve_from_call` fact-recording, and projects the
        // unwrapped `Ok` payload type.
        ok_type
    }

    /// Record the facts for `target_type::from(value)` off the
    /// `impl From<from_type> for target_type`, under the `?` that converts
    /// through it, so reify rebuilds the `Call` without re-walking impl blocks
    /// or re-mangling.
    fn resolve_from_call(
        &mut self,
        target_type: TypeId,
        from_type: TypeId,
        from: &FqTraitName,
        qm_id: AstId,
    ) {
        let tt = self.tysys.type_table.borrow();
        // Reify reads the names below back as written, so an unsolved type
        // would mangle into a callee no monomorphization produces.
        assert!(
            !tt.contains_infer_var(target_type) && !tt.contains_infer_var(from_type),
            "`From` conversion recorded over an unsolved type"
        );
        let param_binder = matches!(tt.get(target_type), ResolvedType::TypeParam { .. })
            .then(|| tt.fq_type_name(target_type));
        drop(tt);

        let (impl_def, module_source) = self.find_from_impl(target_type, from);
        let target_receiver = match (impl_def, param_binder) {
            (Some(def), _) => {
                self.impl_receiver(&self.tysys.trait_env.impl_headers[&def], target_type)
            }
            (None, Some(binder)) => binder,
            (None, None) => unreachable!(
                "the caller checked `From` holds, which for a type that is no parameter selects a block"
            ),
        };

        // The trait as the selected block writes it, which names its function:
        // `From<T>` for `impl<T> From<T> for Slot<T>`.
        let trait_name = match impl_def {
            Some(def) => self
                .tysys
                .trait_env
                .fq_trait_of_impl(
                    &self.tysys.trait_env.impl_headers[&def],
                    &self.tysys.resolutions,
                )
                .expect("a `From` impl names its trait"),
            None => from.clone(),
        };
        // A generic block's function is instantiated at what the target binds,
        // and at every slot where the source the trait reference names settles
        // one only it names (`S` in `impl<S> From<S> for Failure`).
        let receiver_args = match impl_def {
            Some(def) if !self.tysys.trait_env.impl_headers[&def].is_concrete() => self
                .tysys
                .receiver_args_at_impl(Some(target_type), &[], impl_def)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let impl_type_args = match impl_def {
            Some(def) if self.tysys.type_table.borrow().impl_trait_sets_params(def) => {
                let (given, asked) = {
                    let mut tt = self.tysys.type_table.borrow_mut();
                    let mut asked = TypeArgMap::default();
                    let written = tt.impl_trait_args(def).to_vec();
                    tt.bind_each_into(&written, &[from_type], &mut asked);
                    (tt.impl_receiver_slots(def, target_type), asked)
                };
                self.impl_instance_args(def, given, &asked)
            }
            _ => receiver_args.clone(),
        };
        let type_param_receiver = impl_def.is_none();
        // Through a bound the trait's own method is the callee, whose edges
        // keep every impl live until monomorphization picks one.
        let method_def = if type_param_receiver {
            self.tysys
                .compiler_trait_def(CompilerItem::From)
                .and_then(|from| self.tysys.trait_env.trait_method_decl(from, "from"))
        } else {
            impl_def.and_then(|def| self.tysys.declared_method(def, "from"))
        };
        self.sem.types.from_call_facts.insert(
            qm_id,
            FromCallFacts {
                method_def,
                module_source,
                target_name: target_receiver,
                type_param_receiver,
                trait_name,
                receiver_args,
                impl_type_args,
            },
        );
    }

    /// The block the solver selects for `target_type: from` and the module
    /// that wrote it. No block where the target is a type parameter, whose
    /// impl monomorphization picks.
    fn find_from_impl(
        &self,
        target_type: TypeId,
        from: &FqTraitName,
    ) -> (Option<DefId>, ModuleSource) {
        let keys =
            self.tysys
                .solver()
                .bound_impls(&self.tysys, &self.annotate_ctx, target_type, from);
        // The current module wins a tie.
        let defs = self.tysys.resolutions.defs();
        keys.iter()
            .find(|key| *defs.module(**key) == self.current_module_source)
            .or_else(|| keys.first())
            .map_or_else(
                || (None, self.current_module_source.clone()),
                |key| (Some(*key), defs.module(*key).clone()),
            )
    }
}

impl TypeSystem {
    /// Signature, defining module and defining name of the function an identifier
    /// references; the defining name (`foo` under `use { foo as bar }`) is the mono key.
    pub(super) fn lookup_func_sig_for_ref(
        &self,
        ident: &ast::IdentExpr,
    ) -> Option<(FunctionSig, ModuleSource, String)> {
        let def = self.free_function_at(ident.id)?;
        let sig = self.signatures.function_sig(def)?.clone();
        let defs = self.resolutions.defs();
        Some((sig, defs.module(def).clone(), defs.name(def).to_string()))
    }

    /// The branch type that types a block its use site expects nothing from:
    /// the first that is not `never`, `unit` or unresolved, else the first.
    fn representative_branch_type(&self, branch_types: &[TypeId]) -> TypeId {
        let tt = self.type_table.borrow();
        branch_types
            .iter()
            .copied()
            .find(|&t| t != TypeTable::NEVER && t != TypeTable::UNIT && !tt.is_indefinite(t))
            .or_else(|| {
                branch_types
                    .iter()
                    .copied()
                    .find(|&t| t != TypeTable::NEVER)
            })
            .unwrap_or(branch_types[0])
    }

    /// The keys of the values a pattern of this type may take: an integer's or
    /// a `char`'s own, or a float's [`util::float_order_key`]s.
    fn int_domain(&self, scrutinee_type: TypeId) -> Option<IntDomain> {
        let ResolvedType::Primitive(prim) = *self.type_table.borrow().get(scrutinee_type) else {
            return None;
        };
        if let Some(format) = FloatFormat::of(prim) {
            let infinity = util::float_infinity_key(format);
            return Some(IntDomain {
                min: -infinity,
                max: infinity + 1,
                hole: None,
                kind: DomainKind::Float(format),
            });
        }
        let is_char = prim == PrimitiveType::Char;
        primitive_range(prim).map(|(min, max)| IntDomain {
            min,
            max,
            hole: is_char.then_some(SURROGATES),
            kind: if is_char {
                DomainKind::Char
            } else {
                DomainKind::Int
            },
        })
    }

    /// `None` for values the type cannot hold, reported where the pattern resolved.
    fn exh_int(&self, lo: i128, hi: i128, scrutinee_type: TypeId) -> Option<Pat> {
        let domain = self.int_domain(scrutinee_type);
        if domain.is_some_and(|d| lo < d.min || hi > d.max) {
            return None;
        }
        Some(Pat::Int { lo, hi, domain })
    }

    /// The pack a comprehension's iterable walks: its `(name, index)` and the
    /// type one step of `walk` binds.
    pub(super) fn comprehension_pack(
        &self,
        iterable_type: TypeId,
        walk: u32,
    ) -> Option<(TypeId, TypeId)> {
        let mut table = self.type_table.borrow_mut();
        let (elems, _) = table.as_tuple_through_ref(iterable_type)?;
        let pack = table.pack_in(&elems)?;
        Some((pack, table.pack_step_type(pack, walk)))
    }

    /// The type one step of `walk` over the pack in `elements` binds.
    pub(super) fn pack_element_type(&self, elements: &[TypeId], walk: u32) -> Option<TypeId> {
        let mut table = self.type_table.borrow_mut();
        let pack = table.pack_in(elements)?;
        Some(table.pack_step_type(pack, walk))
    }

    /// Element type at a literal index into a tuple, which may carry a
    /// variadic pack; only the scalars ahead of the pack have a fixed position.
    pub(super) fn tuple_literal_index_type(
        &self,
        elements: &[TypeId],
        index: usize,
    ) -> Result<TypeId, String> {
        let table = self.type_table.borrow();
        let Some(pack_pos) = elements.iter().position(|&t| table.is_type_pack(t)) else {
            return elements.get(index).copied().ok_or_else(|| {
                format!(
                    "tuple index {index} out of bounds, tuple has {} elements",
                    elements.len()
                )
            });
        };
        if index < pack_pos {
            return Ok(elements[index]);
        }
        Err(format!(
            "tuple index {index} lands on a variadic pack, whose arity and element \
             types are only known once it expands; walk the tuple with `for-of` or \
             a comprehension instead"
        ))
    }

    /// The type one step of `walk` over a comprehension's iterable binds.
    pub(super) fn comprehension_pack_elem(
        &self,
        iterable_type: TypeId,
        walk: u32,
    ) -> Option<TypeId> {
        self.comprehension_pack(iterable_type, walk)
            .map(|(_, elem)| elem)
    }
}

/// The values an integer literal may take at `prim`. `char` is included:
/// a `\u{…}` escape is checked against the scalar range the same way.
fn primitive_range(prim: PrimitiveType) -> Option<(i128, i128)> {
    match prim {
        PrimitiveType::Char => Some((0, 0x0010_FFFF)),
        other => other.int_range(),
    }
}

/// The code points inside `char`'s range that no `char` holds: it is a Unicode
/// scalar value.
const SURROGATES: [i128; 2] = [0xD800, 0xDFFF];

enum LiteralOrdValue {
    Int(i128),
    Float(f64),
    Char(u32),
}

impl LiteralOrdValue {
    fn is_greater_than(&self, other: &Self) -> bool {
        match (self, other) {
            (LiteralOrdValue::Int(a), LiteralOrdValue::Int(b)) => a > b,
            (LiteralOrdValue::Float(a), LiteralOrdValue::Float(b)) => a > b,
            (LiteralOrdValue::Int(a), LiteralOrdValue::Float(b)) => *a as f64 > *b,
            (LiteralOrdValue::Float(a), LiteralOrdValue::Int(b)) => *a > *b as f64,
            (LiteralOrdValue::Char(a), LiteralOrdValue::Char(b)) => a > b,
            _ => false, // different kinds — type mismatch error handles this
        }
    }

    /// The value as `const_eval` holds it; `None` past 64 bits.
    fn to_const(&self) -> Option<Value> {
        match *self {
            LiteralOrdValue::Int(v) if v < 0 => Some(Value::Int {
                value: i64::try_from(v).ok()? as u64,
                prim: PrimitiveType::I64,
            }),
            LiteralOrdValue::Int(v) => Some(Value::Int {
                value: u64::try_from(v).ok()?,
                prim: PrimitiveType::U64,
            }),
            LiteralOrdValue::Float(value) => Some(Value::Float {
                value,
                prim: PrimitiveType::F64,
            }),
            LiteralOrdValue::Char(c) => char::from_u32(c).map(Value::Char),
        }
    }

    fn from_const(value: Value) -> Option<Self> {
        match value {
            Value::Int { value, prim } if is_signed_int(prim) => {
                Some(LiteralOrdValue::Int(i128::from(value as i64)))
            }
            Value::Int { value, .. } => Some(LiteralOrdValue::Int(i128::from(value))),
            Value::Float { value, .. } => Some(LiteralOrdValue::Float(value)),
            Value::Char(c) => Some(LiteralOrdValue::Char(c as u32)),
            Value::Bool(_) => None,
            Value::Null
            | Value::Unit
            | Value::Aggregate { .. }
            | Value::Seq { .. }
            | Value::Variant { .. } => unreachable!("`eval_cast` yields a scalar"),
        }
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Extract a compile-time orderable value from a literal expression.
    /// Returns the value in its native representation to avoid precision loss.
    fn extract_literal_ord_value(&self, expr: &Expr) -> Option<LiteralOrdValue> {
        match expr {
            Expr::Literal(lit) => match &lit.value {
                Literal::Number(s) if defaults_to_float(s) => {
                    float_literal_bits(s, FloatFormat::F64)
                        .ok()
                        .map(|bits| LiteralOrdValue::Float(f64::from_bits(bits)))
                }
                Literal::Number(s) => util::parse_i128_literal(s).ok().map(LiteralOrdValue::Int),
                Literal::Char(s) => unescape_char(s)
                    .ok()
                    .map(|c| LiteralOrdValue::Char(c as u32)),
                Literal::Byte(s) => unescape_byte(s)
                    .ok()
                    .map(|b| LiteralOrdValue::Int(i128::from(b))),
                _ => None,
            },
            Expr::Unary(unary) if unary.op == ast::UnaryOp::Neg => {
                match self.extract_literal_ord_value(&unary.expr)? {
                    LiteralOrdValue::Int(v) => Some(LiteralOrdValue::Int(-v)),
                    LiteralOrdValue::Float(v) => Some(LiteralOrdValue::Float(-v)),
                    LiteralOrdValue::Char(_) => None,
                }
            }
            Expr::Cast(cast) => {
                let recorded = self.sem.types.expression_types.get(&expr.id()).copied()?;
                let target = prim_of(recorded, &self.tysys.type_table.borrow())?;
                let source = self.extract_literal_ord_value(&cast.expr)?.to_const()?;
                LiteralOrdValue::from_const(eval_cast(source, target)?)
            }
            _ => None,
        }
    }

    /// Resolve a range expression: `a..<b` or `a..=b`
    pub(super) fn resolve_range(
        &mut self,
        range: &RangeExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let element = expected_type.and_then(|t| {
            let tt = self.tysys.type_table.borrow();
            tt.range_element(t, range.kind)
                .filter(|&e| is_numeric_literal_target(&tt, e) || tt.is_infer_var(e))
        });
        if let Some(element) = element {
            self.sem.types.range_element_hints.insert(range.id, element);
        }
        let order = range_endpoint_order(range, element);
        let (start, end) = order.resolve(
            &range.start,
            &range.end,
            |expr, hint| self.resolve_expr(expr, ctx, hint),
            |&ty| ty,
        );

        if start != end && start != TypeTable::ERROR && end != TypeTable::ERROR {
            let type_table = self.tysys.type_table.borrow();
            let start_name = type_table.name(start);
            let end_name = type_table.name(end);
            if start_name != end_name {
                let op_str = range.kind.operator();
                let _ = self.emit(TypeError::TypeMismatch {
                    expected: start_name,
                    found: format!(
                        "{end_name} (range `{op_str}` requires both operands to have the same type)"
                    ),
                    span: range.span,
                });
                return TypeTable::ERROR;
            }
        }

        let element_type = start;

        let ord_trait_name = self
            .tysys
            .type_table
            .borrow()
            .compiler_trait_name(CompilerItem::Ord)
            .to_string();
        let ord = self.tysys.compiler_trait(CompilerItem::Ord);
        assert!(ord.is_some(), "core:prelude declares Ord");
        // Literal bounds pending at a variable settle to a number, which is `Ord`.
        let pending = self.tysys.type_table.borrow().is_infer_var(element_type);
        if element_type != TypeTable::ERROR
            && !pending
            && !self.enforce_single_bound_args(
                element_type,
                &ord_trait_name,
                ord.as_ref(),
                "T",
                range.span,
            )
        {
            return TypeTable::ERROR;
        }

        if let Some(start_val) = self.extract_literal_ord_value(&range.start)
            && let Some(end_val) = self.extract_literal_ord_value(&range.end)
        {
            let is_reversed = start_val.is_greater_than(&end_val);
            if is_reversed {
                let op_str = range.kind.operator();
                let _ = self.emit(TypeError::InvalidLiteral {
                    message: format!(
                        "reversed range `{op_str}` is not supported (start must be less than end)"
                    ),
                    span: range.span,
                });
                return TypeTable::ERROR;
            }
        }

        let (struct_name, struct_type) = self.tysys.range_type(range.kind, element_type);

        // Mangled name for the resulting `TirExprKind::StructLiteral`.
        // The monomorphizer keys instantiation lookup on this form
        // (`RangeExclusive<i32>`), so there is one spelling of it: the body
        // walk mangles it here and records it, and reify reads it back instead
        // of running its own `mangle_generic_name`.
        let arg_names = vec![
            self.tysys
                .type_table
                .borrow()
                .mangle_type_arg_for_generic(element_type),
        ];
        let mangled_name = mangle_generic_name(&struct_name, &arg_names);
        self.record_generic_instantiation_with_mangle(
            range.id,
            vec![element_type],
            struct_type,
            Some(mangled_name),
        );

        struct_type
    }
}

/// The outer bindings a closure body may write, found before its walk so the
/// frame owning each can box it for every closure between.
#[derive(Default)]
pub(super) struct CaptureWrites {
    pub(super) assigned: IndexSet<String>,
    /// Taken `&mut` or a method's receiver: a write only where the walk
    /// finds a `&mut` of this storage.
    pub(super) mut_referenced: IndexSet<String>,
}

/// Records the outer bindings a closure body may write, walking it under its
/// own binders. Unhandled syntax falls through to `AstVisitor`'s `walk_*`.
struct CaptureWritesCollector {
    writes: CaptureWrites,
    /// Names bound inside the closure and in scope at this point of the walk. A
    /// write to one names that binding, not the outer one it shadows.
    shadowed: Vec<String>,
}

impl CaptureWritesCollector {
    /// The outer binding `place` roots at, unless the closure binds that name.
    fn outer_root<'e>(&self, place: &'e ast::Expr) -> Option<&'e str> {
        source_place::binding(place)
            .map(|id| id.name.as_str())
            .filter(|name| !self.shadowed.iter().any(|s| s == name))
    }

    fn record_target(&mut self, target: &ast::Expr) {
        if let Some(name) = self.outer_root(target) {
            self.writes.assigned.insert(name.to_string());
        }
    }

    fn record_mut_ref(&mut self, place: &ast::Expr) {
        if let Some(name) = self.outer_root(place) {
            self.writes.mut_referenced.insert(name.to_string());
        }
    }

    /// Walk `body` and drop whatever it bound afterwards. Every `walk_*` default
    /// visits a binder's pattern after the value it destructures, so a name
    /// enters scope exactly where the source puts it.
    fn scoped(&mut self, body: impl FnOnce(&mut Self)) {
        let depth = self.shadowed.len();
        body(self);
        self.shadowed.truncate(depth);
    }

    /// Walk a closure's body under its own parameters. A write to one of those
    /// names is that parameter's, not the outer binding it shadows.
    fn closure_body(&mut self, closure: &ast::ClosureExpr) {
        self.scoped(|s| {
            s.shadowed
                .extend(closure.params.iter().map(|p| p.name.clone()));
            s.visit_expr(&closure.body);
        });
    }

    /// Walk a condition and the block its bindings reach. They reach that block
    /// and nothing else — an `else` arm and the statements after do not see them.
    fn conditional(&mut self, condition: &ast::Condition, then_block: &ast::Block) {
        self.scoped(|c| {
            c.visit_condition(condition);
            c.visit_block(then_block);
        });
    }
}

impl AstVisitor<'_> for CaptureWritesCollector {
    fn visit_expr(&mut self, expr: &ast::Expr) {
        match expr {
            ast::Expr::Assign(a) => {
                for place in a.places() {
                    self.record_target(place);
                }
                // Still descend into the target (it may contain
                // sub-expressions like `arr[bump()] = ...`) and the value.
                ast::walk_expr(self, expr);
            }
            ast::Expr::CompoundAssign(ca) => {
                self.record_target(&ca.target);
                ast::walk_expr(self, expr);
            }
            ast::Expr::Unary(u) if u.op == ast::UnaryOp::MutRef => {
                self.record_mut_ref(&u.expr);
                ast::walk_expr(self, expr);
            }
            ast::Expr::MethodCall(call) => {
                self.record_mut_ref(&call.receiver);
                ast::walk_expr(self, expr);
            }
            ast::Expr::Closure(c) => self.closure_body(c),
            ast::Expr::If(e) => {
                self.conditional(&e.condition, &e.then_block);
                if let Some(eb) = &e.else_block {
                    self.visit_block(eb);
                }
            }
            // A `matches` pattern binds for its guard, a comprehension's for its
            // body, and neither outlives the expression.
            ast::Expr::Matches(_) | ast::Expr::TupleComprehension(_) => {
                self.scoped(|s| ast::walk_expr(s, expr));
            }
            _ => ast::walk_expr(self, expr),
        }
    }

    fn visit_pattern(&mut self, pattern: &ast::Pattern) {
        let shadowed = &mut self.shadowed;
        ast::for_each_pattern_name(pattern, &mut |name, _| shadowed.push(name.to_string()));
    }

    fn visit_block(&mut self, block: &ast::Block) {
        self.scoped(|s| ast::walk_block(s, block));
    }

    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        match stmt {
            // A `let`'s binding reaches the rest of its block, which
            // `visit_block` closes.
            ast::Stmt::Let(_) => ast::walk_stmt(self, stmt),
            ast::Stmt::If(s) => {
                self.conditional(&s.condition, &s.then_block);
                if let Some(eb) = &s.else_block {
                    self.visit_block(eb);
                }
            }
            // A loop calls `next` on its operand, as a method call does on its
            // receiver.
            ast::Stmt::ForOf(s) => {
                self.record_mut_ref(&s.iterable);
                self.scoped(|c| ast::walk_stmt(c, stmt));
            }
            // Every other statement's bindings — a `for` init, a `for-of`
            // pattern, a `while let` — reach no further than the statement.
            _ => self.scoped(|s| ast::walk_stmt(s, stmt)),
        }
    }

    fn visit_match_expr(&mut self, m: &ast::MatchExpr) {
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            self.scoped(|s| {
                s.visit_pattern(&arm.pattern);
                if let Some(guard) = &arm.guard {
                    s.visit_expr(guard);
                }
                s.visit_expr(&arm.body);
            });
        }
    }
}

/// A bare name (`Red`, `Some`) read as a case at a site.
pub(super) enum BareCase {
    /// A case of the expected type, `spelled` in its `Type::Case` form.
    Of { owner: DefId, spelled: String },
    /// A case with no expected type to supply it; the error is emitted.
    NeedsContext,
    /// No case.
    None,
}

/// How to name the type an impl member is declared on.
pub(super) enum MemberOwner<'a> {
    Type(TypeId),
    Named(&'a str),
    Written(Option<&'a ast::Type>),
}
