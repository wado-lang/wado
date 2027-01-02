//! Numeric literal coercion and type coercion.

use super::Elaborator;
use super::infer::{infer_var_answers, unify};
use super::instantiate::Instantiated;
use super::scope::Scope;
use super::synth::{ArgClass, NumberForm};
use super::types::{FunctionContext, LendTaken, TypeError};
use super::tysys::TypeSystem;
use super::util;
use crate::ast::AstId;
use crate::ast::{self, BinaryOp, Expr, Literal, LiteralMember, UnaryOp};
use crate::compiler_host::CompilerHost;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::elaborator::float_literal::{FloatFormat, float_literal_bits};
use crate::elaborator::sem::types::{
    CoercionKind, KeyValueCoercionFacts, LiteralCallee, LiteralConversion, LiteralFromCall,
    SequenceCoercionFacts,
};
use crate::elaborator::typecheck::{TypeCheckResult, check_assignable};
use crate::elaborator::types::FromArrayInfo;
use crate::escape::unescape_byte;
use crate::hashmap::IndexMap;
use crate::lexer::{defaults_to_float, has_decimal_point};
use crate::module_source::ModuleSource;
use crate::name::FqTraitName;
use crate::tir::{InferVarId, ResolvedType, StructDef, TraitRef, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Whether `expr` is a literal — the only position implicit conversion reaches
/// (WEP 2026-08-24). A template string, a variable, and a call are not.
fn is_literal_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) | Expr::TupleLiteral(_) => true,
        Expr::StructLiteral(struct_lit) => struct_lit.path.is_none(),
        Expr::Unary(unary) => unary.op == UnaryOp::Neg && matches!(&unary.expr, Expr::Literal(_)),
        _ => false,
    }
}

/// A numeric literal's spelling: what [`Elaborator::try_coerce_numeric_literal`]
/// needs to re-read it against a target type.
pub(crate) enum NumericLiteralKind<'a> {
    /// `42`, `0x2a`, `3.14`.
    Number(&'a str),
    /// `b'0'`, a `u8`-valued integer literal.
    Byte(&'a str),
}

/// One of the numeric-literal shapes implicit conversion retargets (WEP
/// 2026-08-24), with the nodes whose spans its diagnostics point at.
pub(crate) struct NumericLiteral<'a> {
    pub(crate) kind: NumericLiteralKind<'a>,
    pub(crate) lit: &'a ast::LiteralExpr,
    /// The `-` wrapper of a negated literal.
    pub(crate) neg: Option<&'a ast::UnaryExpr>,
}

/// Classify `expr` as a numeric literal, or `None` when it is not one.
///
/// The single enumeration of these shapes: every walk that asks whether an
/// operand takes its type from the other one reads it, so a shape cannot be
/// coercible to one walk and already-typed to another. It was three
/// enumerations, and they drifted — `b'0' <= b` failed to type-check where
/// `48 <= b` passed.
///
/// The non-numeric arms are enumerated rather than caught by `_`, so a new
/// [`Expr`] variant forces a decision here.
pub(crate) fn classify_numeric_literal(expr: &Expr) -> Option<NumericLiteral<'_>> {
    match expr {
        Expr::Literal(lit) => match &lit.value {
            Literal::Number(repr) => Some(NumericLiteral {
                kind: NumericLiteralKind::Number(repr),
                lit,
                neg: None,
            }),
            Literal::Byte(raw) => Some(NumericLiteral {
                kind: NumericLiteralKind::Byte(raw),
                lit,
                neg: None,
            }),
            _ => None,
        },
        Expr::Unary(unary) if unary.op == UnaryOp::Neg => match &unary.expr {
            Expr::Literal(lit) => match &lit.value {
                Literal::Number(repr) => Some(NumericLiteral {
                    kind: NumericLiteralKind::Number(repr),
                    lit,
                    neg: Some(unary),
                }),
                _ => None,
            },
            _ => None,
        },
        Expr::Unary(_)
        | Expr::Ident(_)
        | Expr::Binary(_)
        | Expr::Assign(_)
        | Expr::CompoundAssign(_)
        | Expr::ComparisonChain(_)
        | Expr::Call(_)
        | Expr::MethodCall(_)
        | Expr::StaticMethodCall(_)
        | Expr::FieldAccess(_)
        | Expr::Index(_)
        | Expr::Block(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::Matches(_)
        | Expr::Closure(_)
        | Expr::TemplateString(_)
        | Expr::TaggedTemplate(_)
        | Expr::Cast(_)
        | Expr::StructLiteral(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::LabeledBlock(_)
        | Expr::TryOp(_)
        | Expr::Spread(..)
        | Expr::Range(_)
        | Expr::WithHandler(_)
        | Expr::Error(_) => None,
    }
}

/// Whether `expr` is one of the shapes [`classify_numeric_literal`] names.
pub(crate) fn is_numeric_literal_expr(expr: &Expr) -> bool {
    classify_numeric_literal(expr).is_some()
}

/// The numeric literals `expr` is built from, where it is one, or an
/// arithmetic, bitwise or shift operation over such (`1 << 32`, `~7`,
/// `-(1 + 2)`): a value whose type is the one its literals take.
fn literal_operands(expr: &Expr) -> Option<Vec<&Expr>> {
    if is_numeric_literal_expr(expr) {
        return Some(vec![expr]);
    }
    match expr {
        Expr::Binary(binary) if binary.op.is_numeric() => {
            let mut operands = literal_operands(&binary.left)?;
            operands.extend(literal_operands(&binary.right)?);
            Some(operands)
        }
        Expr::Unary(unary) if matches!(unary.op, UnaryOp::Neg | UnaryOp::BitNot) => {
            literal_operands(&unary.expr)
        }
        Expr::Binary(_)
        | Expr::Unary(_)
        | Expr::Literal(_)
        | Expr::Ident(_)
        | Expr::Assign(_)
        | Expr::CompoundAssign(_)
        | Expr::ComparisonChain(_)
        | Expr::Call(_)
        | Expr::MethodCall(_)
        | Expr::StaticMethodCall(_)
        | Expr::FieldAccess(_)
        | Expr::Index(_)
        | Expr::Block(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::Matches(_)
        | Expr::Closure(_)
        | Expr::TemplateString(_)
        | Expr::TaggedTemplate(_)
        | Expr::Cast(_)
        | Expr::StructLiteral(_)
        | Expr::TupleLiteral(_)
        | Expr::TupleComprehension(_)
        | Expr::LabeledBlock(_)
        | Expr::TryOp(_)
        | Expr::Spread(..)
        | Expr::Range(_)
        | Expr::WithHandler(_)
        | Expr::Error(_) => None,
    }
}

/// Whether `expr` is built from numeric literals alone, through `-`, `~` and
/// the numeric binary operators, and so takes its type from its context as a
/// bare literal does: `~7`, `1 << 40`.
pub(super) fn is_literal_arithmetic(expr: &Expr) -> bool {
    literal_operands(expr).is_some()
}

/// How much a value says of its own type, the most first. The less it says, the
/// more it takes from its context: with `xs: List<i32>`, the `[2, 3]` of
/// `f([[2, 3]], xs)` is a list because `xs` is one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Evidence {
    /// The value has a type of its own.
    Typed,
    /// A sequence or unnamed struct literal holding such a value.
    HoldsTyped,
    /// A number, a string, a character, a `bool` or a `null`.
    Literal,
    /// A sequence or unnamed struct literal of literals alone.
    HoldsLiterals,
    /// A closure, whose parameters read what everything else answered.
    Closure,
}

impl Evidence {
    pub(super) const ALL: [Self; 5] = [
        Self::Typed,
        Self::HoldsTyped,
        Self::Literal,
        Self::HoldsLiterals,
        Self::Closure,
    ];

    pub(super) fn of(value: &Expr) -> Self {
        match value {
            Expr::Closure(_) => Self::Closure,
            Expr::Literal(_) => Self::Literal,
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::Ref | UnaryOp::MutRef) => {
                Self::of(&unary.expr)
            }
            Expr::Spread(inner, _) => Self::of(inner),
            Expr::TupleLiteral(tuple) => Self::of_parts(tuple.elements.iter()),
            Expr::StructLiteral(lit) if lit.path.is_none() => Self::of_parts(
                (lit.fields.iter().map(|field| &field.value))
                    .chain(lit.spreads.iter().map(|spread| &*spread.expr)),
            ),
            _ if is_literal_arithmetic(value) => Self::Literal,
            _ => Self::Typed,
        }
    }

    fn of_parts<'a>(mut parts: impl Iterator<Item = &'a Expr>) -> Self {
        let literal = |part: &Expr| matches!(Self::of(part), Self::Literal | Self::HoldsLiterals);
        if parts.all(literal) {
            Self::HoldsLiterals
        } else {
            Self::HoldsTyped
        }
    }
}

/// Whether a call argument takes its type from its context: a numeric literal,
/// an operation over such ([`is_literal_arithmetic`]), or `null`. Inference
/// defers it, so the other arguments bind the parameter first.
pub(super) fn answers_last(arg: Option<&Expr>) -> bool {
    arg.is_some_and(|arg| is_literal_arithmetic(arg) || TypeSystem::is_null_literal(arg))
}

/// The numeric literals, and operations over them ([`is_literal_arithmetic`]), a
/// call's arguments hold, at any depth, where the type expected of them is one
/// of the call's own open variables: `second(Pair { a: 1, b: 2 }, x)`. Each
/// answers last, as a literal argument does: it takes what the other arguments
/// answer its variable with, and a variable none of them answers takes the
/// literals' default.
///
/// A nested call's literal waits in the enclosing collection instead where its
/// value reaches the enclosing call: where its variable is chained to one of
/// these (`unbox(wrap(1), x)`), is named by the answer of one
/// (`same(wrap(1), x)`), or a field or method of the nested call's result is
/// read (`same(wrap(1).v, x)`, see [`Elaborator::resolve_projection`]).
pub(super) struct PendingLiterals {
    own_vars: Vec<TypeId>,
    literals: Vec<(Expr, TypeId)>,
    /// Collected for a projection whose receiver is resolving: it takes over
    /// every variable the receiver call leaves open.
    awaits_receiver: bool,
    /// The operators over one of `own_vars`, dispatched again once it is
    /// answered: `wrap(1).v + 1` is `i128`'s `Add` where `x: i128` answers.
    operators: Vec<DeferredOperator>,
}

/// An operator dispatched while an operand still named a variable a pending
/// call is to answer, with what dispatching it again reads.
pub(super) enum DeferredOperator {
    Unary {
        op: UnaryOp,
        operand: TypeId,
        span: Span,
        id: AstId,
    },
    Binary {
        left: TypeId,
        op: BinaryOp,
        right: TypeId,
        right_span: Span,
        span: Span,
        id: AstId,
    },
}

impl DeferredOperator {
    fn operands(&self) -> Vec<TypeId> {
        match *self {
            Self::Unary { operand, .. } => vec![operand],
            Self::Binary { left, right, .. } => vec![left, right],
        }
    }
}

impl PendingLiterals {
    pub(super) fn of_call(own_vars: &[TypeId]) -> Self {
        Self {
            own_vars: own_vars.to_vec(),
            literals: Vec::new(),
            awaits_receiver: false,
            operators: Vec::new(),
        }
    }

    fn of_projection() -> Self {
        Self {
            awaits_receiver: true,
            ..Self::of_call(&[])
        }
    }

    /// Whether nothing waits here.
    fn is_empty(&self) -> bool {
        self.own_vars.is_empty() && self.literals.is_empty() && self.operators.is_empty()
    }
}

impl Scope {
    /// Whether `ty` names variables, each belonging to a call whose literals
    /// are pending: that call answers them before its arguments settle, so a
    /// type naming them is not left unanswered.
    pub(super) fn awaits_pending_call(&self, tt: &TypeTable, ty: TypeId) -> bool {
        if self.pending_literals.is_empty() {
            return false;
        }
        let vars = tt.infer_vars_in(ty);
        !vars.is_empty() && vars.iter().all(|&var| self.pending_owns(|own| own == var))
    }

    /// Whether an argument of `trait_` names a variable belonging to a call
    /// whose literals are pending.
    pub(super) fn trait_awaits_pending_call(&self, tt: &TypeTable, trait_: &TraitRef) -> bool {
        let mut vars = (trait_.args.iter()).flat_map(|&arg| tt.infer_vars_in(arg));
        vars.any(|var| self.awaits_literal(var))
    }

    /// Whether the variable `var` belongs to a call whose literals are pending.
    pub(super) fn awaits_literal(&self, var: TypeId) -> bool {
        self.pending_owns(|own| own == var)
    }

    fn pending_owns(&self, is_var: impl Fn(TypeId) -> bool) -> bool {
        self.pending_literals
            .iter()
            .any(|pending| pending.own_vars.iter().copied().any(&is_var))
    }

    /// Whether a pending call holds literals waiting at the variable `var`.
    pub(super) fn literals_wait_at(&self, var: TypeId) -> bool {
        self.pending_literals
            .iter()
            .any(|pending| pending.literals.iter().any(|&(_, at)| at == var))
    }
}

/// A call's declared return type, in the frame its parameter types are in, and
/// the type its context expects of the result. It answers a variable the
/// arguments left open before the literals' default does.
#[derive(Clone, Copy)]
pub(super) struct ExpectedReturn {
    pub(super) declared: TypeId,
    pub(super) expected: TypeId,
}

/// A generic struct literal whose fields are resolved and whose variables are
/// not answered yet.
pub(super) struct OpenStructLiteral {
    pub(super) inst: Instantiated,
    pub(super) pending: PendingLiterals,
    pub(super) ret: Option<ExpectedReturn>,
}

/// What a call's site expects of its own variables, substituted into an
/// argument that takes its type from context. A closure takes them only where
/// they are what the site requires.
#[derive(Default)]
pub(super) struct ReturnHints {
    vars: IndexMap<InferVarId, TypeId>,
    reach_closures: bool,
}

/// The type `literals` take together where nothing else answers their
/// variable: `f64` if one is a float, else `i32` unless every one is a byte
/// literal.
fn shared_literal_default(literals: &[Expr]) -> TypeId {
    // Least to most general.
    const RANK: [TypeId; 3] = [TypeTable::U8, TypeTable::I32, TypeTable::F64];
    literals
        .iter()
        .flat_map(|expr| literal_operands(expr).expect("only literal operations are deferred"))
        .map(|expr| {
            let literal = classify_numeric_literal(expr).expect("an operand is a numeric literal");
            match literal.kind {
                NumericLiteralKind::Number(repr) if defaults_to_float(repr) => TypeTable::F64,
                NumericLiteralKind::Number(_) => TypeTable::I32,
                NumericLiteralKind::Byte(_) => TypeTable::U8,
            }
        })
        .max_by_key(|t| RANK.iter().position(|r| r == t))
        .expect("a variable is pending only with a literal")
}

/// The class `literals` take together.
fn literals_class(literals: &[Expr]) -> ArgClass {
    let form = if literals.iter().all(is_numeric_literal_expr) {
        NumberForm::Written
    } else {
        NumberForm::Computed
    };
    if shared_literal_default(literals) == TypeTable::F64 {
        ArgClass::FloatLit(form)
    } else {
        ArgClass::IntLit(form)
    }
}

/// Whether `expr` is built from numeric literals ([`is_literal_arithmetic`]),
/// one of them a byte literal. Among numeric literals that is the one that
/// arrives with a type of its own, and every operator over them takes one type
/// for both operands, so it settles a pair that has no other anchor.
fn holds_byte_literal(expr: &Expr) -> bool {
    literal_operands(expr).is_some_and(|operands| {
        operands.into_iter().any(|operand| {
            matches!(
                classify_numeric_literal(operand),
                Some(NumericLiteral {
                    kind: NumericLiteralKind::Byte(_),
                    ..
                })
            )
        })
    })
}

/// Whether a numeric literal can be `target`: a number, or a `NumberLiteral`.
pub(super) fn is_numeric_literal_target(tt: &TypeTable, target: TypeId) -> bool {
    is_number_target(tt, target) || tt.is_number_literal(target)
}

/// Whether `target` is a number, which arithmetic over literals can be as a
/// literal can: handing it down to one as an expected type says something. The
/// type surrounding an operation is not the type of its operands: a
/// comparison's is `bool`, which types neither side of `b'\n' == 10`.
pub(super) fn is_number_target(tt: &TypeTable, target: TypeId) -> bool {
    // `i128` / `u128` are structs, which no primitive test sees.
    is_primitive_literal_target(tt, target) || tt.wide_int_item(target).is_some()
}

/// Whether `target` is a number with a fraction, which a literal written with a
/// `.` or an exponent can be.
pub(super) fn is_fractional_target(tt: &TypeTable, target: TypeId) -> bool {
    tt.is_float(target) || tt.is_half(target)
}

/// Whether `operand` is a primitive a numeric literal can be. A literal beside
/// such an operand takes its type directly, since every operator on a primitive
/// takes `Self` on the right; a struct's operator trait says what the right is.
pub(super) fn is_primitive_literal_target(tt: &TypeTable, operand: TypeId) -> bool {
    // A half takes a literal without being numeric: it has no arithmetic.
    tt.is_numeric(operand) || tt.is_half(operand)
}

/// Whether the type expected of a unary is expected of its operand too: a `-`
/// or `~` over literals takes its type from its context as a bare literal does,
/// so `~0x00FF_FFFF_FFFF_FFFF` is an `i64` where one is expected.
pub(super) fn unary_passes_expected_type(unary: &ast::UnaryExpr) -> bool {
    matches!(unary.op, UnaryOp::Neg | UnaryOp::BitNot) && is_literal_arithmetic(&unary.expr)
}

/// Which of two operands resolves first, so the other can take its type.
pub(super) enum LiteralPairOrder {
    /// Nothing distinguishes the two: resolve both against the carried hint,
    /// which is `None` when the surrounding type says nothing to a literal.
    Together(Option<TypeId>),
    /// Resolve the left first and type the right from it.
    LeftAnchors,
    /// Resolve the right first and type the left from it.
    RightAnchors,
}

impl LiteralPairOrder {
    /// Resolve `left` and `right` in this order. `resolve_one` is the walk's own
    /// — `resolve_expr` in the elaborator, `reify_expr` in reify — so the two
    /// cannot type a pair differently.
    pub(super) fn resolve<T>(
        self,
        left: &Expr,
        right: &Expr,
        mut resolve_one: impl FnMut(&Expr, Option<TypeId>) -> T,
        type_of: impl Fn(&T) -> TypeId,
    ) -> (T, T) {
        match self {
            Self::Together(hint) => {
                let left = resolve_one(left, hint);
                let right = resolve_one(right, hint);
                (left, right)
            }
            Self::LeftAnchors => {
                let left = resolve_one(left, None);
                let right = resolve_one(right, Some(type_of(&left)));
                (left, right)
            }
            Self::RightAnchors => {
                let right = resolve_one(right, None);
                let left = resolve_one(left, Some(type_of(&right)));
                (left, right)
            }
        }
    }
}

/// Order two operands built from numeric literals — the one pair where neither
/// operand can take its type from the other by default.
///
/// A type from outside the operation wins when a literal can be it. Failing
/// that, a byte literal anchors the pair: `b'A'` is `u8`-valued where a decimal
/// literal carries no type of its own, so `b'\n' == 10` and `b'A' + 1 == 66`
/// compare two `u8`s.
pub(super) fn numeric_literal_pair_order(
    tt: &TypeTable,
    left: &Expr,
    right: &Expr,
    context: Option<TypeId>,
) -> LiteralPairOrder {
    let hint = context.filter(|&t| is_number_target(tt, t));
    if hint.is_some() {
        return LiteralPairOrder::Together(hint);
    }
    match (holds_byte_literal(left), holds_byte_literal(right)) {
        (true, false) => LiteralPairOrder::LeftAnchors,
        (false, true) => LiteralPairOrder::RightAnchors,
        _ => LiteralPairOrder::Together(None),
    }
}

/// Order the endpoints of `range`. `element`, the numeric element the context
/// expects, types both endpoints: `0..<(1 << 40)` at `RangeExclusive<u64>`.
/// Without it a literal endpoint takes its type from the other one, and two
/// literals take `u8` from a byte endpoint, as `0..=b'z'` does.
pub(super) fn range_endpoint_order(
    range: &ast::RangeExpr,
    element: Option<TypeId>,
) -> LiteralPairOrder {
    if element.is_some() {
        return LiteralPairOrder::Together(element);
    }
    let (start, end) = (&range.start, &range.end);
    match (is_literal_arithmetic(start), is_literal_arithmetic(end)) {
        (true, true) => {
            let has_byte = holds_byte_literal(start) || holds_byte_literal(end);
            LiteralPairOrder::Together(has_byte.then_some(TypeTable::U8))
        }
        (true, false) => LiteralPairOrder::RightAnchors,
        _ => LiteralPairOrder::LeftAnchors,
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Coerce a numeric literal (or negated numeric literal) to the
    /// expected integer / float / i128 / u128 type, or to `NumberLiteral`, its
    /// own. On success records the coercion *and* the resolved expression
    /// types at every visited AST id (the outer literal, plus the inner
    /// literal for the
    /// `-NUM` shape) so callers that bypass [`Self::resolve_expr`]
    /// (e.g. [`Self::recoerce_literal_args`] after post-inference
    /// type-arg substitution, or [`Self::try_coerce`]) still leave a
    /// complete annotation trail for the future `reify` pass.
    pub(super) fn try_coerce_numeric_literal(
        &mut self,
        expr: &Expr,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let literal = classify_numeric_literal(expr)?;
        let coerced = self.try_coerce_numeric_literal_inner(literal, target_type)?;
        self.record_coercion(expr.id(), CoercionKind::NumericLiteral, target_type);
        self.record_expression_type(expr.id(), target_type);
        // `-NUM` consumes both the outer Unary node and the inner Literal
        // node directly (no recursive resolve_expr fires on the inner),
        // so record the inner literal's resolved type explicitly. Both
        // tokens render the same coerced numeric type to LSP hover.
        if let Expr::Unary(unary) = expr
            && let Expr::Literal(inner_lit) = &unary.expr
        {
            self.record_expression_type(inner_lit.id, target_type);
        }
        Some(coerced)
    }

    fn try_coerce_numeric_literal_inner(
        &self,
        literal: NumericLiteral<'_>,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let NumericLiteral { kind, lit, neg } = literal;
        // The same set of targets the three dispatches below cover, named once
        // so the ordering walks can ask the question without running this.
        if !is_numeric_literal_target(&self.tysys.type_table.borrow(), target_type) {
            return None;
        }
        // It holds the text, so no value is out of its range.
        if (self.tysys.type_table.borrow()).is_number_literal(target_type) {
            return Some(target_type);
        }
        // A range or parse complaint about a negated literal points at the `-`
        // too; only the raw parse failure stays on the literal alone.
        let whole_span = neg.map_or(lit.span, |unary| unary.span);
        let sign = if neg.is_some() { "-" } else { "" };

        // A byte literal reaches every target an integer literal does, by its
        // decimal spelling: `b'A'` is `65` in `u8`, `f64` and `i128` alike.
        let byte_repr;
        let repr = match kind {
            NumericLiteralKind::Byte(raw) => {
                assert!(neg.is_none(), "there is no negated byte literal");
                // The lexer reported a byte literal that denotes no byte.
                let Ok(byte) = unescape_byte(raw) else {
                    return Some(target_type);
                };
                byte_repr = byte.to_string();
                byte_repr.as_str()
            }
            NumericLiteralKind::Number(repr) => repr,
        };

        // `i128` / `u128` are structs, so `is_integer` does not answer for them.
        let wide = self.tysys.type_table.borrow().wide_int_item(target_type);
        let is_integer = self.tysys.type_table.borrow().is_integer(target_type);
        if (is_integer || wide.is_some()) && has_decimal_point(repr) {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: format!(
                    "cannot use float literal '{sign}{repr}' as integer (has a decimal point)"
                ),
                span: whole_span,
            });
            return Some(target_type);
        }

        if is_integer {
            return Some(match util::parse_u128_literal(repr) {
                Ok(value) => {
                    let tt = self.tysys.type_table.borrow();
                    let err_msg =
                        util::int_literal_range_error(value, neg.is_some(), repr, target_type, &tt);
                    drop(tt);
                    if let Some(err_msg) = err_msg {
                        let _ = self.emit(TypeError::InvalidLiteral {
                            message: err_msg,
                            span: whole_span,
                        });
                    }
                    target_type
                }
                Err(message) => {
                    let _ = self.emit(TypeError::InvalidLiteral {
                        message,
                        span: lit.span,
                    });
                    target_type
                }
            });
        }

        let format = self
            .tysys
            .type_table
            .borrow()
            .primitive_head(target_type)
            .and_then(FloatFormat::of);
        if let Some(format) = format {
            if let Err(error) = float_literal_bits(repr, format) {
                let _ = self.emit(TypeError::InvalidLiteral {
                    message: error.message(&format!("{sign}{repr}")),
                    span: whole_span,
                });
            }
            return Some(target_type);
        }

        let item = wide.expect("the literal-target gate admits no struct but `i128` / `u128`");
        let in_range = match (item, neg.is_some()) {
            (CompilerItem::U128, true) => util::parse_u128_literal(repr) == Ok(0),
            (CompilerItem::U128, false) => util::parse_u128_literal(repr).is_ok(),
            (_, true) => util::parse_i128_literal(&format!("-{repr}")).is_ok(),
            (_, false) => util::parse_i128_literal(repr).is_ok(),
        };
        if !in_range {
            let name = item.attr_name();
            let _ = self.emit(TypeError::InvalidLiteral {
                message: format!("literal out of range for `{name}`: {sign}{repr}"),
                span: whole_span,
            });
        }
        Some(target_type)
    }

    /// Re-coerce the arguments that answered last (see [`answers_last`]) to the
    /// inferred parameter types, which they were resolved before, and a
    /// composite literal to the newtype a parameter became once the base it
    /// built was retyped (`spec-types`, "Method Signature Substitution").
    /// `expected_param_types` must already carry the inferred type arguments.
    pub(super) fn recoerce_literal_args(
        &mut self,
        raw_args: &[Expr],
        args: &mut [TypeId],
        expected_param_types: &[TypeId],
    ) {
        for (i, arg) in args.iter_mut().enumerate() {
            let Some(raw) = raw_args.get(i) else {
                continue;
            };
            let Some(&expected) = expected_param_types.get(i) else {
                continue;
            };
            if *arg == expected {
                continue;
            }
            if let Some(coerced) = self.recoerce_composite_newtype(raw, *arg, expected) {
                *arg = coerced;
                continue;
            }
            if !answers_last(Some(raw)) {
                continue;
            }
            // Each records `expression_types` for the literal, overwriting the
            // pre-inference type the original `resolve_expr` wrote.
            let coerced = if is_numeric_literal_expr(raw) {
                if !is_numeric_literal_target(&self.tysys.type_table.borrow(), expected) {
                    continue;
                }
                self.try_coerce_numeric_literal(raw, expected)
            } else {
                self.try_coerce_null(raw, expected)
            };
            if let Some(coerced) = coerced {
                *arg = coerced;
            }
        }
    }

    /// `null` at an `Option<T>`, or at a newtype over one, is that type.
    fn try_coerce_null(&mut self, expr: &Expr, target_type: TypeId) -> Option<TypeId> {
        let null_at_option = TypeSystem::is_null_literal(expr) && {
            let tt = self.tysys.type_table.borrow();
            tt.as_option(tt.representation_head(target_type)).is_some()
        };
        if !null_at_option {
            return None;
        }
        self.record_coercion(expr.id(), CoercionKind::NullToOption, target_type);
        self.record_expression_type(expr.id(), target_type);
        Some(target_type)
    }

    /// Defer `expr` where it is a numeric literal meeting one of the open
    /// variables [`PendingLiterals`] collects for, answering that variable as
    /// its type until [`Self::settle_pending_literals`].
    pub(super) fn defer_literal_at_var(&mut self, expr: &Expr, expected: TypeId) -> Option<TypeId> {
        if self.annotate_ctx.pending_literals.is_empty() || !is_literal_arithmetic(expr) {
            return None;
        }
        let var = self.apply_infer_holes(expected);
        self.pending_owner_of(var)?
            .literals
            .push((expr.clone(), var));
        Some(var)
    }

    /// The collection whose call owns `var`, innermost first, where `var` is
    /// a variable still open.
    fn pending_owner_of(&mut self, var: TypeId) -> Option<&mut PendingLiterals> {
        let owner = self.pending_owner_index(var)?;
        Some(&mut self.annotate_ctx.pending_literals[owner])
    }

    /// [`Self::pending_owner_of`], as its place on the stack.
    pub(super) fn pending_owner_index(&self, var: TypeId) -> Option<usize> {
        // A slot instantiation declined, a pack, stays in `own_vars` rigid.
        if !self.tysys.type_table.borrow().is_infer_var(var) {
            return None;
        }
        self.annotate_ctx
            .pending_literals
            .iter()
            .rposition(|pending| pending.own_vars.contains(&var))
    }

    /// Where `ret` expects the enclosing call's bare open variable, chain that
    /// one to the declared return: in `same(wrap(1), x)` it names `wrap`'s
    /// `U`, so the enclosing call takes the literal over.
    pub(super) fn chain_expected_return(
        &mut self,
        own_vars: &[TypeId],
        ret: Option<ExpectedReturn>,
    ) {
        let Some(ret) = ret else {
            return;
        };
        self.chain_open_expected(ret, |tt, declared| {
            !tt.is_infer_var(declared)
                && tt
                    .infer_vars_in(declared)
                    .iter()
                    .any(|v| own_vars.contains(v))
        });
    }

    /// Where `ret` expects a pending call's bare open variable of a declared
    /// type `names` accepts, chain the variable to that type.
    fn chain_open_expected(
        &mut self,
        ret: ExpectedReturn,
        names: impl FnOnce(&TypeTable, TypeId) -> bool,
    ) {
        let expected = self.apply_infer_holes(ret.expected);
        let declared = self.apply_infer_holes(ret.declared);
        if self.is_open_pending_var(expected) && names(&self.tysys.type_table.borrow(), declared) {
            self.equate(expected, declared);
        }
    }

    /// Chain each variable a literal of `pending` waits on
    /// that `ret` answers with a type naming only an enclosing call's open
    /// variables. In `unbox(wrap(1), x)` the literal is then pending at
    /// `unbox`'s `T`, which `x` answers, rather than taking its default before
    /// `x` is reached. A variable nothing waits on keeps its own answers: a
    /// declared default answers `collect`'s `C` in `ident(it.collect())`.
    fn chain_waiting_to_enclosing(
        &mut self,
        pending: &PendingLiterals,
        ret: Option<ExpectedReturn>,
    ) {
        let Some(ret) = ret else {
            return;
        };
        let applied: Vec<TypeId> = pending
            .literals
            .iter()
            .map(|(_, var)| self.apply_infer_holes(*var))
            .collect();
        let waited: Vec<TypeId> = {
            let tt = self.tysys.type_table.borrow();
            applied
                .into_iter()
                .flat_map(|ty| tt.infer_vars_in(ty))
                .collect()
        };
        for (var, answer) in self.unify_expected_return(ret) {
            if waited.contains(&var) && self.awaits_pending_call(answer) {
                self.equate(var, answer);
            }
        }
        // The other direction: in `same(any(wrap(1)), x)` the enclosing `T`
        // is expected of `any`'s result `Box<U>`, which unifying the declared
        // side against it cannot bind.
        self.chain_open_expected(ret, |tt, declared| {
            tt.infer_vars_in(declared)
                .iter()
                .any(|var| waited.contains(var))
        });
    }

    /// Where `expected` is an open variable a pending call owns, answer it with
    /// the shape `build` makes of `arity` fresh variables that call owns too,
    /// and hand those back. The operands of `&e` or `[a, b]` then meet
    /// variables their literals wait at, as a call's arguments do.
    pub(super) fn open_shape_at_pending_var(
        &mut self,
        expected: Option<TypeId>,
        arity: usize,
        build: impl FnOnce(&mut TypeTable, Vec<TypeId>) -> TypeId,
    ) -> Option<Vec<TypeId>> {
        let var = self.apply_infer_holes(expected?);
        let owner = self.pending_owner_index(var)?;
        let vars: Vec<TypeId> = (0..arity).map(|_| self.mint_infer_var()).collect();
        self.annotate_ctx.pending_literals[owner]
            .own_vars
            .extend(&vars);
        let shape = build(&mut self.tysys.type_table.borrow_mut(), vars.clone());
        self.equate(var, shape);
        Some(vars)
    }

    /// Whether `ty` names a variable a pending call owns, still open.
    pub(super) fn names_pending_var(&self, ty: TypeId) -> bool {
        self.pending_owner_in([ty]).is_some()
    }

    /// [`Self::pending_owner_index`] of the first open variable one of `types`
    /// names, the solved ones substituted.
    pub(super) fn pending_owner_in(
        &self,
        types: impl IntoIterator<Item = TypeId>,
    ) -> Option<usize> {
        if self.annotate_ctx.pending_literals.is_empty() {
            return None;
        }
        types.into_iter().find_map(|ty| {
            let ty = self.apply_infer_holes(ty);
            let vars = self.tysys.type_table.borrow().infer_vars_in(ty);
            vars.into_iter()
                .find_map(|var| self.pending_owner_index(var))
        })
    }

    /// Whether `ty` is itself a variable a pending call owns, still open.
    pub(super) fn is_open_pending_var(&self, ty: TypeId) -> bool {
        self.pending_owner_index(self.apply_infer_holes(ty))
            .is_some()
    }

    /// What `ret` says of each variable its declared type names, where that is
    /// a type a numeric literal can be: in `let x: u64 = unbox(Box { v: 1 })`
    /// it answers `T` ahead of the literal's default.
    fn literal_hints(&self, ret: Option<ExpectedReturn>) -> IndexMap<TypeId, TypeId> {
        let Some(ret) = ret else {
            return IndexMap::default();
        };
        let mut hints = self.unify_expected_return(ret);
        let tt = self.tysys.type_table.borrow();
        hints.retain(|_, answer| {
            !tt.contains_infer_var(*answer) && is_numeric_literal_target(&tt, *answer)
        });
        hints
    }

    /// What `ret` says of each of `own_vars` its declared type names, as the
    /// substitution [`Elaborator::context_expected`] applies: the
    /// type a call's site expects reaches its arguments first, as a hint.
    pub(super) fn expected_return_hints(
        &self,
        own_vars: &[TypeId],
        ret: Option<ExpectedReturn>,
    ) -> ReturnHints {
        let Some(ret) = ret else {
            return ReturnHints::default();
        };
        let bindings = self.unify_expected_return(ret);
        let tt = self.tysys.type_table.borrow();
        // A pack's variable is no `InferVar`, and an element hint does not
        // reach a pack's literal anyway.
        let vars = infer_var_answers(
            &tt,
            bindings
                .into_iter()
                .filter(|&(var, answer)| own_vars.contains(&var) && !tt.contains_infer_var(answer)),
        );
        ReturnHints {
            vars,
            reach_closures: self.annotate_ctx.question_mark_operand.is_none(),
        }
    }

    /// The type `arg` is checked against where it takes its type from context:
    /// `expected` with `hints` substituted, so `[]` for a `T` the site expects
    /// to be `List<i32>` is a `List<i32>`, not the empty tuple, and a closure's
    /// `?` converts into the error type the site expects, unless the site is a
    /// `?`'s operand. Any other argument
    /// is checked against `expected` alone, so its own type still decides what
    /// the hint only suggests.
    pub(super) fn context_expected(
        &self,
        arg: &Expr,
        expected: TypeId,
        hints: &ReturnHints,
    ) -> TypeId {
        let takes_context = match arg {
            Expr::TupleLiteral(_) => true,
            Expr::Closure(_) => hints.reach_closures,
            Expr::StructLiteral(lit) => lit.path.is_none(),
            _ => false,
        };
        if !takes_context || hints.vars.is_empty() {
            return expected;
        }
        self.tysys
            .type_table
            .borrow_mut()
            .substitute_infer_vars(expected, &hints.vars)
    }

    fn unify_expected_return(&self, ret: ExpectedReturn) -> IndexMap<TypeId, TypeId> {
        let declared = self.apply_infer_holes(ret.declared);
        let expected = self.apply_infer_holes(ret.expected);
        let mut bindings = IndexMap::default();
        unify(&self.tysys.type_table, declared, expected, &mut bindings);
        bindings
    }

    /// Whether the innermost enclosing collection takes over the open `var`
    /// a call's arguments left unanswered: the call is a projection's
    /// receiver, or an answer of one of its variables names `var`.
    fn enclosing_takes_over(&self, var: TypeId) -> bool {
        let Some(enclosing) = self.annotate_ctx.pending_literals.last() else {
            return false;
        };
        enclosing.awaits_receiver
            || enclosing
                .own_vars
                .iter()
                .any(|&own| self.holds_class_of(own, var))
    }

    /// Resolve the `receiver` of a field access, method call or subscript, then `project`
    /// from its type. Where the receiver is a generic call or constructor, or
    /// a projection of one, the literals it leaves open wait for the
    /// projection's type to meet `expected`: in `same(wrap(1).v, x)` the
    /// literal takes `x`'s type. They are answered first instead where
    /// `waits` says the projection cannot be read before the receiver's type
    /// is settled; it may answer some of them itself.
    pub(super) fn resolve_projection(
        &mut self,
        receiver: &Expr,
        ctx: &mut FunctionContext,
        expected: Option<TypeId>,
        waits: impl FnOnce(&mut Self, TypeId, &mut FunctionContext) -> bool,
        project: impl FnOnce(&mut Self, TypeId, &mut FunctionContext) -> TypeId,
    ) -> TypeId {
        if !matches!(
            receiver,
            Expr::Call(_)
                | Expr::FieldAccess(_)
                | Expr::Index(_)
                | Expr::MethodCall(_)
                | Expr::StructLiteral(_)
        ) {
            let receiver_type = self.resolve_expr(
                receiver,
                &mut ctx.lending(receiver, LendTaken::Receiver),
                None,
            );
            return project(self, receiver_type, ctx);
        }
        let collection = PendingLiterals::of_projection();
        let (projected, pending) = self.collecting_pending_literals(collection, |this| {
            let mut receiver_type = this.resolve_expr(receiver, ctx, None);
            let receiver_pending = {
                let collection = this
                    .annotate_ctx
                    .pending_literals
                    .last_mut()
                    .expect("the projection's collection is pushed");
                collection.awaits_receiver = false;
                !collection.is_empty()
            };
            if receiver_pending {
                receiver_type = this.apply_infer_holes(receiver_type);
                if !waits(this, receiver_type, ctx) {
                    this.settle_receiver(ctx);
                }
                receiver_type = this.apply_infer_holes(receiver_type);
            }
            project(this, receiver_type, ctx)
        });
        if !pending.is_empty() {
            let ret = expected.map(|expected| ExpectedReturn {
                declared: projected,
                expected,
            });
            self.chain_expected_return(&pending.own_vars, ret);
            self.settle_pending_literals(pending, &[], None, ret, ctx);
        }
        self.apply_infer_holes(projected)
    }

    /// Resolve the fields of a literal of the generic struct `def` over the
    /// variables of `inst`, as a call's arguments are: a numeric literal in
    /// them waits, and [`Self::infer_struct_type_args`] answers it last.
    pub(super) fn resolve_open_struct_fields<R>(
        &mut self,
        def: DefId,
        inst: Instantiated,
        expected: Option<TypeId>,
        resolve: impl FnOnce(&mut Self) -> R,
    ) -> (R, OpenStructLiteral) {
        let declared = self
            .tysys
            .type_table
            .borrow_mut()
            .make_generic_instance(def, inst.vars.clone());
        let ret = expected.map(|expected| ExpectedReturn { declared, expected });
        // A `_` the turbofish or the annotation wrote is this literal's to
        // settle, as an omitted argument is.
        let written = [Some(declared), expected]
            .into_iter()
            .flatten()
            .flat_map(|ty| self.written_holes_in(ty));
        let own_vars: Vec<TypeId> = inst.vars.iter().copied().chain(written).collect();
        self.chain_expected_return(&own_vars, ret);
        let (resolved, pending) =
            self.collecting_pending_literals(PendingLiterals::of_call(&own_vars), resolve);
        (resolved, OpenStructLiteral { inst, pending, ret })
    }

    /// Answer now the literals the projection's receiver holds.
    fn settle_receiver(&mut self, ctx: &mut FunctionContext) {
        let collection = self
            .annotate_ctx
            .pending_literals
            .last_mut()
            .expect("the projection's collection is pushed");
        let pending = std::mem::replace(collection, PendingLiterals::of_call(&[]));
        self.settle_pending_literals(pending, &[], None, None, ctx);
    }

    /// [`Scope::awaits_pending_call`] on `ty` with the solved variables
    /// substituted.
    pub(super) fn awaits_pending_call(&self, ty: TypeId) -> bool {
        if self.annotate_ctx.pending_literals.is_empty() {
            return false;
        }
        let ty = self.apply_infer_holes(ty);
        self.annotate_ctx
            .awaits_pending_call(&self.tysys.type_table.borrow(), ty)
    }

    /// The class the literals waiting at the variable `var` take together, or
    /// `None` where none waits there.
    pub(super) fn waiting_literals_class(&self, var: TypeId) -> Option<ArgClass> {
        let waiting: Vec<Expr> = self
            .annotate_ctx
            .pending_literals
            .iter()
            .flat_map(|pending| &pending.literals)
            .filter(|&&(_, at)| self.apply_infer_holes(at) == var)
            .map(|(expr, _)| expr.clone())
            .collect();
        (!waiting.is_empty()).then(|| literals_class(&waiting))
    }

    /// Resolve each literal `pending` deferred against what its variable was
    /// answered with, answering the variables nothing answered with what `ret`
    /// says of them, else with their literals' default, first. A literal whose
    /// variable is chained to an enclosing call's is handed to that call's
    /// collection instead. Answers each literal's type by its id.
    ///
    /// A variable only literals standing as `args` met stays theirs to answer
    /// as they did before any deferral: the call's own inference weighs its
    /// expected return type against them afterwards, and re-coerces them
    /// (`recoerce_literal_args`).
    ///
    /// A literal the answer cannot type is reported by the argument check when
    /// it is one of `args`, and here when it is nested inside one, since the
    /// value holding it took the answer as its own.
    pub(super) fn settle_pending_literals(
        &mut self,
        pending: PendingLiterals,
        args: &[Expr],
        inst: Option<&Instantiated>,
        ret: Option<ExpectedReturn>,
        ctx: &mut FunctionContext,
    ) -> IndexMap<AstId, TypeId> {
        self.chain_waiting_to_enclosing(&pending, ret);
        let mut by_var: IndexMap<TypeId, Vec<Expr>> = IndexMap::default();
        for (expr, var) in pending.literals {
            let var = self.apply_infer_holes(var);
            // Chained to an enclosing call's variable: that call answers it.
            if let Some(owner) = self.pending_owner_of(var) {
                owner.literals.push((expr, var));
                continue;
            }
            by_var.entry(var).or_default().push(expr);
        }
        // A variable an associated-type equality answers takes a literal only
        // where its owner's projection leaves it open.
        by_var.sort_by_key(|&var, _| self.projection_answers(var));
        let hints = self.literal_hints(ret);
        self.infer_holes.defaulting_literals = by_var
            .iter()
            .map(|(&var, literals)| (self.apply_infer_holes(var), literals_class(literals)))
            .collect();
        self.run_obligations();
        if let Some(inst) = inst {
            self.settle_slot_bounds_by_sole_impl(inst);
        }
        self.infer_holes.defaulting_literals.clear();
        let is_arg = |expr: &Expr| args.iter().any(|arg| arg.id() == expr.id());
        let mut settled = IndexMap::default();
        for (var, literals) in by_var {
            // Settling an earlier variable can answer this one, through the
            // projection of an associated-type equality naming it.
            let var = self.apply_infer_holes(var);
            let default = shared_literal_default(&literals);
            let open = self.tysys.type_table.borrow().is_infer_var(var);
            let hint = hints.get(&var).copied();
            if open && hint.is_none() && self.enclosing_takes_over(var) {
                let enclosing = self
                    .annotate_ctx
                    .pending_literals
                    .last_mut()
                    .expect("an enclosing collection takes over");
                enclosing.own_vars.push(var);
                enclosing
                    .literals
                    .extend(literals.into_iter().map(|expr| (expr, var)));
                continue;
            }
            // An operation's operands take one type only once it is known, so
            // it cannot wait for the call's own inference as a literal can.
            let yields_to_return = open
                && hint.is_none()
                && literals
                    .iter()
                    .all(|expr| is_arg(expr) && is_numeric_literal_expr(expr));
            let mut answer = var;
            if open && !yields_to_return {
                answer = hint.unwrap_or(default);
                self.equate(var, answer);
            }
            for expr in &literals {
                let ty = self.resolve_expr(expr, ctx, Some(answer));
                // A variable answered with `error` was reported already.
                let mismatched = ty != answer && answer != TypeTable::ERROR;
                if !yields_to_return && mismatched && !is_arg(expr) {
                    let _ = self.emit(self.tysys.mismatch(answer, ty, expr.span()));
                }
                settled.insert(expr.id(), ty);
            }
            if yields_to_return {
                self.equate(var, default);
            }
        }
        for operator in pending.operators {
            if let Some(operator) = self.defer_operator(operator) {
                self.dispatch_deferred_operator(operator);
            }
        }
        settled
    }

    /// Hand `operator` to the pending call owning a variable one of its
    /// operands names, or back where none does.
    pub(super) fn defer_operator(
        &mut self,
        operator: DeferredOperator,
    ) -> Option<DeferredOperator> {
        let Some(owner) = self.pending_owner_in(operator.operands()) else {
            return Some(operator);
        };
        self.annotate_ctx.pending_literals[owner]
            .operators
            .push(operator);
        None
    }

    /// Dispatch `operator` again at the types its operands were answered with.
    fn dispatch_deferred_operator(&mut self, operator: DeferredOperator) {
        match operator {
            DeferredOperator::Unary {
                op,
                operand,
                span,
                id,
            } => {
                let operand = self.apply_infer_holes(operand);
                self.dispatch_unary_operator(op, operand, span, id);
            }
            DeferredOperator::Binary {
                left,
                op,
                right,
                right_span,
                span,
                id,
            } => {
                let left = self.apply_infer_holes(left);
                let right = self.apply_infer_holes(right);
                self.resolve_binary_op(left, op, right, right_span, span, Some(id));
            }
        }
    }

    /// Try to coerce an expression to the expected type — numeric literals,
    /// null, string newtypes, tuple-to-array — or `None` when none applies. Each
    /// success records its [`super::sem::types::CoercionKind`] keyed by
    /// `expr.id()`, from inside the shared `try_coerce_*` helpers where one
    /// exists, so reify can replay the adaptation without re-checking.
    pub(super) fn try_coerce(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        // Numeric literal coercion (int, float, i128/u128) — sub-helper
        // records `NumericLiteral` and `expression_types` for the visited
        // AST id (and the inner `-NUM` literal id, when applicable).
        if let Some(coerced) = self.try_coerce_numeric_literal(expr, target_type) {
            return Some(coerced);
        }

        if let Some(coerced) = self.try_coerce_null(expr, target_type) {
            return Some(coerced);
        }

        // A string, template, `bool` or `char` literal → a newtype over its type.
        let literal_type = match expr {
            Expr::Literal(lit) => match &lit.value {
                Literal::String(..) => Some(self.get_string_struct_type()),
                Literal::Bool(_) => Some(TypeTable::BOOL),
                Literal::Char(_) => Some(TypeTable::CHAR),
                _ => None,
            },
            Expr::TemplateString(_) => Some(self.get_string_struct_type()),
            _ => None,
        };
        if let Some(literal_type) = literal_type {
            let is_literal_newtype = {
                let tt = self.tysys.type_table.borrow();
                let base_id = tt.representation_head(target_type);
                tt.share_common_base(base_id, literal_type) && target_type != base_id
            };
            if is_literal_newtype {
                // Walk the inner literal / template for fact recording.
                self.resolve_expr(expr, ctx, None);
                self.record_coercion(expr.id(), CoercionKind::LiteralNewtype, target_type);
                // The inner resolve_expr wrote expression_types[expr.id]
                // with the literal's own type; overwrite with the outer
                // target newtype so reify reads the newtype here.
                self.record_expression_type(expr.id(), target_type);
                return Some(target_type);
            }
        }

        let is_bytes_literal = matches!(
            expr,
            Expr::Literal(lit)
                if matches!(&lit.value, Literal::Bytes(..) | Literal::IncludeBytes(_))
        );
        if is_bytes_literal {
            let (is_byte_list, settles_param) = {
                let tt = self.tysys.type_table.borrow();
                (
                    tt.is_byte_list_representation(target_type),
                    tt.is_list_of_open_element(target_type),
                )
            };
            let bytes_type = if is_byte_list {
                Some(target_type)
            } else if settles_param {
                Some(self.tysys.type_table.borrow_mut().make_list(TypeTable::U8))
            } else {
                None
            };
            if let Some(target_type) = bytes_type {
                self.record_coercion(expr.id(), CoercionKind::BytesNewtype, target_type);
                self.record_expression_type(expr.id(), target_type);
                return Some(target_type);
            }
        }

        // Closure literal → fn-type newtype. Walk the closure against the
        // unwrapped base fn type (so unannotated params are inferred from
        // the expected signature) and retag the recorded expression type.
        if matches!(expr, Expr::Closure(_)) {
            let fn_base = self
                .tysys
                .type_table
                .borrow()
                .newtype_representation(target_type)
                .filter(|&base| {
                    matches!(
                        self.tysys.type_table.borrow().get(base),
                        ResolvedType::Function { .. }
                    )
                });
            if let Some(base_id) = fn_base {
                // Walk the closure for fact recording (param types,
                // captures, body) under the unwrapped fn type.
                self.resolve_expr(expr, ctx, Some(base_id));
                self.record_coercion(expr.id(), CoercionKind::ClosureToFnNewtype, target_type);
                // Same pattern as LiteralNewtype above: overwrite the
                // map's base-fn-type write with the outer newtype.
                self.record_expression_type(expr.id(), target_type);
                return Some(target_type);
            }
        }

        // Sequence literal → a type with a `From<Array<E>>` impl (`List<T>`
        // and user types). The sub-helper records `TupleToSequence` and
        // `expression_types`.
        if let Some(coerced) = self.try_coerce_tuple_to_sequence(expr, ctx, target_type) {
            return Some(coerced);
        }

        if let Some(coerced) = self.try_coerce_composite_newtype(expr, ctx, target_type) {
            return Some(coerced);
        }

        // Key-value literal → a type with a `From<Array<[K, V]>>` impl. The
        // sub-helper records `StructToMap` and `expression_types`.
        if let Some(coerced) = self.try_coerce_struct_to_map(expr, ctx, target_type) {
            return Some(coerced);
        }

        // A key-value literal whose generic target takes no fields and builds
        // from no pair array here: say what is missing where it is written.
        if let Expr::StructLiteral(struct_lit) = expr
            && struct_lit.path.is_none()
            && match self.tysys.type_table.borrow().get(target_type) {
                ResolvedType::Tuple(_) => true,
                ResolvedType::Struct {
                    def: StructDef::Decl(_),
                    type_args,
                }
                | ResolvedType::Variant { type_args, .. } => !type_args.is_empty(),
                _ => false,
            }
            && self.implicit_struct_target(Some(target_type)).is_none()
        {
            self.report_if_not_a_map_target(target_type, expr.span());
        }

        // A scalar literal its own typing cannot reach converts through the
        // target's `From` at the type it has without one (WEP 2026-08-24).
        if let Some(literal_type) = self.scalar_literal_type_of(expr)
            && literal_type != target_type
            && self.record_literal_conversion(expr, literal_type, target_type)
        {
            self.resolve_expr(expr, ctx, Some(literal_type));
            return Some(target_type);
        }

        None
    }

    /// The type a scalar literal has where no target retypes it, or `None` for
    /// an expression that is not one of the scalars `From` converts. A negated
    /// number is one: it is a literal for the conversion as for its typing.
    fn scalar_literal_type_of(&self, expr: &Expr) -> Option<TypeId> {
        let literal = match expr {
            Expr::Literal(lit) => &lit.value,
            Expr::Unary(unary) if unary.op == UnaryOp::Neg => match &unary.expr {
                Expr::Literal(lit) if matches!(lit.value, Literal::Number(_)) => &lit.value,
                _ => return None,
            },
            _ => return None,
        };
        match literal {
            Literal::Number(repr) if defaults_to_float(repr) => Some(TypeTable::F64),
            Literal::Number(_) => Some(TypeTable::I32),
            Literal::String(..) => Some(self.get_string_struct_type()),
            Literal::Byte(_) => Some(TypeTable::U8),
            Literal::Char(_) => Some(TypeTable::CHAR),
            Literal::Bool(_) => Some(TypeTable::BOOL),
            _ => None,
        }
    }

    /// Report an object literal written against a type that builds from no pair
    /// array at all. Asked of the target, so a coercion that declined for
    /// another reason — an ambiguity it has already reported — says nothing
    /// here that would contradict it.
    pub(super) fn report_if_not_a_map_target(&mut self, target_type: TypeId, span: Span) {
        if self.is_key_value_literal_target(target_type) {
            return;
        }
        let type_name = self.tysys.type_table.borrow().name(target_type);
        let _ = self.emit(TypeError::InvalidLiteral {
            message: format!(
                "`{type_name}` implements no `From<Array<[K, V]>>`, so it cannot be built from an \
                 object literal"
            ),
            span,
        });
    }

    /// An unnamed struct literal or a tuple literal against a newtype over a
    /// struct or a tuple, built as that base: literal coercion reaches a
    /// newtype as it reaches its base. A newtype building from pairs itself is
    /// a map, which takes the literal.
    ///
    /// Answers the newtype instantiated from what the literal built, so a
    /// generic one's parameters (`Pair<?T>` from `["a", "b"]`) are settled by
    /// the call or binding it is checked against.
    pub(super) fn try_coerce_composite_newtype(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let base = self
            .tysys
            .type_table
            .borrow()
            .newtype_representation(target_type)?;
        let takes_base = match expr {
            Expr::StructLiteral(struct_lit) => {
                struct_lit.path.is_none()
                    && self.implicit_struct_target(Some(base)).is_some()
                    && !self.is_key_value_literal_target(target_type)
            }
            Expr::TupleLiteral(_) => self.tysys.type_table.borrow().as_tuple(base).is_some(),
            _ => false,
        };
        if !takes_base {
            return None;
        }
        // The base only steers the elements, so a literal that cannot be one
        // (an arity or an element that does not fit) is checked here.
        let built = self.resolve_expr(expr, ctx, Some(base));
        if check_assignable(built, base, &self.tysys.type_table.borrow())
            == TypeCheckResult::Incompatible
        {
            let _ = self.emit(self.tysys.mismatch(target_type, built, expr.span()));
        }
        let coerced = self.instantiate_from_base(target_type, base, built);
        self.record_coercion(expr.id(), CoercionKind::CompositeNewtype, coerced);
        self.record_expression_type(expr.id(), coerced);
        Some(coerced)
    }

    /// [`Self::try_coerce_composite_newtype`] on a literal already built, as
    /// `built`, before `target_type` was known to be a newtype over what it
    /// built.
    fn recoerce_composite_newtype(
        &mut self,
        expr: &Expr,
        built: TypeId,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let base = self
            .tysys
            .type_table
            .borrow()
            .newtype_representation(target_type)?;
        let composite = match expr {
            Expr::StructLiteral(struct_lit) => struct_lit.path.is_none(),
            Expr::TupleLiteral(_) => true,
            _ => false,
        };
        // Built as the parameter read before it was retyped, which may be a
        // link of the target's own chain.
        let built = self.apply_infer_holes(built);
        let built = self.tysys.type_table.borrow().representation_head(built);
        if !composite
            || check_assignable(built, base, &self.tysys.type_table.borrow())
                == TypeCheckResult::Incompatible
        {
            return None;
        }
        self.record_coercion(expr.id(), CoercionKind::CompositeNewtype, target_type);
        self.record_expression_type(expr.id(), target_type);
        Some(target_type)
    }

    /// `newtype` with the inference variables its `base` names answered by
    /// `built`, the value that base was checked against.
    fn instantiate_from_base(&self, newtype: TypeId, base: TypeId, built: TypeId) -> TypeId {
        let mut bindings = IndexMap::default();
        unify(&self.tysys.type_table, base, built, &mut bindings);
        let answers = infer_var_answers(&self.tysys.type_table.borrow(), bindings);
        self.tysys
            .type_table
            .borrow_mut()
            .substitute_infer_vars(newtype, &answers)
    }

    /// Coerce an anonymous struct literal into a type implementing
    /// `From<Array<[K, V]>>`, recording the choice wherever it is decided.
    pub(super) fn try_coerce_struct_to_map(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let coerced = self.try_coerce_struct_to_map_inner(expr, ctx, target_type)?;
        self.record_coercion(expr.id(), CoercionKind::StructToMap, target_type);
        self.record_expression_type(expr.id(), target_type);
        Some(coerced)
    }

    fn try_coerce_struct_to_map_inner(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let Expr::StructLiteral(struct_lit) = expr else {
            return None;
        };
        if struct_lit.path.is_some() {
            return None;
        }

        let span = expr.span();
        let (from_info, output_type, needs_newtype_cast) =
            self.find_literal_from_array(target_type, true, span)?;
        let (key_type, value_type) = {
            let tt = self.tysys.type_table.borrow();
            let pair = tt.as_tuple(from_info.element_type).expect(
                "find_from_array_impls with want_pair answers only with a two-element tuple",
            );
            (pair[0], pair[1])
        };

        // Every key a literal can write is a field name, so the impl's key type
        // must accept a `String`. Refusing here is what keeps a `From<Array<[K,
        // V]>>` with another `K` from reaching WIR build as a type mismatch;
        // computed keys are what would give such a `K` a literal to be written
        // from.
        let string_type = self
            .tysys
            .type_table
            .borrow_mut()
            .make_compiler_struct(CompilerItem::String);
        let key_incompatible = matches!(
            check_assignable(string_type, key_type, &self.tysys.type_table.borrow(),),
            TypeCheckResult::Incompatible
        );
        if key_incompatible {
            let (type_name, key_name) = {
                let tt = self.tysys.type_table.borrow();
                (tt.name(target_type), tt.name(key_type))
            };
            let _ = self.emit(TypeError::InvalidLiteral {
                message: format!(
                    "`{type_name}` builds from keys of type `{key_name}`; an object literal \
                     writes `String` keys"
                ),
                span,
            });
            // Recover as the target type: the literal named a real impl, so a
            // second "not constructible" report would describe the same fault.
            return Some(target_type);
        }
        self.equate(string_type, key_type);

        let spread = if struct_lit.spreads.is_empty() {
            None
        } else {
            let found = self.literal_spread_call(output_type);
            if found.is_none() {
                let type_name = self.tysys.type_table.borrow().name(target_type);
                let _ = self.emit(TypeError::MissingTraitImpl {
                    type_name,
                    trait_name: "LiteralSpread".to_string(),
                    span,
                });
            }
            found
        };

        let call = self.literal_from_call(&from_info, output_type);
        self.sem.types.key_value_coercions.insert(
            expr.id(),
            KeyValueCoercionFacts {
                value_type,
                pair_type: from_info.element_type,
                newtype_cast_to: needs_newtype_cast.then_some(target_type),
                call,
                spread,
            },
        );

        // Members in source order, so each subexpression is walked exactly
        // where it is written — and, for a spread, in the same order reify's
        // fold walks them, so the `$acc` reserved below lands on the index
        // reify will allocate for it.
        let has_spread = !struct_lit.spreads.is_empty();
        let mut spread_scope;
        let ctx: &mut FunctionContext = if has_spread {
            spread_scope = ctx.enter_scope();
            &mut spread_scope
        } else {
            ctx
        };
        let mut value_type = value_type;
        for member in struct_lit.members() {
            match member {
                LiteralMember::Spread(_, spread) => {
                    self.resolve_expr(&spread.expr, ctx, Some(output_type));
                }
                LiteralMember::Field(_, field) => {
                    let value = self.resolve_expr(&field.value, ctx, Some(value_type));
                    // Route through the shared check rather than comparing ids:
                    // an undecided value type — a callee's slot the call site
                    // instantiated — defers to its solver instead of rejecting
                    // every value.
                    let incompatible = matches!(
                        self.assignable(value, value_type, field.value.span()),
                        TypeCheckResult::Incompatible
                    );
                    if incompatible {
                        self.convert_literal_element(&field.value, value, value_type);
                    } else {
                        value_type = self.apply_infer_holes(value_type);
                        self.record_widening(field.value.id(), value, value_type);
                    }
                }
            }
        }
        if has_spread {
            ctx.add_local("$acc".to_string(), output_type, true, None);
        }

        Some(target_type)
    }

    /// Coerce a sequence literal `[e0, e1, …]` into a type implementing
    /// `From<Array<E>>`, built-in `List<T>` included. A leading `&` /
    /// `&mut` is looked through: `&mut [...] as List<T>` parses as
    /// `(&mut [...]) as List<T>`, but means `&mut` of a `List<T>` built at the
    /// call site — lowering the inner literal as a tuple fails validation.
    pub(super) fn try_coerce_tuple_to_sequence(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let coerced = self.try_coerce_tuple_to_sequence_inner(expr, ctx, target_type)?;
        self.record_coercion(expr.id(), CoercionKind::TupleToSequence, target_type);
        self.record_expression_type(expr.id(), target_type);
        Some(coerced)
    }

    /// The `From<Array<E>>` a literal targeting `target_type` coerces through,
    /// with what `from` returns and whether the target is a newtype the result
    /// is cast back to. `want_pair` selects the literal's form; see
    /// [`Self::find_from_array_impls`].
    ///
    /// Several admitted impls are an ambiguity the site reports here: only the
    /// literal knows which form it was written in, and `T::from(…)` spelled out
    /// resolves it by ordinary overload resolution.
    fn find_literal_from_array(
        &mut self,
        target_type: TypeId,
        want_pair: bool,
        span: Span,
    ) -> Option<(FromArrayInfo, TypeId, bool)> {
        let resolve = |elaborator: &mut Self, ty: TypeId| {
            if !elaborator.tysys.is_literal_target(ty) {
                return None;
            }
            match elaborator.find_from_array_impls(ty, want_pair).as_slice() {
                [only] => Some(Ok(only.clone())),
                [] => None,
                several => Some(Err(several.len())),
            }
        };
        let (found, link) = self.first_link_taking(target_type, resolve)?;
        match found {
            Ok(info) => Some((info, link, link != target_type)),
            Err(count) => {
                let type_name = self.tysys.type_table.borrow().name(target_type);
                let _ = self.emit(TypeError::AmbiguousLiteralConversion {
                    type_name,
                    count,
                    span,
                });
                None
            }
        }
    }

    /// What `takes` answers at the first link of `target`'s newtype chain it
    /// answers for, with that link. A literal reaches a newtype through the
    /// first link that takes it, and is cast back.
    fn first_link_taking<T>(
        &mut self,
        target: TypeId,
        mut takes: impl FnMut(&mut Self, TypeId) -> Option<T>,
    ) -> Option<(T, TypeId)> {
        let mut link = target;
        loop {
            if let Some(found) = takes(self, link) {
                return Some((found, link));
            }
            link = self.tysys.type_table.borrow().get_newtype_base(link)?;
        }
    }

    /// Record the `From` a literal element converts through to reach its
    /// slot's type, reporting why where none applies (WEP 2026-08-24).
    ///
    /// Implicit conversion is confined to a literal position: only an element
    /// the source wrote as a literal is offered one, so `[1, "x"] as
    /// List<Value>` compiles while `[a, b]` still asks for `Value::from(a)`.
    fn convert_literal_element(&mut self, element: &Expr, found_type: TypeId, slot_type: TypeId) {
        if self.record_literal_conversion(element, found_type, slot_type) {
            return;
        }
        let (slot, found, slot_written) = {
            let tt = self.tysys.type_table.borrow();
            let (slot, found) = tt.names_for_mismatch(slot_type, found_type);
            (slot, found, tt.name(slot_type))
        };
        // `null`'s own type is what a target converts from to accept it, and
        // `Option<!>` reads badly in the message that says none was found.
        if TypeSystem::is_null_literal(element) {
            let _ = self.emit(TypeError::InvalidLiteral {
                message: format!(
                    "`null` names no value of `{slot}`; an `Option` or a newtype over one \
                     accepts it, and any other type by implementing `From<Option<!>>`"
                ),
                span: element.span(),
            });
            return;
        }
        let reason = if is_literal_expr(element) {
            format!("`{slot}` has no `From<{found}>`")
        } else {
            "only a literal converts implicitly".to_string()
        };
        let _ = self.emit(TypeError::InvalidLiteral {
            message: format!(
                "cannot use `{found}` where `{slot}` is expected: {reason}; \
                 write `{slot_written}::from(…)`"
            ),
            span: element.span(),
        });
    }

    /// [`Self::convert_literal_element`]'s lookup half: `true` once a `From`
    /// is recorded for `element`.
    fn record_literal_conversion(
        &mut self,
        element: &Expr,
        found_type: TypeId,
        slot_type: TypeId,
    ) -> bool {
        is_literal_expr(element)
            && self.record_literal_conversion_at(element.id(), found_type, slot_type)
    }

    /// Whether a link of `target`'s newtype chain is a literal target with
    /// `From<literal_type>`: what [`Self::record_literal_conversion_at`]
    /// converts a literal through, asked before any impl is chosen.
    pub(super) fn literal_converts_to(&self, literal_type: TypeId, target: TypeId) -> bool {
        let from = self.tysys.type_table.borrow().from_trait_ref(literal_type);
        let mut link = Some(target);
        while let Some(current) = link {
            if self.tysys.is_literal_target(current)
                && self
                    .tysys
                    .type_implements_trait(&self.annotate_ctx, current, &from)
            {
                return true;
            }
            link = self.tysys.type_table.borrow().get_newtype_base(current);
        }
        false
    }

    /// Record at `id` how a literal of `found_type` reaches `slot_type`: at
    /// the first link of its newtype chain that is `found_type` itself, or
    /// else has a `From<found_type>`, the result cast back. `true` once one is
    /// recorded.
    pub(super) fn record_literal_conversion_at(
        &mut self,
        id: AstId,
        found_type: TypeId,
        slot_type: TypeId,
    ) -> bool {
        let found = self.first_link_taking(slot_type, |elaborator, link| {
            if link == found_type {
                return Some(None);
            }
            if !elaborator.tysys.is_literal_target(link) {
                return None;
            }
            elaborator
                .find_arithmetic_trait_impls(link, CompilerItem::From, None)
                .into_iter()
                .find(|info| info.rhs_type == Some(found_type))
                .map(Some)
        });
        let Some((info, link)) = found else {
            return false;
        };
        let call = info.map(|info| {
            self.literal_from_call(
                &FromArrayInfo {
                    impl_def: Some(info.impl_def),
                    element_type: found_type,
                    array_type: found_type,
                    impl_module_source: info.impl_module_source.clone(),
                    trait_name: info.trait_name,
                },
                link,
            )
        });
        self.sem.types.literal_conversions.insert(
            id,
            LiteralConversion {
                literal_type: found_type,
                target: slot_type,
                call,
            },
        );
        true
    }

    /// Whether `type_id` is a map — a type a `{ k: v, … }` literal builds
    /// through `From<Array<[K, V]>>` — rather than a composable struct.
    pub(super) fn is_key_value_literal_target(&mut self, type_id: TypeId) -> bool {
        self.tysys.is_literal_target(type_id)
            && !self.find_from_array_impls(type_id, true).is_empty()
    }

    /// The `LiteralSpread::spread_literal` a `..base` member calls on
    /// `output_type`, or `None` where the type does not implement the trait.
    fn literal_spread_call(&mut self, output_type: TypeId) -> Option<LiteralCallee> {
        if !self.tysys.is_literal_target(output_type) {
            return None;
        }
        let info =
            self.find_arithmetic_trait_impl(output_type, CompilerItem::LiteralSpread, None)?;
        Some(self.literal_callee(
            Some(info.impl_def),
            info.impl_module_source,
            info.trait_name,
            output_type,
            CompilerItem::LiteralSpread,
        ))
    }

    /// Assemble the `from` call's facts for a resolved `From<Array<E>>`,
    /// already remangled.
    fn literal_from_call(&self, from_info: &FromArrayInfo, output_type: TypeId) -> LiteralFromCall {
        LiteralFromCall {
            from_type: from_info.array_type,
            output_type,
            callee: self.literal_callee(
                from_info.impl_def,
                from_info.impl_module_source.clone(),
                from_info.trait_name.clone(),
                output_type,
                CompilerItem::From,
            ),
        }
    }

    /// Name the method of `item`, the trait a literal calls on `output_type`,
    /// remangled.
    fn literal_callee(
        &self,
        impl_def: Option<DefId>,
        impl_module_source: ModuleSource,
        trait_name: FqTraitName,
        output_type: TypeId,
        item: CompilerItem,
    ) -> LiteralCallee {
        let mut callee = LiteralCallee {
            method_def: impl_def.and_then(|def| self.tysys.answering_item_method(def, item)),
            impl_def,
            impl_module_source,
            trait_name,
            target_base_name: self.tysys.fq_receiver_head(output_type),
            type_arg_ids: self
                .tysys
                .type_table
                .borrow()
                .declared_type_args(output_type)
                .unwrap_or_default(),
            type_arg_names: Vec::new(),
            method: self.tysys.trait_method_name(item),
        };
        callee.remangle(&self.tysys.type_table.borrow());
        callee
    }

    fn try_coerce_tuple_to_sequence_inner(
        &mut self,
        expr: &Expr,
        ctx: &mut FunctionContext,
        target_type: TypeId,
    ) -> Option<TypeId> {
        let tuple_lit = match expr {
            Expr::TupleLiteral(tuple_lit) => tuple_lit,
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::Ref | UnaryOp::MutRef) => {
                if let Expr::TupleLiteral(tuple_lit) = &unary.expr {
                    tuple_lit
                } else {
                    return None;
                }
            }
            _ => return None,
        };

        let span = expr.span();
        let (from_info, output_type, needs_newtype_cast) =
            self.find_literal_from_array(target_type, false, span)?;
        let element_type = from_info.element_type;

        // `[..a, b]` splices one tuple into another and `[..T::method()]`
        // expands a type pack (WEP 2026-03-14); both stay with the tuple the
        // literal already is, and `Array<T>` could not gain either — a fixed
        // array does not grow. Reported after the target is known to be
        // literal-constructible, so a tuple target still takes the tuple path,
        // and before the element walk, which would hand the spread to
        // `resolve_expr`.
        if let Some(spread) = tuple_lit
            .elements
            .iter()
            .find(|element| matches!(element, Expr::Spread(..)))
        {
            let type_name = self.tysys.type_table.borrow().name(target_type);
            let _ = self.emit(TypeError::InvalidLiteral {
                message: format!(
                    "`..base` is a tuple spread; a sequence literal building `{type_name}` \
                     cannot carry one"
                ),
                span: spread.span(),
            });
            return Some(target_type);
        }

        // WEP 2026-08-24: record the resolved `From<Array<E>>` so reify
        // rebuilds the same array literal and `from` call. The names come from
        // `remangle`, the one place that derives them from the types — the
        // sweep calls the same thing once a solved variable changes one.
        //
        // Keyed on the literal's own id, not `expr`'s: a peeled `&mut [...]`
        // reaches reify as the inner `TupleLiteral`, which is where the lookup
        // happens.
        let call = self.literal_from_call(&from_info, output_type);
        self.sem.types.sequence_coercions.insert(
            tuple_lit.id,
            SequenceCoercionFacts {
                element_type,
                newtype_cast_to: needs_newtype_cast.then_some(target_type),
                call,
            },
        );

        // The first element decides an open element type; every element after
        // it is checked against that answer. Reading `element_type` afresh each
        // round is what makes the decision stick — left as the variable, it
        // would defer for every later element and wave through `[1, "abc"]`.
        let mut element_type = element_type;
        for element in &tuple_lit.elements {
            let elem_expr = self.resolve_expr(element, ctx, Some(element_type));
            // Route through the shared check rather than comparing ids: a
            // rigid `T` element type rejects a concrete element (it is the
            // enclosing body's own parameter), while a variable or a pack
            // defers to its solver.
            let incompatible = matches!(
                self.assignable(elem_expr, element_type, element.span()),
                TypeCheckResult::Incompatible
            );
            if incompatible {
                self.convert_literal_element(element, elem_expr, element_type);
            } else {
                element_type = self.apply_infer_holes(element_type);
                self.record_widening(element.id(), elem_expr, element_type);
            }
        }

        // The coercion's surface result — `target_type` when newtype-cast,
        // otherwise what `from` returns. Reify reads the shape it emits from
        // the recorded `SequenceCoercionFacts.newtype_cast_to` / `output_type`.
        let result_type = if needs_newtype_cast {
            target_type
        } else {
            output_type
        };
        Some(result_type)
    }
}

impl TypeSystem {
    /// Whether a literal's target type carries impls under a head: a variant
    /// is a target too, which [`Self::struct_name_for_type`] omits
    /// (`core:value::Value`). A `NumberLiteral` takes a numeric literal as
    /// itself, so its `From<i32>` is for a value alone.
    fn is_literal_target(&self, target_type: TypeId) -> bool {
        let is_number_literal = {
            let tt = self.type_table.borrow();
            tt.get_newtype_base(target_type).is_none() && tt.is_number_literal(target_type)
        };
        !is_number_literal
            && (self.has_struct_head(target_type)
                || matches!(
                    self.type_table.borrow().get(target_type),
                    ResolvedType::Enum { .. } | ResolvedType::Variant { .. }
                ))
    }
}
