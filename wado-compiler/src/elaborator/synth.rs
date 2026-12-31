//! Argument type synthesis — what a call site knows about an argument's type
//! before any candidate signature exists, which overload selection (WEP
//! 2026-07-31) needs and elaboration cannot yet give. The resulting
//! [`ArgClass`] must *contain* the real type, so an inexact premise widens
//! rather than guessing, and synthesis leaves no trace but interning.

use super::sig::AssocConstSig;
use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::compiler_item::CompilerItem;
use crate::hashmap::IndexMap;
use crate::name::FqTypeName;
use crate::tir::{EffectRef, ResolvedType, TypeId, range_item};
use crate::type_table::TypeTable;

use super::Elaborator;
use super::callee::CalleeRef;
use super::coercion::{PendingLiterals, is_primitive_literal_target};
use super::infer::{infer_var_answers, unify};
use super::named_method::{MethodAnswer, MethodAsk};
use super::stmt::collect_ast_pattern_binding_ids;
use super::typecheck::{TypeCheckResult, check_assignable};
use super::types::{FunctionContext, KeyCandidate, MethodOwner, OverloadedCallForm, TypeError};
use super::tysys::TypeSystem;
use crate::lexer::defaults_to_float;
use crate::tir::StructDef;
use crate::token::Span;

/// What a call site knows about one argument's type. Each variant denotes a
/// *set* of types (see the module docs); a candidate survives selection when
/// its parameter type is in that set at every position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ArgClass {
    /// Exactly this type. A `&mut T` argument also answers a `&T` parameter, and
    /// a `ListArg<T>` one a `&ListView<T>` parameter — argument passing's two
    /// conversions.
    Exact(TypeId),
    /// A type whose head declaration is known but whose arguments are not:
    /// `0..<n` is a `RangeExclusive` of *something*. Admits any parameter with
    /// that head, and any newtype over one.
    Head(FqTypeName),
    IntLit,
    FloatLit,
    StrLit,
    /// A `char` or `bool` literal: its own type, or a type that converts one
    /// through `From`.
    Literal(TypeId),
    /// `b"…"` / `#include_bytes`, which admit `List<u8>` and its newtypes.
    BytesLit,
    NullLit,
    /// No type was produced; admits every parameter. The reason is carried so
    /// the ambiguity diagnostic can say what defeated selection.
    Opaque(OpaqueReason),
}

/// What the impls a subscript may dispatch to make of a key whose own type is
/// open, a numeric literal's among them.
enum OpenKey {
    /// Every impl admitting it takes this key.
    Settled(TypeId),
    /// None admits it, or only impls leaving the key open do: a literal keeps
    /// its default type.
    Unsettled,
    /// Impls admitting it take different keys, or some leave it open beside
    /// one taking a key.
    Ambiguous(Vec<KeyCandidate>),
}

/// Which impls a subscript's key is typed for ([`Elaborator::index_key_type`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyedAccess {
    /// Every subscript but a [`Self::Write`]'s, one written through included:
    /// `IndexMut` takes a key `Index` takes.
    Read,
    /// `c[i] = v`, which writes the element whole.
    Write,
}

impl KeyedAccess {
    /// The indexing traits whose impls serve the access.
    pub(super) fn serving(self) -> &'static [CompilerItem] {
        match self {
            Self::Read => &[CompilerItem::Index],
            Self::Write => &[CompilerItem::IndexAssign],
        }
    }
}

/// Why synthesis produced no type. A closed set: the judgement matches on every
/// `ast::Expr` variant with no wildcard arm, so a new expression form must
/// either get a rule or name the reason it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpaqueReason {
    /// A closure whose parameter or return types are unannotated: the
    /// parameter it is passed to is what types it.
    Closure,
    /// `[…]`, `{…}`, a spread — a compound literal builds whatever the
    /// expected type's builder trait says.
    CompoundLiteral,
    /// The type exists but depends on inference: an open generic return type,
    /// `?`, branches that disagree.
    Inference,
    /// A name or type that did not resolve. Error recovery — the real walk
    /// reports it.
    Unresolved,
}

impl ArgClass {
    /// The greatest lower bound — what a primitive binary operator knows from
    /// its operands. Sharpening is admissible only because both operands and
    /// the result share one type there, so an `Exact` operand pins the result.
    fn meet(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Exact(_), _) => self,
            (_, Self::Exact(_)) => other,
            (Self::IntLit, Self::FloatLit) | (Self::FloatLit, Self::IntLit) => Self::FloatLit,
            _ if self == other => self,
            _ => Self::Opaque(OpaqueReason::Inference),
        }
    }

    /// Whether this is a numeric literal, whose width the impl it reaches
    /// would choose: it admits an impl writing a width and one leaving a slot
    /// open alike, and selects between neither (WEP 2026-07-31).
    pub(super) fn leaves_width_open(&self) -> bool {
        matches!(self, Self::IntLit | Self::FloatLit)
    }

    /// Whether this is a literal's class, which admits more than the type the
    /// literal defaults to where its call is walked.
    pub(super) fn is_literal(&self) -> bool {
        match self {
            Self::IntLit
            | Self::FloatLit
            | Self::StrLit
            | Self::Literal(_)
            | Self::BytesLit
            | Self::NullLit => true,
            Self::Exact(_) | Self::Head(_) | Self::Opaque(_) => false,
        }
    }
}

/// The call site's scope, plus the names the argument binds for itself — a
/// block's `let`, a match arm's pattern, an `if let`. Those shadow the call
/// site: `l.push(match e { E::A(x) => x, … })` must not be answered with an
/// outer `x`'s type. A shadowed name is opaque rather than typed, since typing
/// it would mean running the binder's own inference.
struct SynthScope<'a> {
    ctx: &'a FunctionContext,
    shadowed: Vec<String>,
}

impl<'a> SynthScope<'a> {
    fn new(ctx: &'a FunctionContext) -> Self {
        Self {
            ctx,
            shadowed: Vec::new(),
        }
    }

    fn shadows(&self, name: &str) -> bool {
        self.shadowed.iter().any(|n| n == name)
    }
}

/// One call's argument classes, computed on demand and remembered.
///
/// Selection consults it only for an overload set — several concrete candidates
/// of one trait declaration at different argument lists — so a call with a
/// single candidate pays nothing. The memo keeps the several lookup attempts one
/// method call makes from re-synthesizing.
pub(super) struct ArgProbe<'a> {
    args: &'a [ast::Expr],
    ctx: &'a FunctionContext,
    memo: Vec<Option<ArgClass>>,
    /// The type the call's context expects of its result, which selects among
    /// what the arguments leave as an annotated argument does.
    pub(super) expected: Option<TypeId>,
}

impl<'a> ArgProbe<'a> {
    pub(super) fn new(
        args: &'a [ast::Expr],
        ctx: &'a FunctionContext,
        expected: Option<TypeId>,
    ) -> Self {
        Self {
            args,
            ctx,
            memo: Vec::new(),
            expected,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.args.len()
    }

    /// The classes synthesized so far, in argument order, releasing the
    /// borrow of the `FunctionContext` the caller needs back to elaborate the
    /// arguments. `None` where selection never asked.
    pub(super) fn take_classes(self) -> Vec<Option<ArgClass>> {
        self.memo
    }

    pub(super) fn class<H: CompilerHost>(
        &mut self,
        elaborator: &mut Elaborator<'_, H>,
        index: usize,
    ) -> ArgClass {
        if self.memo.len() != self.args.len() {
            self.memo.resize(self.args.len(), None);
        }
        if let Some(class) = &self.memo[index] {
            return class.clone();
        }
        // Copied out first: synthesis needs them while `self.memo` is written.
        let (args, ctx) = (self.args, self.ctx);
        let class = elaborator.synthesize_arg_class(&args[index], ctx);
        self.memo[index] = Some(class.clone());
        class
    }
}

/// What a site offers for choosing among a trait's instantiations.
///
/// Every variant is a statement: a site that selects on nothing says so by name,
/// so no site can leave selection out by omission.
pub(super) enum ArgSource<'probe, 'a> {
    /// A call's argument expressions, classified on demand.
    Exprs(&'probe mut ArgProbe<'a>),
    /// Arguments already elaborated, classed as selection reads them, and what
    /// the call's context expects of its result.
    Classes {
        classes: Vec<ArgClass>,
        expected: Option<TypeId>,
    },
    /// The site passes no value argument, so nothing selects.
    NoArguments,
}

impl<'a> ArgSource<'_, 'a> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Exprs(probe) => probe.len(),
            Self::Classes { classes, .. } => classes.len(),
            Self::NoArguments => 0,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the call's context expects of its result, where the site knows.
    pub(super) fn expected(&self) -> Option<TypeId> {
        match self {
            Self::Exprs(probe) => probe.expected,
            Self::Classes { expected, .. } => *expected,
            Self::NoArguments => None,
        }
    }

    pub(super) fn class<H: CompilerHost>(
        &mut self,
        elaborator: &mut Elaborator<'_, H>,
        index: usize,
    ) -> ArgClass {
        match self {
            Self::Exprs(probe) => probe.class(elaborator, index),
            Self::Classes { classes, .. } => classes[index].clone(),
            Self::NoArguments => unreachable!("`NoArguments` has no argument at {index}"),
        }
    }

    /// A shorter-lived borrow of the same source, for one step of a loop.
    pub(super) fn reborrow(&mut self) -> ArgSource<'_, 'a> {
        match self {
            Self::Exprs(probe) => ArgSource::Exprs(probe),
            Self::Classes { classes, expected } => ArgSource::Classes {
                classes: classes.clone(),
                expected: *expected,
            },
            Self::NoArguments => ArgSource::NoArguments,
        }
    }
}

/// The names a pattern binds. Shares the walk with the or-pattern handler so
/// one pattern shape cannot be a binder there and invisible here.
fn pattern_binding_names(pattern: &ast::Pattern) -> Vec<String> {
    let mut bindings = IndexMap::default();
    collect_ast_pattern_binding_ids(pattern, &mut bindings);
    bindings.into_keys().collect()
}

/// The names an `if let` / `while let` condition binds for its then-branch.
fn condition_binding_names(condition: &ast::Condition) -> Vec<String> {
    match condition {
        ast::Condition::Expr(_) => Vec::new(),
        ast::Condition::LetChain { elements, .. } => elements
            .iter()
            .flat_map(|element| match element {
                ast::ConditionElement::Let { pattern, .. } => pattern_binding_names(pattern),
                ast::ConditionElement::Expr(_) => Vec::new(),
            })
            .collect(),
    }
}

/// Whether an argument of type `arg` answers a parameter of type `param`,
/// the reference conversion included: a `&mut T` argument answers a `&T`
/// parameter, as [`unify`] binds it. A function answers what the argument's
/// typecheck lets it fill, an open row included; one whose effects are still a
/// variable answers every row of its shape. A part of `param` already refused
/// answers whatever stands there, as the argument's typecheck and the solver
/// read it.
pub(super) fn param_takes(tt: &TypeTable, param: TypeId, arg: TypeId) -> bool {
    if tt.same_type(param, arg) {
        return true;
    }
    if tt.mentions_error(param) {
        return check_assignable(arg, param, tt) != TypeCheckResult::Incompatible;
    }
    match (tt.get(param), tt.get(arg)) {
        (ResolvedType::Ref(p), ResolvedType::MutRef(a)) => p == a,
        (ResolvedType::Function { .. }, ResolvedType::Function { .. }) => {
            check_assignable(arg, param, tt) != TypeCheckResult::Incompatible
        }
        _ => false,
    }
}

/// A function argument whose row is solved: `solved` is `arg` with it.
struct RowedArg {
    position: usize,
    arg: TypeId,
    solved: TypeId,
}

/// How closely a parameter takes a function argument, loosest first.
#[derive(Clone, Copy)]
enum Fit {
    Holds,
    Exact,
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Classify one argument. See the module documentation for the soundness
    /// invariant and the side-effect discipline this entry point enforces.
    pub(super) fn synthesize_arg_class(
        &mut self,
        expr: &ast::Expr,
        ctx: &FunctionContext,
    ) -> ArgClass {
        let logger = self.logger;
        let _quiet = logger.quiet();
        #[cfg(debug_assertions)]
        let facts_before = self.sem.fact_count();
        let mut scope = SynthScope::new(ctx);
        let class = self.with_reference_recording_suppressed(|s| s.synth(expr, &mut scope));
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            facts_before,
            self.sem.fact_count(),
            "argument synthesis recorded a fact; it must only read"
        );
        class
    }

    /// Narrow `candidates` to those whose result `expected`, what the call's
    /// context asks of it, takes, where any does: the result flows into the
    /// context as an argument flows into a parameter. A result the call has
    /// yet to settle may become anything. A context none meets is the
    /// mismatch's to report.
    pub(super) fn narrow_to_expected_return<C>(
        &self,
        candidates: &mut Vec<C>,
        expected: TypeId,
        return_of: impl Fn(&C) -> TypeId,
    ) {
        if candidates.len() < 2 || !self.tysys.type_table.borrow().is_concrete(expected) {
            return;
        }
        let takes = |c: &C| {
            let result = return_of(c);
            !self.tysys.type_table.borrow().is_concrete(result)
                || self.class_admits(expected, &ArgClass::Exact(result))
        };
        if candidates.iter().any(takes) {
            candidates.retain(takes);
        }
    }

    /// Narrow `candidates` by the function arguments' solved rows: to those
    /// whose rows hold them, then to those taking every type exactly where any
    /// does. The latter judges all arguments at once, so no position outranks
    /// another. A closure's row is its body's solution, closed only where it
    /// selects.
    pub(super) fn narrow_by_function_rows<C>(
        &self,
        candidates: &mut Vec<C>,
        classes: &[ArgClass],
        param_at: impl Fn(&C, usize) -> Option<TypeId>,
    ) {
        if candidates.len() < 2 {
            return;
        }
        let rowed: Vec<RowedArg> = classes
            .iter()
            .enumerate()
            .filter_map(|(position, class)| {
                let &ArgClass::Exact(arg) = class else {
                    return None;
                };
                let mut tt = self.tysys.type_table.borrow_mut();
                if !matches!(tt.get(arg), ResolvedType::Function { .. }) {
                    return None;
                }
                let solved = tt.peek_effect_rows_in(arg);
                let ResolvedType::Function { effects, .. } = tt.get(solved) else {
                    unreachable!("solving a row keeps a function a function")
                };
                (!effects.iter().any(EffectRef::is_var)).then_some(RowedArg {
                    position,
                    arg,
                    solved,
                })
            })
            .collect();
        let takes_at = |c: &C, rowed: &RowedArg, fit: Fit| {
            param_at(c, rowed.position).is_some_and(|param| {
                let tt = self.tysys.type_table.borrow();
                match fit {
                    Fit::Holds => param_takes(&tt, param, rowed.solved),
                    Fit::Exact => param == rowed.solved,
                }
            })
        };
        for rowed in &rowed {
            self.narrow_reading_rows(candidates, std::slice::from_ref(rowed), |c, r| {
                takes_at(c, r, Fit::Holds)
            });
        }
        let takes_exactly = |c: &C, r: &RowedArg| takes_at(c, r, Fit::Exact);
        if (candidates.iter()).any(|c| rowed.iter().all(|r| takes_exactly(c, r))) {
            self.narrow_reading_rows(candidates, &rowed, takes_exactly);
        }
    }

    /// Keep the candidates `takes` admits at every one of `rowed`, reading
    /// the rows of the arguments that told them apart.
    fn narrow_reading_rows<C>(
        &self,
        candidates: &mut Vec<C>,
        rowed: &[RowedArg],
        takes: impl Fn(&C, &RowedArg) -> bool,
    ) {
        if candidates.len() < 2 {
            return;
        }
        let mut selects = false;
        for r in rowed {
            if !candidates.iter().all(|c| takes(c, r)) {
                selects = true;
                self.tysys
                    .type_table
                    .borrow_mut()
                    .read_effect_rows_in(r.arg);
            }
        }
        if selects {
            candidates.retain(|c| rowed.iter().all(|r| takes(c, r)));
        }
    }

    /// Whether a candidate's parameter type is in `class`'s denoted set.
    pub(super) fn class_admits(&self, param: TypeId, class: &ArgClass) -> bool {
        let tt = self.tysys.type_table.borrow();
        // A bare slot admits every argument. A shape with a slot inside it is
        // compared like any other type: `Wrap<A>` is no `i32` however `A` is
        // chosen, and admitting one made a generic sibling ambiguous with every
        // concrete impl of the name — on an argument no annotation could have
        // separated.
        if param == TypeTable::UNKNOWN
            || param == TypeTable::ERROR
            || matches!(
                tt.get(param),
                ResolvedType::TypeParam { .. }
                    | ResolvedType::TypePack { .. }
                    | ResolvedType::InferVar(_)
            )
        {
            return true;
        }
        match class {
            ArgClass::Opaque(OpaqueReason::Closure) => matches!(
                tt.get(tt.representation_head(param)),
                ResolvedType::Function { .. }
            ),
            ArgClass::Opaque(
                OpaqueReason::CompoundLiteral | OpaqueReason::Inference | OpaqueReason::Unresolved,
            ) => true,
            ArgClass::Exact(t) => {
                if param_takes(&tt, param, *t) {
                    return true;
                }
                let has_slots = tt.contains_type_param(param);
                drop(tt);
                if self.converted_to_list_view(param, *t).is_some() {
                    return true;
                }
                has_slots && self.tysys.slots_fill_param_to(param, *t)
            }
            // A newtype over the head is admitted too; admitting more is the
            // safe side.
            ArgClass::Head(head) => {
                tt.fq_base_type_name(param) == *head
                    || tt.fq_base_type_name(tt.representation_head(param)) == *head
            }
            ArgClass::IntLit => {
                if is_primitive_literal_target(&tt, param) || tt.is_wide_int(param) {
                    return true;
                }
                drop(tt);
                // `b'A'` is an integer literal whose own type is `u8`.
                self.literal_converts_to(TypeTable::I32, param)
                    || self.literal_converts_to(TypeTable::U8, param)
            }
            ArgClass::FloatLit => {
                if tt.is_float(param) || tt.is_half(param) {
                    return true;
                }
                drop(tt);
                self.literal_converts_to(TypeTable::F64, param)
            }
            ArgClass::StrLit => {
                if tt.is_string(tt.representation_head(param)) {
                    return true;
                }
                drop(tt);
                let string = self.get_string_struct_type();
                self.literal_converts_to(string, param)
            }
            ArgClass::Literal(t) => {
                if param_takes(&tt, param, *t) {
                    return true;
                }
                drop(tt);
                self.literal_converts_to(*t, param)
            }
            ArgClass::BytesLit => {
                tt.is_byte_list_representation(param) || tt.is_list_of_open_element(param)
            }
            ArgClass::NullLit => tt.as_option(tt.representation_head(param)).is_some(),
        }
    }

    /// The soundness invariant: every argument must have elaborated to a type
    /// in its class's denotation. A violation means synthesis
    /// under-approximated, which is the direction that selects the wrong impl,
    /// so it is a compiler bug and not a diagnostic.
    ///
    /// Checked on *every* method-call argument in debug builds, not only the
    /// ones selection asked about: a judgement that restates typing rules the
    /// elaborator also implements drifts silently unless the whole corpus
    /// exercises it.
    pub(super) fn verify_arg_synthesis(
        &mut self,
        selected_with: &[Option<ArgClass>],
        args_ast: &[ast::Expr],
        ctx: &FunctionContext,
        args: &[TypeId],
        span: Span,
    ) {
        // Once an error is reported the arguments carry recovery types, which
        // say nothing about synthesis.
        if !cfg!(debug_assertions) || self.logger.has_errors() {
            return;
        }
        for (index, arg_ast) in args_ast.iter().enumerate() {
            let Some(&arg) = args.get(index) else {
                continue;
            };
            let arg = self.apply_infer_holes(arg);
            // A literal waiting for an enclosing call has no type to judge yet.
            if arg == TypeTable::ERROR || arg == TypeTable::UNKNOWN || self.awaits_pending_call(arg)
            {
                continue;
            }
            let class = match selected_with.get(index).and_then(Clone::clone) {
                Some(class) => class,
                None => self.synthesize_arg_class(arg_ast, ctx),
            };
            assert!(
                self.class_admits(arg, &class),
                "argument synthesis under-approximated at {span:?}: argument {} elaborated to \
                 `{}`, which the synthesized class {class:?} excludes",
                index + 1,
                self.tysys.type_table.borrow().name(arg),
            );
        }
    }

    /// The judgement. One arm per `ast::Expr` variant, no wildcard: an
    /// expression form either has a rule or names the reason it has none.
    fn synth(&mut self, expr: &ast::Expr, scope: &mut SynthScope<'_>) -> ArgClass {
        use ast::Expr;
        match expr {
            Expr::Literal(lit) => self.synth_literal(&lit.value),
            Expr::TemplateString(_) => ArgClass::StrLit,
            // A tag's result is whatever the tag returns; the callee is
            // resolved against a type the classifier does not mint.
            Expr::TaggedTemplate(_) => ArgClass::Opaque(OpaqueReason::Inference),
            Expr::Ident(id) => self.synth_ident(id, scope),
            Expr::Unary(u) => self.synth_unary(u, scope),
            Expr::Binary(b) => self.synth_binary(b, scope),
            Expr::ComparisonChain(_) | Expr::Matches(_) => ArgClass::Exact(TypeTable::BOOL),
            Expr::Assign(_) | Expr::CompoundAssign(_) => ArgClass::Exact(TypeTable::UNIT),
            Expr::Cast(c) => self.synth_type(&c.target_type),
            Expr::Call(call) => self.synth_call(call, scope),
            Expr::MethodCall(m) => self.synth_method_call(m, scope),
            // A static call's receiver head may be generic, and then the
            // expected type supplies its arguments.
            Expr::StaticMethodCall(_) => ArgClass::Opaque(OpaqueReason::Inference),
            Expr::FieldAccess(fa) => self.synth_field_access(fa, scope),
            Expr::Index(idx) => self.synth_index(idx, scope),
            Expr::Range(range) => self.synth_range(range, scope),
            Expr::StructLiteral(sl) => match &sl.path {
                Some(path) => self.synth_named_type(Some(path.id())),
                None => ArgClass::Opaque(OpaqueReason::CompoundLiteral),
            },
            Expr::Block(block) => self.synth_tail(&block.stmts, scope),
            // Typed by its `break label: value`s, which the tail joins only when
            // it carries a value of its own — so reading the tail alone would
            // answer `unit` for a block the breaks type.
            Expr::LabeledBlock(_) => ArgClass::Opaque(OpaqueReason::Inference),
            Expr::WithHandler(w) => self.synth_tail(&w.body.stmts, scope),
            Expr::If(if_expr) => self.synth_branches(
                &if_expr.condition,
                &if_expr.then_block,
                if_expr.else_block.as_ref(),
                scope,
            ),
            Expr::Match(m) => self.synth_match(m, scope),
            Expr::Closure(_) => ArgClass::Opaque(OpaqueReason::Closure),
            Expr::TupleLiteral(_) | Expr::Spread(_, _) => {
                ArgClass::Opaque(OpaqueReason::CompoundLiteral)
            }
            Expr::TryOp(_) | Expr::TupleComprehension(_) => {
                ArgClass::Opaque(OpaqueReason::Inference)
            }
            Expr::Error(_) => ArgClass::Opaque(OpaqueReason::Unresolved),
        }
    }

    fn synth_literal(&self, lit: &ast::Literal) -> ArgClass {
        match lit {
            ast::Literal::Number(raw) => {
                if defaults_to_float(raw) {
                    ArgClass::FloatLit
                } else {
                    ArgClass::IntLit
                }
            }
            ast::Literal::Byte(_) | ast::Literal::LocationLine => ArgClass::IntLit,
            ast::Literal::String(..)
            | ast::Literal::IncludeStr(_)
            | ast::Literal::LocationFile
            | ast::Literal::LocationFunction
            | ast::Literal::DataSection => ArgClass::StrLit,
            ast::Literal::Char(_) => ArgClass::Literal(TypeTable::CHAR),
            ast::Literal::Bool(_) => ArgClass::Literal(TypeTable::BOOL),
            ast::Literal::Unit => ArgClass::Exact(TypeTable::UNIT),
            ast::Literal::Null => ArgClass::NullLit,
            ast::Literal::Bytes(..) | ast::Literal::IncludeBytes(_) => ArgClass::BytesLit,
        }
    }

    /// Locals, captures, globals and associated constants have a declared
    /// type. A function reference and a generic case do not: their type args
    /// come from the expected type.
    fn synth_ident(&self, id: &ast::IdentExpr, scope: &SynthScope<'_>) -> ArgClass {
        if scope.shadows(&id.name) {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        // The registries below are keyed by the canonical `ns$member` alias,
        // as `resolve_ident` reads them.
        let canonical = self.sem.imports.canonical_ns_ref(&id.name);
        let name = canonical.as_deref().unwrap_or(&id.name);
        let ctx = scope.ctx;
        if !name.contains("::") {
            if let Some(binding) = ctx.binding(name) {
                let held = binding.type_id;
                return self.class_of_type(self.tysys.pointee_of(held).unwrap_or(held));
            }
            if let Some(&(ty, _)) = self.sem.decls.current_module_globals.get(name) {
                return self.class_of_type(ty);
            }
            if let Some((_, _, ty, _)) = self.sem.decls.imported_globals.get(name) {
                return self.class_of_type(*ty);
            }
            // A bare function name is a function *reference*: its signature
            // types it, unless the expected type must settle its type or
            // effect parameters. Anything else did not resolve.
            return self.synth_func_ref(id);
        }
        if let Some(AssocConstSig { ty, .. }) = self.tysys.associated_constant_of_path(id) {
            return self.class_of_type(ty);
        }
        let name = name.to_string();
        self.synth_qualified_case(id, &name)
    }

    /// A function reference's type, which `resolve_func_ref_ident` builds from
    /// the signature alone where nothing is left to the expected type.
    fn synth_func_ref(&self, id: &ast::IdentExpr) -> ArgClass {
        let Some(sig) = self.tysys.free_function_sig_at(id.id) else {
            return ArgClass::Opaque(OpaqueReason::Unresolved);
        };
        if !id.type_args.is_empty() || !sig.decl.own_effects.is_empty() {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        match self.compute_func_ref_type_from_sig(sig, &[]) {
            Some(ty) => self.class_of_type(ty),
            None => ArgClass::Opaque(OpaqueReason::Inference),
        }
    }

    /// `Color::Red`, `Flags::Bit`, and a payload-less case of a non-generic
    /// variant. A generic variant's type arguments come from the expected
    /// type, so it stays open.
    ///
    /// The qualifier is a path segment the resolve walk answered for, so which
    /// `Color` it names comes off that site rather than off the spelling.
    fn synth_qualified_case(&self, id: &ast::IdentExpr, name: &str) -> ArgClass {
        // The last `::`, so the split names the same segment `owner` does:
        // in `ns::Color::Red` that is `Color`, not the `ns` prefix.
        let Some(pos) = name.rfind("::") else {
            return ArgClass::Opaque(OpaqueReason::Unresolved);
        };
        let suffix = &name[pos + 2..];
        let owner = id.owner_segment().map(|seg| seg.id);
        if let Some(info) = self.lookup_variant_cases_at(owner) {
            let declared_at = info.defined_at;
            let generic = !info.type_params.is_empty();
            if info.case_named(suffix).is_some() {
                if generic {
                    return ArgClass::Opaque(OpaqueReason::Inference);
                }
                return self.synth_decl_type(declared_at);
            }
        }
        if let Some(info) = self.type_lookup().enum_cases_at(owner) {
            let declared_at = info.defined_at;
            if info.find_case(suffix).is_some() {
                return self.synth_decl_type(declared_at);
            }
        }
        if let Some(info) = self.lookup_flags_members_at(owner) {
            let type_id = info.type_id;
            if info.members.iter().any(|m| m.name == suffix) {
                return self.class_of_type(type_id);
            }
        }
        ArgClass::Opaque(OpaqueReason::Unresolved)
    }

    fn synth_decl_type(&self, declared_at: ast::AstId) -> ArgClass {
        match self.tysys.type_table.borrow().type_of_symbol(&declared_at) {
            Some(type_id) => self.class_of_type(type_id),
            None => ArgClass::Opaque(OpaqueReason::Unresolved),
        }
    }

    fn synth_unary(&mut self, u: &ast::UnaryExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        let operand = self.synth(&u.expr, scope);
        let open = ArgClass::Opaque(OpaqueReason::Inference);
        match u.op {
            ast::UnaryOp::Vouched | ast::UnaryOp::Move => operand,
            ast::UnaryOp::Ref | ast::UnaryOp::MutRef => {
                let ArgClass::Exact(t) = operand else {
                    return open;
                };
                let mut tt = self.tysys.type_table.borrow_mut();
                ArgClass::Exact(if matches!(u.op, ast::UnaryOp::Ref) {
                    tt.make_ref(t)
                } else {
                    tt.make_mut_ref(t)
                })
            }
            // `!x` is bool-only: unlike `-x` / `~x` it dispatches to no trait.
            ast::UnaryOp::Not => {
                if operand == ArgClass::Exact(TypeTable::BOOL) {
                    ArgClass::Exact(TypeTable::BOOL)
                } else {
                    open
                }
            }
            ast::UnaryOp::Neg => self.synth_unary_op_output(operand, CompilerItem::Neg),
            ast::UnaryOp::BitNot => self.synth_unary_op_output(operand, CompilerItem::BitNot),
        }
    }

    /// A primitive operand keeps its own class; anything else takes the
    /// operator impl's `Output`.
    fn synth_unary_op_output(&mut self, operand: ArgClass, item: CompilerItem) -> ArgClass {
        let open = ArgClass::Opaque(OpaqueReason::Inference);
        match operand {
            ArgClass::IntLit | ArgClass::FloatLit => operand,
            ArgClass::Exact(t) => {
                if self.tysys.type_table.borrow().is_numeric(t) {
                    return ArgClass::Exact(t);
                }
                if !self.tysys.has_struct_head(t) {
                    return open;
                }
                match self.find_arithmetic_trait_impl(t, item, None) {
                    Some(info) => self.class_of_type(info.output_type),
                    None => open,
                }
            }
            // Neither `char` nor `bool` has a unary operator that keeps a
            // literal a literal.
            ArgClass::Head(_)
            | ArgClass::StrLit
            | ArgClass::Literal(_)
            | ArgClass::BytesLit
            | ArgClass::NullLit
            | ArgClass::Opaque(_) => open,
        }
    }

    fn synth_binary(&mut self, b: &ast::BinaryExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        use ast::BinaryOp;
        match b.op {
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::And
            | BinaryOp::Or => ArgClass::Exact(TypeTable::BOOL),
            // A shift's result is its left operand's type.
            BinaryOp::Shl | BinaryOp::Shr => self.synth_arith_operand(&b.left, scope),
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Mod
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor => {
                let left = self.synth_arith_operand(&b.left, scope);
                let right = self.synth_arith_operand(&b.right, scope);
                left.meet(right)
            }
        }
    }

    /// An operand of an arithmetic operator: a primitive keeps its class, a
    /// user type answers through the operator impl it dispatches to — which
    /// the meet then treats as the pinned side.
    fn synth_arith_operand(&mut self, expr: &ast::Expr, scope: &mut SynthScope<'_>) -> ArgClass {
        let class = self.synth(expr, scope);
        let open = ArgClass::Opaque(OpaqueReason::Inference);
        match class {
            // Which impl decides the result depends on both operands, not on
            // this position alone.
            ArgClass::Exact(t) if !self.tysys.type_table.borrow().is_numeric(t) => open,
            ArgClass::IntLit | ArgClass::FloatLit | ArgClass::Exact(_) => class,
            ArgClass::Head(_)
            | ArgClass::StrLit
            | ArgClass::Literal(_)
            | ArgClass::BytesLit
            | ArgClass::NullLit
            | ArgClass::Opaque(_) => open,
        }
    }

    /// A named function's declared return type, or an indirect call through a
    /// `fn`-typed value. A generic callee's return type is open.
    fn synth_call(&mut self, call: &ast::CallExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        let ast::Expr::Ident(ident) = &call.callee else {
            let ArgClass::Exact(callee) = self.synth(&call.callee, scope) else {
                return ArgClass::Opaque(OpaqueReason::Inference);
            };
            return match self.tysys.as_fn_signature(callee) {
                Some(sig) => self.class_of_type(sig.return_type),
                None => ArgClass::Opaque(OpaqueReason::Unresolved),
            };
        };
        if scope.shadows(&ident.name) {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        // A `fn`-typed local shadows a same-named function, as in `resolve_call`.
        if !ident.name.contains("::")
            && let Some(local) = scope.ctx.lookup(&ident.name)
            && let Some(sig) = self.tysys.as_fn_signature(local.type_id)
        {
            return self.class_of_type(sig.return_type);
        }
        let Some(callee) = self.tysys.synth_callee_ref(ident) else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        if !self.lookup_function_type_params(&callee).is_empty() {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        let return_type = self.lookup_function_return_type(&callee, None);
        self.class_of_type(return_type)
    }

    fn synth_method_call(
        &mut self,
        call: &ast::MethodCallExpr,
        scope: &mut SynthScope<'_>,
    ) -> ArgClass {
        // A turbofish means the method is generic and its own arguments shape
        // the return type; the substitution is inference's job, not this one.
        if !call.type_args.is_empty() {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        let ArgClass::Exact(receiver) = self.synth(&call.receiver, scope) else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        let classes: Vec<ArgClass> = call.args.iter().map(|arg| self.synth(arg, scope)).collect();
        let logger = self.logger;
        let (named, faults) = logger.withholding(|| {
            self.named_method(
                MethodAsk {
                    receiver,
                    method_name: &call.method,
                    span: call.span,
                    call: Some(call.id),
                    required_trait: None,
                },
                ArgSource::Classes {
                    classes,
                    expected: None,
                },
            )
        });
        match named.answer {
            // A lookup that reports answers with one candidate only to recover.
            // Where the call is walked, the parameter it is passed to may
            // choose another.
<<<<<<< HEAD
            Some(_) if !faults.is_empty() => ArgClass::Opaque(OpaqueReason::Inference),
            Some(return_type) => self.class_of_type(return_type),
            None => ArgClass::Opaque(OpaqueReason::Unresolved),
        }
    }

    /// The declared return type of `receiver.method(…)`, read in the order the
    /// real dispatch uses: the inherent method, then the trait impls. Another
    /// order would answer with a signature the call never selects. `classes` is
    /// what the call's own arguments select by, among one trait's argument
    /// lists, as the real dispatch selects.
    fn method_return_type(
        &mut self,
        receiver: TypeId,
        method: &str,
        classes: &[ArgClass],
        span: Span,
    ) -> Option<TypeId> {
        let base = self.tysys.get_base_type(receiver);
        if !self.tysys.has_struct_head(base) {
            return None;
        }
        let type_args = self
            .tysys
            .type_table
            .borrow()
            .instance_parts(base)
            .map(|(_, args)| args.to_vec());
        if let Some(info) = self.lookup_method_info(receiver, method) {
            return Some(self.return_type_for_receiver(info.return_type, info.owner, receiver));
        }
        let target = self.impl_target_of(base);
        let lookup = self.find_trait_method_for_type(
            &target,
            method,
            type_args.as_deref(),
            Some(base),
            span,
            None,
            Some(ArgSource::Classes {
                classes: classes.to_vec(),
                expected: None,
            }),
        );
        let found = self.decide_now(lookup, base, method, span).found()?;
        Some(self.return_type_for_receiver(
            found.method_info.return_type,
            found.method_info.owner,
            receiver,
        ))
||||||| 9a91cf207b6
            Some(_) if !faults.is_empty() => ArgClass::Opaque(OpaqueReason::Inference),
            Some(return_type) => self.class_of_type(return_type),
            None => ArgClass::Opaque(OpaqueReason::Unresolved),
        }
    }

    /// The declared return type of `receiver.method(…)`, read in the order the
    /// real dispatch uses — a concrete ref impl, the inherent method, the base
    /// type's trait impls. Another order would answer with a signature the call
    /// never selects. `classes` is what the call's own arguments select by,
    /// among one trait's argument lists, as the real dispatch selects.
    fn method_return_type(
        &mut self,
        receiver: TypeId,
        method: &str,
        classes: &[ArgClass],
        span: Span,
    ) -> Option<TypeId> {
        let selecting = || {
            Some(ArgSource::Classes {
                classes: classes.to_vec(),
                expected: None,
            })
        };
        let receiver = self
            .method_receiver_view(receiver, method)
            .unwrap_or(receiver);
        let base = self.tysys.get_base_type(receiver);
        if !self.tysys.has_struct_head(base) {
            return None;
        }
        let type_args = self
            .tysys
            .type_table
            .borrow()
            .instance_parts(base)
            .map(|(_, args)| args.to_vec());
        let ref_kind =
            RefKind::from_resolved(&self.tysys.type_table.borrow().get(receiver).clone());
        let inherent = self.lookup_method_info(receiver, method);
        // A reference blanket's `&self` method answers behind the referent.
        let mut behind_referent = None;
        if let Some(ref_kind) = ref_kind
            && inherent.as_ref().is_none_or(|info| {
                let link = self.inherent_link(base, info.owner);
                self.trait_answers_before(base, Some(ref_kind == RefKind::Mut), method, link)
            })
            && let Some(found) = {
                let lookup = self.find_trait_method_for_type(
                    &ImplTargetKey::Ref(ref_kind),
                    method,
                    type_args.as_deref(),
                    Some(base),
                    span,
                    None,
                    selecting(),
                );
                self.decide_now(lookup, base, method, span).found()
            }
        {
            let ref_depth = self.tysys.type_table.borrow().spelled_ref_depth(receiver);
            let owner = found.owner_for(base, &self.tysys.type_table.borrow());
            let return_type = found.method_info.return_type;
            if found.answers_reference_receiver(ref_depth) {
                return Some(self.return_type_for_receiver(return_type, owner, receiver));
            }
            // A tie the call's arguments have yet to break names no one
            // signature, so the class stays open.
            if ref_depth == 1
                && found.answers_behind_referent()
                && found.tie_behind_referent.is_empty()
            {
                behind_referent = Some((return_type, owner));
            }
        }
        if let Some(info) = inherent {
            return Some(self.return_type_for_receiver(info.return_type, info.owner, receiver));
        }
        let target = self.impl_target_of(base);
        let lookup = self.find_trait_method_for_type(
            &target,
            method,
            type_args.as_deref(),
            Some(base),
            span,
            None,
            selecting(),
        );
        let (return_type, owner) = match self.decide_now(lookup, base, method, span).found() {
            Some(found) => (found.method_info.return_type, found.method_info.owner),
            None => behind_referent?,
        };
        Some(self.return_type_for_receiver(return_type, owner, receiver))
=======
            MethodAnswer::Selected(_) if !faults.is_empty() => {
                ArgClass::Opaque(OpaqueReason::Inference)
            }
            MethodAnswer::Selected(selected) => {
                let info = selected.info;
                let return_type =
                    self.return_type_for_receiver(info.return_type, info.owner, named.receiver);
                self.class_of_type(return_type)
            }
            MethodAnswer::Undecided(_) => ArgClass::Opaque(OpaqueReason::Inference),
            MethodAnswer::Missing => ArgClass::Opaque(OpaqueReason::Unresolved),
        }
>>>>>>> origin/main
    }

    /// A method inherited through a newtype returns the newtype, not the base
    /// its `impl` was written against. Elaboration substitutes the same way, so
    /// reading the declaration alone would under-approximate the class.
    fn return_type_for_receiver(
        &self,
        return_type: TypeId,
        owner: MethodOwner,
        receiver: TypeId,
    ) -> TypeId {
        let Some(base_type_id) = owner.newtype_base() else {
            return return_type;
        };
        let newtype_id = self.tysys.get_base_type(receiver);
        self.tysys
            .substitute_newtype_in_type(return_type, base_type_id, newtype_id)
    }

    fn synth_field_access(
        &mut self,
        access: &ast::FieldAccessExpr,
        scope: &mut SynthScope<'_>,
    ) -> ArgClass {
        let ArgClass::Exact(receiver) = self.synth(&access.expr, scope) else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        let (_, field_type) = self.lookup_field_type(receiver, &access.field, access.span);
        self.class_of_type(field_type)
    }

    fn synth_index(&mut self, index: &ast::IndexExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        let ArgClass::Exact(container) = self.synth(&index.expr, scope) else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        let key_class = self.synth(&index.index, scope);
        let Some(key) = self.index_key_type(container, &key_class, KeyedAccess::Read) else {
            // Which impl answers depends on the key's type, so an unpinned key
            // leaves the element type unknown.
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        let base = self.tysys.through_ref(container);
        if !self.tysys.has_struct_head(base) {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        let lookup_type = self.tysys.newtype_base_lookup(base);
        let found = self
            .index_lookup_or_newtype_base(base, lookup_type, |s, t| {
                s.find_index_trait_impl(t, Some(key))
            })
            .map(|(info, _)| info.output_type);
        match found {
            Some(output) => self.class_of_type(output),
            None => ArgClass::Opaque(OpaqueReason::Inference),
        }
    }

    /// The type a subscript key on `container` really elaborates to. A numeric
    /// literal takes the key type of the one impl serving `access` that admits
    /// it, as a literal argument takes its parameter's, and its default type
    /// otherwise; [`Self::resolve_index_key`] reports several. A key whose own
    /// type is open takes the one key type the impls admitting it agree on, and
    /// none where they differ: the order of the impls chooses nothing.
    /// `resolve_index` and synthesis both read the key here, so they answer
    /// for the same impl.
    pub(super) fn index_key_type(
        &mut self,
        container: TypeId,
        key: &ArgClass,
        access: KeyedAccess,
    ) -> Option<TypeId> {
        self.index_key(container, key, access).0
    }

    /// Resolve the subscript key `expr` on `container`, whose class is `class`,
    /// reporting a numeric literal that several impls serving `access` admit
    /// at different keys, one leaving it open among them: it selects none
    /// (WEP 2026-07-31).
    ///
    /// Where the class settles no key, the type `expr` resolves to selects
    /// among those impls. A number literal in it waits for that selection, so
    /// `black_box(1)` takes a list's `i32`, and its default type never chooses.
    pub(super) fn resolve_index_key(
        &mut self,
        container: TypeId,
        expr: &ast::Expr,
        class: &ArgClass,
        access: KeyedAccess,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let (expected, ambiguous) = self.index_key(container, class, access);
        if let Some(candidates) = ambiguous {
            self.report_ambiguous_key(&candidates, class, expr.span());
        }
        if expected.is_some() {
            return self.resolve_expr(expr, ctx, expected);
        }
        let var = self.mint_infer_var();
        let collection = PendingLiterals::of_call(&[var]);
        let (key, pending) = self.collecting_pending_literals(collection, |this| {
            let resolved = this.resolve_expr(expr, ctx, Some(var));
            this.equate(var, resolved);
            this.settle_resolved_key(container, resolved, class, access, expr.span())
        });
        self.settle_pending_literals(pending, &[], None, None, ctx);
        self.apply_infer_holes(key)
    }

    /// The key a subscript takes where `expr` at `span`, of class `class`,
    /// resolved to `resolved`, whose variables this answers. `ERROR` where the
    /// impls differ, which is reported.
    fn settle_resolved_key(
        &mut self,
        container: TypeId,
        resolved: TypeId,
        class: &ArgClass,
        access: KeyedAccess,
        span: Span,
    ) -> TypeId {
        let key = self.apply_infer_holes(resolved);
        let candidates = self.container_key_candidates(container, access);
        let takes_context = matches!(
            class,
            ArgClass::NullLit | ArgClass::Opaque(OpaqueReason::CompoundLiteral)
        );
        let open = self.type_has_infer_hole(key);
        if !open && (!takes_context || candidates.iter().any(|c| c.key == Some(key))) {
            return key;
        }
        let mut settled = self.settle_key_among(&candidates, |s, k| s.open_key_admits(key, k));
        // Such a literal builds what its context asks for, which the type it
        // has without one does not tell.
        if takes_context && matches!(settled, OpenKey::Unsettled) {
            settled = self.settle_key_among(&candidates, |s, k| s.class_admits(k, class));
        }
        match settled {
            OpenKey::Settled(settled) => {
                self.equate(key, settled);
                settled
            }
            OpenKey::Unsettled => key,
            OpenKey::Ambiguous(candidates) => {
                let class = self.waiting_literals_class(key);
                let class = class.unwrap_or(ArgClass::Opaque(OpaqueReason::Inference));
                self.report_ambiguous_key(&candidates, &class, span);
                TypeTable::ERROR
            }
        }
    }

    /// Whether answering the variables of `key` makes it `taken`, each literal
    /// waiting at one admitting its answer.
    fn open_key_admits(&self, key: TypeId, taken: TypeId) -> bool {
        let mut answers = IndexMap::default();
        unify(&self.tysys.type_table, key, taken, &mut answers);
        let admitted = answers.iter().all(|(&var, &answer)| {
            self.waiting_literals_class(var)
                .is_none_or(|class| self.class_admits(answer, &class))
        });
        let vars = infer_var_answers(&self.tysys.type_table.borrow(), answers);
        let mut tt = self.tysys.type_table.borrow_mut();
        admitted && tt.substitute_infer_vars(key, &vars) == taken
    }

    /// Report the numeric literal subscript `key` at `span` where the indexing
    /// methods `candidates` admit it at different keys.
    pub(super) fn refuse_ambiguous_literal_key(
        &self,
        candidates: Vec<KeyCandidate>,
        key: &ArgClass,
        span: Span,
    ) {
        if let OpenKey::Ambiguous(candidates) = self.settle_open_key(&candidates, key) {
            self.report_ambiguous_key(&candidates, key, span);
        }
    }

    fn report_ambiguous_key(&self, candidates: &[KeyCandidate], key: &ArgClass, span: Span) {
        let _ = self.emit(TypeError::AmbiguousTraitArguments {
            method: self.tysys.trait_method_name(candidates[0].item),
            traits: candidates
                .iter()
                .map(|c| c.trait_name.to_display())
                .collect(),
            arguments: self.tysys.describe_arg_classes(std::slice::from_ref(key)),
            form: OverloadedCallForm::Receiver,
            span,
        });
    }

    /// The key type, and the impls a numeric literal key cannot choose among.
    fn index_key(
        &mut self,
        container: TypeId,
        key: &ArgClass,
        access: KeyedAccess,
    ) -> (Option<TypeId>, Option<Vec<KeyCandidate>>) {
        let default = match key {
            ArgClass::Exact(t) | ArgClass::Literal(t) => return (Some(*t), None),
            ArgClass::IntLit => TypeTable::I32,
            ArgClass::FloatLit => TypeTable::F64,
            ArgClass::StrLit => return (Some(self.get_string_struct_type()), None),
            ArgClass::BytesLit => {
                return (
                    Some(self.tysys.type_table.borrow_mut().make_byte_list()),
                    None,
                );
            }
            ArgClass::Head(_) | ArgClass::NullLit | ArgClass::Opaque(_) => {
                let key = match self.key_among_impls(container, key, access) {
                    OpenKey::Settled(key) => Some(key),
                    OpenKey::Unsettled | OpenKey::Ambiguous(_) => None,
                };
                return (key, None);
            }
        };
        match self.key_among_impls(container, key, access) {
            OpenKey::Settled(key) => (Some(key), None),
            OpenKey::Unsettled => (Some(default), None),
            OpenKey::Ambiguous(candidates) => (Some(default), Some(candidates)),
        }
    }

    /// What the impls a subscript on `container` may dispatch to make of `key`.
    fn key_among_impls(
        &mut self,
        container: TypeId,
        key: &ArgClass,
        access: KeyedAccess,
    ) -> OpenKey {
        let candidates = self.container_key_candidates(container, access);
        self.settle_open_key(&candidates, key)
    }

    /// Every impl a subscript on `container` may dispatch to.
    fn container_key_candidates(
        &mut self,
        container: TypeId,
        access: KeyedAccess,
    ) -> Vec<KeyCandidate> {
        let base = self.tysys.through_ref(container);
        if !self.tysys.has_struct_head(base) {
            return Vec::new();
        }
        let mut candidates = self.index_key_candidates(base, access);
        // A newtype dispatches each trait at each key to its own impl, else to
        // the one it inherits.
        let inherited_from = self.tysys.newtype_base_lookup(base);
        if inherited_from != base {
            let inherited: Vec<KeyCandidate> = self
                .index_key_candidates(inherited_from, access)
                .into_iter()
                .filter(|c| {
                    !candidates
                        .iter()
                        .any(|own| own.item == c.item && (own.key.is_none() || own.key == c.key))
                })
                .collect();
            candidates.extend(inherited);
        }
        candidates
    }

    /// The key an open `key` takes among the indexing methods `candidates`.
    fn settle_open_key(&self, candidates: &[KeyCandidate], key: &ArgClass) -> OpenKey {
        self.settle_key_among(candidates, |s, k| s.class_admits(k, key))
    }

    /// The key those of `candidates` agree on whose key `admits` takes.
    fn settle_key_among(
        &self,
        candidates: &[KeyCandidate],
        admits: impl Fn(&Self, TypeId) -> bool,
    ) -> OpenKey {
        let candidates: Vec<KeyCandidate> = candidates
            .iter()
            .filter(|c| c.key.is_none_or(|k| admits(self, k)))
            .cloned()
            .collect();
        match candidates.as_slice() {
            [] => OpenKey::Unsettled,
            [first, ..] if candidates.iter().all(|c| c.key == first.key) => {
                first.key.map_or(OpenKey::Unsettled, OpenKey::Settled)
            }
            [_, _, ..] => OpenKey::Ambiguous(candidates),
            [_] => unreachable!("one candidate agrees with itself"),
        }
    }

    /// `a..<b` is a `RangeExclusive<T>`: `T` when both endpoints pin it, the
    /// head alone otherwise — which is still enough to tell the two range
    /// types apart from a plain index.
    fn synth_range(&mut self, range: &ast::RangeExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        let range_decl = self
            .tysys
            .type_table
            .borrow()
            .compiler_item_def(range_item(range.kind));
        let start = self.synth(&range.start, scope);
        let element = start.meet(self.synth(&range.end, scope));
        let Some(def) = range_decl else {
            return ArgClass::Opaque(OpaqueReason::Unresolved);
        };
        match element {
            ArgClass::Exact(t) => ArgClass::Exact(
                self.tysys
                    .type_table
                    .borrow_mut()
                    .make_generic_instance(def, vec![t]),
            ),
            _ => ArgClass::Head(FqTypeName::of_head(self.tysys.resolutions.defs(), def)),
        }
    }

    /// An `if` in either spelling: the expression form and the tail-statement
    /// form share their shape and their result rule. Without an `else` there is
    /// no second branch to agree with.
    fn synth_branches(
        &mut self,
        condition: &ast::Condition,
        then_block: &ast::Block,
        else_block: Option<&ast::Block>,
        scope: &mut SynthScope<'_>,
    ) -> ArgClass {
        let Some(else_block) = else_block else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        // An `if let` binds for the then-branch only.
        let bound = condition_binding_names(condition);
        let then_class = self.with_bindings(scope, bound, |s, scope| {
            s.synth_tail(&then_block.stmts, scope)
        });
        let else_class = self.synth_tail(&else_block.stmts, scope);
        self.join_classes(then_class, else_class)
    }

    fn synth_match(&mut self, m: &ast::MatchExpr, scope: &mut SynthScope<'_>) -> ArgClass {
        let mut arms = m.arms.iter();
        let Some(first) = arms.next() else {
            return ArgClass::Opaque(OpaqueReason::Inference);
        };
        let mut class = self.synth_match_arm(first, scope);
        for arm in arms {
            let next = self.synth_match_arm(arm, scope);
            class = self.join_classes(class, next);
        }
        class
    }

    fn synth_match_arm(&mut self, arm: &ast::MatchArm, scope: &mut SynthScope<'_>) -> ArgClass {
        let bound = pattern_binding_names(&arm.pattern);
        self.with_bindings(scope, bound, |s, scope| s.synth(&arm.body, scope))
    }

    /// A block's value is its trailing statement's, by the same rule
    /// [`super::control_flow::block_result_type`] reads it back with: a tail
    /// expression, a tail `if`/`else` or `match`, or nothing. A block that ends
    /// by diverging has whatever type its position demands.
    fn synth_tail(&mut self, statements: &[ast::Stmt], scope: &mut SynthScope<'_>) -> ArgClass {
        let Some((last, leading)) = statements.split_last() else {
            return ArgClass::Exact(TypeTable::UNIT);
        };
        // A local `struct` / `impl` / `type` declares a name this judgement
        // would resolve in the module's scope, where it means something else or
        // nothing.
        if leading.iter().any(|s| matches!(s, ast::Stmt::Item(_))) {
            return ArgClass::Opaque(OpaqueReason::Inference);
        }
        let bound: Vec<String> = leading
            .iter()
            .filter_map(|s| match s {
                ast::Stmt::Let(l) => Some(pattern_binding_names(&l.pattern)),
                _ => None,
            })
            .flatten()
            .collect();
        self.with_bindings(scope, bound, |s, scope| match last {
            ast::Stmt::Expr(stmt) => s.synth(&stmt.expr, scope),
            ast::Stmt::Match(m) => s.synth_match(m, scope),
            ast::Stmt::If(if_stmt) => s.synth_branches(
                &if_stmt.condition,
                &if_stmt.then_block,
                if_stmt.else_block.as_ref(),
                scope,
            ),
            ast::Stmt::Return(_)
            | ast::Stmt::TaskReturn(_)
            | ast::Stmt::Break(_)
            | ast::Stmt::Continue(_)
            | ast::Stmt::Error(_) => ArgClass::Opaque(OpaqueReason::Inference),
            ast::Stmt::Let(_)
            | ast::Stmt::While(_)
            | ast::Stmt::For(_)
            | ast::Stmt::ForOf(_)
            | ast::Stmt::Loop(_)
            | ast::Stmt::Assert(_)
            | ast::Stmt::LabeledBlock(_)
            | ast::Stmt::Item(_) => ArgClass::Exact(TypeTable::UNIT),
        })
    }

    /// Run `f` with `names` shadowed, so an identifier the argument binds for
    /// itself is not answered from the call site's scope.
    fn with_bindings<R>(
        &mut self,
        scope: &mut SynthScope<'_>,
        names: Vec<String>,
        f: impl FnOnce(&mut Self, &mut SynthScope<'_>) -> R,
    ) -> R {
        let depth = scope.shadowed.len();
        scope.shadowed.extend(names);
        let result = f(self, scope);
        scope.shadowed.truncate(depth);
        result
    }

    /// The least upper bound — what an `if` / `match` knows when its branches
    /// disagree. Widening keeps the invariant: the result's set contains both
    /// branches' sets. When neither side contains the other, two exact types
    /// sharing a head widen to that head, and everything else widens to the
    /// top.
    fn join_classes(&self, left: ArgClass, right: ArgClass) -> ArgClass {
        if self.class_contains(&left, &right) {
            return left;
        }
        if self.class_contains(&right, &left) {
            return right;
        }
        if let (ArgClass::Exact(a), ArgClass::Exact(b)) = (&left, &right) {
            let tt = self.tysys.type_table.borrow();
            let head = tt.fq_base_type_name(*a);
            if head == tt.fq_base_type_name(*b) {
                return ArgClass::Head(head);
            }
        }
        ArgClass::Opaque(OpaqueReason::Inference)
    }

    /// Whether `outer`'s denoted set contains `inner`'s — the ordering the
    /// join widens along.
    fn class_contains(&self, outer: &ArgClass, inner: &ArgClass) -> bool {
        if outer == inner {
            return true;
        }
        match (outer, inner) {
            (ArgClass::Opaque(_), _) => true,
            // `class_admits` waves through a parameter that still mentions a
            // type parameter, which is right for admission and wrong here:
            // containment must not be claimed for a type that is not yet one.
            (_, ArgClass::Exact(t)) => {
                !self.tysys.type_table.borrow().contains_type_param(*t)
                    && self.class_admits(*t, outer)
            }
            // An integer literal admits the float types too, so its set is the
            // wider of the two.
            (ArgClass::IntLit, ArgClass::FloatLit) => true,
            _ => false,
        }
    }

    /// A resolved type's class: exact when closed, its head when only the head
    /// is known, open when neither. The single funnel every rule returns
    /// through, so "`Exact` means closed" holds in one place.
    ///
    /// A type carrying an unsolved inference hole is *not* closed even though
    /// it names a constructor: `let Some(b) = opt` binds `b` at `?` until the
    /// argument position pins it.
    pub(super) fn class_of_type(&self, type_id: TypeId) -> ArgClass {
        if type_id == TypeTable::UNKNOWN || type_id == TypeTable::ERROR {
            return ArgClass::Opaque(OpaqueReason::Unresolved);
        }
        let open = self.tysys.type_table.borrow().contains_type_param(type_id)
            || self.type_has_infer_hole(type_id);
        if !open {
            return ArgClass::Exact(type_id);
        }
        let tt = self.tysys.type_table.borrow();
        match tt.get(type_id) {
            ResolvedType::Struct {
                def: StructDef::Decl(_),
                ..
            }
            | ResolvedType::Variant { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Tuple(_) => ArgClass::Head(tt.fq_base_type_name(type_id)),
            _ => ArgClass::Opaque(OpaqueReason::Inference),
        }
    }

    /// The class of a written type — a cast target, which is the documented
    /// escape from an ambiguous call, so it must handle generic spellings.
    fn synth_type(&mut self, ty: &ast::Type) -> ArgClass {
        let resolved = self.resolve_type(ty);
        self.class_of_type(resolved)
    }

    /// A named struct literal's type: exact for a non-generic struct the table
    /// has interned, its head for a generic one — `Pair { … }` elaborates to
    /// `Pair<i32, i64>`, and the declaration's own `TypeId` is not that type.
    /// A name that is not a known type resolves to nothing, so it claims no
    /// head either.
    fn synth_named_type(&self, site: Option<ast::AstId>) -> ArgClass {
        let Some(def) = self.decl_key_at(site) else {
            return ArgClass::Opaque(OpaqueReason::Unresolved);
        };
        if let Some(primitive) = TypeTable::primitive_of_decl(self.tysys.resolutions.defs(), def) {
            return ArgClass::Exact(primitive);
        }
        let generic = self
            .lookup_struct_fields_of_decl(def)
            .is_some_and(|info| !info.type_param_type_ids.is_empty());
        if generic {
            return ArgClass::Head(FqTypeName::of_head(self.tysys.resolutions.defs(), def));
        }
        let found = self
            .tysys
            .type_table
            .borrow()
            .find_struct_type(StructDef::Decl(def));
        if let Some(type_id) = found {
            return self.class_of_type(type_id);
        }
        if self.tysys.resolutions.defs().kind(def).is_type() {
            return ArgClass::Head(FqTypeName::of_head(self.tysys.resolutions.defs(), def));
        }
        ArgClass::Opaque(OpaqueReason::Unresolved)
    }
}

impl TypeSystem {
    /// The callee identity of a plain `name(…)` call, read off its own
    /// reference site. A variant constructor, a static path or an effect
    /// operation names no function there and is left to the expected type.
    fn synth_callee_ref(&self, ident: &ast::IdentExpr) -> Option<CalleeRef> {
        if ident.name.contains("::") {
            return None;
        }
        Some(self.callee_of(self.free_function_at(ident.id)?))
    }

    /// Whether `param`'s slots can be filled to make it `arg`. Structural, since a
    /// base name drops arguments: `Holder<T, T>` spells like `Holder<i32, String>`.
    fn slots_fill_param_to(&self, param: TypeId, arg: TypeId) -> bool {
        let mut bindings = IndexMap::default();
        unify(&self.type_table, param, arg, &mut bindings);
        let filled = self
            .type_table
            .borrow_mut()
            .replace_subterms(param, &bindings);
        param_takes(&self.type_table.borrow(), filled, arg)
    }

    /// How an argument's class reads in a diagnostic — the reason-chain step
    /// that says what this argument contributed to selection.
    pub(super) fn describe_arg_class(&self, class: &ArgClass) -> String {
        let tt = self.type_table.borrow();
        match class {
            ArgClass::Exact(t) => format!("has type `{}`", tt.name(*t)),
            ArgClass::Head(head) => format!(
                "is a `{}` whose type arguments are not pinned here",
                head.to_display()
            ),
            ArgClass::IntLit => {
                "is an integer literal, which admits every numeric parameter".to_string()
            }
            ArgClass::FloatLit => {
                "is a float literal, which admits every float parameter".to_string()
            }
            ArgClass::StrLit => {
                "is a string literal, which admits `String` and its newtypes".to_string()
            }
            ArgClass::Literal(t) => format!(
                "is a `{}` literal, which admits its own type and a type converting it",
                tt.name(*t)
            ),
            ArgClass::BytesLit => {
                "is a byte-string literal, which admits `List<u8>` and its newtypes".to_string()
            }
            ArgClass::NullLit => {
                "is `null`, which admits every `Option` and its newtypes".to_string()
            }
            ArgClass::Opaque(OpaqueReason::Closure) => {
                "is a closure, so the parameter is what would type it".to_string()
            }
            ArgClass::Opaque(OpaqueReason::CompoundLiteral) => {
                "is a compound literal, so the parameter is what would type it".to_string()
            }
            ArgClass::Opaque(OpaqueReason::Inference) => {
                "has a type that depends on inference here, so it admits every candidate"
                    .to_string()
            }
            ArgClass::Opaque(OpaqueReason::Unresolved) => {
                "did not resolve, so it admits every candidate".to_string()
            }
        }
    }
}
