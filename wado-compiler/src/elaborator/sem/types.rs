//! [`TypeAnnotations`] — the per-[`crate::ast::AstId`] *decisions* the body walk
//! made and [`super::super::reify`] reads in lieu of re-running inference:
//! resolved types, dispatch targets, coercions, desugar tags, generic
//! instantiations, capture tables. Facts derivable from the AST alone belong on
//! [`crate::ast_index::AstIndex`], decl-level ones on [`super::decls::ModuleDecls`].

use crate::ast::{self, AstId, Expr};
use crate::builtin_facts::BuiltinFacts;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::elaborator::sig;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    DEFAULT_SITE_FILE, DEFAULT_SITE_FUNCTION, DEFAULT_SITE_LINE, DeclaredHead, FqTraitName,
    FqTypeName, LocalMethodName, Receiver,
};
use crate::tir;
use crate::tir::{EffectRef, FunctionRef, ResolvedType, TirEffectOp, TirTypeParam, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Method-dispatch decision for a [`crate::ast::MethodCallExpr`]:
/// `function_ref` is the resolved target, so reify emits the call without
/// re-running trait lookup or mangling, and `self_kind` plus its impl
/// ([`impl_self_layers`]) are what `adjust_receiver_for_self_kind` needs.
/// Short-circuiting paths leave no
/// entry: they rewrite the call into a shape reify reads off the receiver type.
#[derive(Clone)]
pub(crate) struct MethodDispatch {
    /// The declaration dispatch selected. Per-walk, unlike the use→def edge the
    /// spelled name records: a tuple `for-of` body walks one node per element.
    pub(crate) method_def: Option<DefId>,
    pub(crate) function_ref: FunctionRef,
    pub(crate) self_kind: ast::SelfKind,
    /// True when the method is the referent's, reached through the reference
    /// a newtype wraps (`type H = &mut T`): the receiver passes that
    /// reference, not one taken to the newtype.
    pub(crate) through_referent: bool,
    /// Per-argument `is_mut` flag off the dispatched method's own signature.
    /// Reify zips this with the reified argument exprs to build
    /// [`crate::tir::CallArg`]s with the same `is_mut` shape annotate produced.
    pub(crate) param_is_mut: Vec<bool>,
    /// Each parameter's name and default expression, in declaration order;
    /// `None` for a required parameter. The name is what a later default
    /// naming this parameter (`fn f(w, h = w)`) is keyed by.
    pub(crate) param_defaults: Vec<(String, Option<Expr>)>,
    /// The parameter types with this call's type arguments substituted in.
    /// A default is reified against the type of the parameter it fills, which
    /// is the only place a settled variadic pack is written down.
    pub(crate) param_types: Vec<TypeId>,
    /// The resolved method's return [`TypeId`] — the authoritative result
    /// type of the call. Reify uses this for the call's
    /// `type_id` rather than the per-`AstId` `expression_types` entry,
    /// which can carry a stale/wrong type for the call site (a unit
    /// method whose `expression_types` slot was recorded as another
    /// type makes reify emit a spurious `drop` of a value-less call →
    /// Wasm stack underflow).
    pub(crate) return_type: TypeId,
    /// Method-level type args for the call node, explicit turbofish and
    /// inference-recovered alike; the monomorphizer keys off this to queue
    /// `Struct^Trait::method<Args>` instances. Kept separate from
    /// `function_ref.monomorph_info.method_type_args`, which the blanket-impl
    /// branch leaves empty even for a turbofish call.
    pub(crate) method_type_args: Vec<TypeId>,
    /// Where the method takes `self` by value and reads it out of what a
    /// receiver reference points to, a copyable value reached through a
    /// `&mut`: the call would act on a copy, where the `&mut` names the value
    /// itself.
    pub(crate) self_copied_out: Option<SelfCopiedOut>,
    /// The pending selection this call waits on, whose dispatch the body's
    /// sweep writes over `method_def` and `function_ref`.
    pub(crate) selection: Option<usize>,
}

/// A by-value `self` read out of a `&mut` to a copyable value.
#[derive(Clone, Debug)]
pub(crate) struct SelfCopiedOut {
    pub(crate) method: String,
    /// The receiver as written, a reference.
    pub(crate) receiver: TypeId,
    pub(crate) at: Span,
}

/// Which sub-coercion [`super::super::Elaborator::try_coerce`] applied at
/// a given expression site.
///
/// The variant is what `reify` needs to pick the same lowering
/// path without re-checking expected-type compatibility; the target type
/// comes alongside on [`CoercionChoice`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoercionKind {
    /// `42 → i64`, `1.0 → f32`, `0xff_ff_ff_ff → u32`, etc.
    NumericLiteral,
    /// `null → Option<T>` for some unwrapped `T`.
    NullToOption,
    /// A string, template, `bool` or `char` literal retagged as a newtype
    /// over its type.
    LiteralNewtype,
    /// A `b"..."` / `#include_bytes` byte literal (default type `ByteList`)
    /// retagged as another type whose ultimate base is `List<u8>` — e.g.
    /// `let x: List<u8> = b"..."`. Free: the repr is identical either way.
    BytesNewtype,
    /// A closure literal retagged as a newtype over its fn-type.
    ClosureToFnNewtype,
    /// An unnamed struct literal or a tuple literal built as the struct or
    /// tuple a newtype wraps.
    CompositeNewtype,
    /// A sequence literal built through `From<Array<E>>` (`List` and
    /// user-defined sequence types).
    TupleToSequence,
    /// A key-value literal built through `From<Array<[K, V]>>`.
    StructToMap,
}

/// Coercion decision recorded for an expression that
/// [`super::super::Elaborator::try_coerce`] adapted into its expected
/// type. See [`CoercionKind`] for the variants.
#[derive(Clone)]
pub(crate) struct CoercionChoice {
    pub(crate) kind: CoercionKind,
    pub(crate) target_type: TypeId,
}

/// A call argument converting to the `&ListView<T>` parameter `view`: the
/// argument dereferenced `depth` times holds `answering`, the type whose
/// `ListArg<T>` impl answers.
#[derive(Clone)]
pub(crate) struct ListViewConversion {
    pub(crate) view: TypeId,
    pub(crate) depth: usize,
    pub(crate) answering: TypeId,
}

/// The maps one walk of a body records, keyed by the node's `AstId`, named
/// once: the struct, its lens, the split, the count and reify's `ann_*`
/// accessors are all generated from this list, so a map added here is peeled
/// per element, swept, and read through the overlays without a second list to
/// keep in step. A fact whose value can differ between the elements a tuple
/// `for-of` unrolls belongs here and nowhere else.
macro_rules! with_body_facts {
    ($m:ident) => {
        $m! {
            /// Resolved [`TypeId`] per local binding, keyed by its defining
            /// [`AstId`] and recorded alongside `local_symbols`. LSP inlay
            /// hints read it so `let x = 1` renders `: i32` without reaching
            /// into TIR. A tuple-`for-of` body rebinds one pattern `AstId` to
            /// a different type per element.
            ann_local_type => local_types: $crate::tir::TypeId,
            /// Resolved [`TypeId`] for every expression visited by
            /// [`super::super::Elaborator::resolve_expr`], keyed by the
            /// expression's [`AstId`]. Populated unconditionally at the end of
            /// the resolver wrapper so every sub-expression — including
            /// operands of binary ops, call arguments, and block trailing
            /// values — leaves an entry. Reify reads this map to set
            /// `TirExpr::type_id` without re-running type inference; LSP hover
            /// may also consult it directly.
            ann_recorded_expression_type => expression_types: $crate::tir::TypeId,
            /// Method-dispatch decisions recorded for each AST
            /// [`crate::ast::MethodCallExpr`] visited by the body walk, keyed
            /// by the call expression's [`AstId`]. See [`MethodDispatch`] for
            /// the data shape and the recording contract.
            ann_method_dispatch => method_dispatch: $crate::elaborator::sem::types::MethodDispatch,
            /// Coercion decisions recorded for each expression that
            /// [`super::super::Elaborator::try_coerce`] adapted into its
            /// expected type, keyed by the source-expression's [`AstId`].
            /// Expressions that did not need coercion (the resolved type
            /// already matched the expected type, or no `expected_type` was
            /// supplied) leave no entry. See [`CoercionChoice`] /
            /// [`CoercionKind`] for the variants.
            ann_coercions => coercions: $crate::elaborator::sem::types::CoercionChoice,
            /// How a call argument converts to the `&ListView<T>` parameter it
            /// meets, keyed by the argument's [`AstId`]. `expression_types`
            /// keeps the argument's own type, which is what reify builds the
            /// value at. See [`ListViewConversion`].
            ann_list_view_conversions => list_view_conversions: $crate::elaborator::sem::types::ListViewConversion,
            /// The slot a value meets where its type holds, or may yet hold, an
            /// `Option<!>`, keyed by the value's [`AstId`]. Reify rebuilds the
            /// value as the slot's type where that holds an `Option<T>` there.
            ann_widenings => widenings: $crate::tir::TypeId,
            /// Desugar-kind tag for each TIR-direct rewrite site (assert,
            /// matches, comparison chain, for-of, while, compound assignment),
            /// keyed by the enclosing AST node's [`AstId`]. See [`DesugarKind`].
            ann_desugars => desugars: $crate::elaborator::sem::types::DesugarKind,
            /// Where a call whose callee is a value rather than a named
            /// function reads that value from, keyed by the call's [`AstId`].
            /// A call of a named function, a method, or a variant constructor
            /// leaves no entry. See [`IndirectCallee`].
            ann_indirect_callee => indirect_callees: $crate::elaborator::sem::types::IndirectCallee,
            /// Generic instantiations decided by inference at call /
            /// construction sites. Keyed by the call expression's, struct
            /// literal's, or variant-ctor's [`AstId`]. Recorded by
            /// `record_generic_instantiation*` (call.rs / expr.rs / stmt.rs).
            /// See [`GenericInstantiation`].
            ann_generic_instantiations => generic_instantiations: $crate::elaborator::sem::types::GenericInstantiation,
            /// Capture analysis result for each closure expression. Keyed by
            /// the [`crate::ast::ClosureExpr`]'s [`AstId`]. See
            /// [`ClosureCaptureInfo`].
            ann_closure_captures => closure_captures: $crate::elaborator::sem::types::ClosureCaptureInfo,
            /// Resolved (type-arg-substituted) parameter types for a free /
            /// imported function call, keyed by the call expression's
            /// [`AstId`]. Reify uses these to drive per-argument expected
            /// types — chiefly so a closure-literal argument coerced to a
            /// `fn`-typed (or `fn`-newtype) parameter sees the function
            /// signature, inferring unannotated closure params and producing
            /// the functor specialization the call site needs.
            ann_call_param_types => call_param_types: Vec<$crate::tir::TypeId>,
            /// Power-assert capture-slot map for each assert statement. Keyed
            /// by the [`crate::ast::AssertStmt`]'s [`AstId`]. See
            /// [`AssertCaptureInfo`].
            ann_assert_captures => assert_captures: $crate::elaborator::sem::types::AssertCaptureInfo,
            /// For-of iterator dispatch decisions for the `IntoIterator` path,
            /// keyed by the [`crate::ast::ForOfStmt`]'s [`AstId`]. Tuple and
            /// variadic paths are tagged via [`DesugarKind`] alone and leave
            /// no entry here. See [`ForOfIteratorInfo`].
            ann_for_of_iterator => for_of_iterator: $crate::elaborator::sem::types::ForOfIteratorInfo,
            /// For-of loops over `&mut` that walk by index, keyed by the
            /// [`crate::ast::ForOfStmt`]'s [`AstId`]. See [`ForOfIndexWalk`].
            ann_for_of_index_walk => for_of_index_walks: $crate::elaborator::sem::types::ForOfIndexWalk,
            /// Operator-dispatch decisions for binary / index expressions that
            /// the elaborator lowered to a trait method call. Keyed by the
            /// [`crate::ast::BinaryExpr`]'s or [`crate::ast::IndexExpr`]'s
            /// [`AstId`]. Absence of an entry means the elaborator emitted a
            /// native [`crate::tir::TirExprKind::Binary`] /
            /// [`crate::tir::TirExprKind::Index`] for this expression. See
            /// [`OperatorDispatch`].
            ann_operator_dispatch => operator_dispatch: $crate::elaborator::sem::types::OperatorDispatch,
            /// Handler-binding resolution facts, keyed by the
            /// [`crate::ast::EffectHandlerBinding`]'s [`AstId`]. Carries the
            /// list of effects this binding installs (one per element for
            /// explicit form; many for bundled form where the handler value's
            /// type implements multiple effects), plus the shared
            /// `bundle_group` id for the bundled case. Reify reads this to
            /// enumerate the expanded `TirHandlerBinding`s without re-running
            /// `collect_effect_impls_for_type`.
            ann_handler_bindings => handler_bindings: $crate::elaborator::sem::types::HandlerBindingFacts,
            /// Resolved static-method call dispatch (`Type::method(args)` /
            /// `builtin::fn(args)`), keyed by the [`crate::ast::CallExpr`]'s
            /// [`AstId`]: the resolved [`crate::tir::FunctionRef`] plus the
            /// per-arg `is_mut` flags drained from the looked-up signature, so
            /// reify rebuilds the `Call` without `locate_static_method_impl`
            /// or the trait-impl index.
            ann_static_method_dispatch => static_method_dispatch: $crate::elaborator::sem::types::StaticMethodDispatch,
            /// The `From<Array<E>>` a `[e0, e1, …]` literal coerces through,
            /// keyed by the `Expr::TupleLiteral`'s [`AstId`]. The impl-lookup
            /// decisions behind it are not reproducible from the AST alone,
            /// so reify reads them here.
            ann_sequence_coercions => sequence_coercions: $crate::elaborator::sem::types::SequenceCoercionFacts,
            /// The `From<Array<[K, V]>>` a `{ k: v, … }` literal coerces
            /// through, keyed by the `Expr::StructLiteral`'s [`AstId`].
            /// Counterpart to `sequence_coercions`.
            ann_key_value_coercions => key_value_coercions: $crate::elaborator::sem::types::KeyValueCoercionFacts,
            /// The `From` a literal element converts through to reach its
            /// slot's type, keyed by the element expression's [`AstId`] — `1`
            /// becoming a `Value::Int` inside `[1, "x"] as List<Value>`.
            /// Implicit conversion is confined to a literal position (WEP
            /// 2026-08-24), so only elements the elaborator saw as literals
            /// leave an entry.
            ann_literal_conversions => literal_conversions: $crate::elaborator::sem::types::LiteralConversion,
            /// The `From<T>::from` call a `?` converts its error through,
            /// keyed by the `?` expression's [`AstId`]. See [`FromCallFacts`].
            ann_from_call_facts => from_call_facts: $crate::elaborator::sem::types::FromCallFacts,
            /// `IndexAssign` dispatch for `arr[i] = v` and `arr[i] OP= v`,
            /// keyed by the *inner* [`crate::ast::IndexExpr`]'s [`AstId`] and
            /// recorded in `assign_to_target` so both shapes feed one map. The
            /// read-side `IndexValue` / `Index` dispatch cohabits under the
            /// same key in `operator_dispatch`, via different traits.
            ann_index_assign_dispatch => index_assign_dispatch: $crate::elaborator::sem::types::OperatorDispatch,
            /// `IndexSwap` dispatch for a transposition within one container,
            /// keyed by the destructuring assignment's [`AstId`].
            ann_index_swap_dispatch => index_swap_dispatch: $crate::elaborator::sem::types::OperatorDispatch,
            /// Resolved `let x: T = …` whole-pattern annotation, keyed by the
            /// `LetStmt`'s `AstId`. A simple binding also has it in
            /// `local_types`, but a destructuring pattern's binding ids carry
            /// per-element types, leaving the whole-pattern annotation
            /// nowhere else to land.
            ann_let_annotated_type => let_annotated_types: $crate::tir::TypeId,
            /// The type a type pattern (`p: T`) ascribes, keyed by the
            /// pattern's [`AstId`] — the `LetStmt`'s for a `let … else`.
            ann_pattern_ascription => pattern_ascriptions: $crate::tir::TypeId,
            /// The element a range's context expected, which typed its
            /// endpoints, keyed by the [`crate::ast::RangeExpr`]'s [`AstId`]: a
            /// numeric type, or the variable standing for one until it is
            /// swept. No entry where the context expected neither.
            ann_range_element_hint => range_element_hints: $crate::tir::TypeId,
            /// The declaration holding the case a case path constructs, through
            /// any newtype its prefix names: `Some(x)`, `Self::Some`, `ns::V::C`.
            ann_case_owner => case_owners: $crate::defs::DefId,
            /// The anonymous type a tagged template literal denotes, keyed
            /// by the [`crate::ast::TaggedTemplateExpr`]'s [`AstId`]. The
            /// tag call's own facts sit under the same key in
            /// `static_method_dispatch` / `generic_instantiations`, as a
            /// call's would.
            ann_tagged_template => tagged_templates: $crate::tir::TypeId,
            /// The case a `builtin::wrap_in_case` call builds, keyed by the
            /// call's [`AstId`]: the one whose payload is the call's `P`.
            ann_wrapped_case => wrapped_cases: u32,
            /// The defaults a call or a struct literal leaves out, keyed by
            /// its [`AstId`]: what it settled for the holder calls reify emits.
            ann_default_site => default_sites: $crate::elaborator::sem::types::DefaultSite,
        }
    };
}
pub(crate) use with_body_facts;

macro_rules! define_body_facts {
    ($($(#[$doc:meta])* $accessor:ident => $name:ident : $val:ty),+ $(,)?) => {
        /// The facts one walk of a body records. The module's own walk fills
        /// one; a tuple `for-of` body, walked once per element, peels each
        /// element's entries off into another ([`BodyFacts::split_off`]).
        /// See [`with_body_facts`] for the membership rule.
        #[derive(Default, Clone)]
        pub(crate) struct BodyFacts {
            $($(#[$doc])* pub(crate) $name: IndexMap<AstId, $val>,)+
        }

        /// The length of every [`BodyFacts`] map, snapshotted before a walk
        /// whose entries are to be peeled off afterwards.
        #[derive(Clone, Copy)]
        pub(crate) struct BodyFactsLens {
            $($name: usize,)+
        }

        impl BodyFacts {
            pub(crate) fn lens(&self) -> BodyFactsLens {
                BodyFactsLens {
                    $($name: self.$name.len(),)+
                }
            }

            /// Peel the entries recorded since `base` off the tail of each
            /// map, truncating each back to `base` so the next unrolled
            /// element records from a clean slate; `IndexMap::split_off` does
            /// both in one step. The truncation is what keeps a
            /// conditionally-recorded entry of one element from lingering
            /// into the next.
            pub(crate) fn split_off(&mut self, base: BodyFactsLens) -> BodyFacts {
                BodyFacts {
                    $($name: self.$name.split_off(base.$name),)+
                }
            }

            /// Put back what [`Self::split_off`] peeled off.
            pub(crate) fn append(&mut self, tail: BodyFacts) {
                $(self.$name.extend(tail.$name);)+
            }

            #[cfg(debug_assertions)]
            pub(crate) fn fact_count(&self) -> usize {
                0 $(+ self.$name.len())+
            }
        }
    };
}
with_body_facts!(define_body_facts);

/// Per-`AstId` annotations recorded by the body walk: the [`BodyFacts`] of the
/// module's own walk, the overlays a tuple `for-of` peeled off them, and the
/// facts a declaration records once. Derefs to its own body facts, so a
/// recorder writes `types.<map>` whichever group holds the map.
#[derive(Default, Clone)]
pub(crate) struct TypeAnnotations {
    pub(crate) body: BodyFacts,
    /// Per-element overlays for compile-time-unrolled tuple `for-of` loops: one
    /// outer entry per *instantiation* in walk order (a nested for-of is
    /// instantiated once per outer element), one inner [`BodyFacts`] per tuple
    /// element. The body has fixed `AstId`s resolved once per element, so
    /// without the overlay only the last element's facts would survive.
    pub(crate) tuple_overlays: IndexMap<AstId, Vec<Vec<BodyFacts>>>,
    /// Impl-block resolution facts keyed by the [`crate::ast::ImplBlock`]'s
    /// [`AstId`] — resolved `Self` type, canonical and mangled trait reference,
    /// projected type-param list, associated-type bindings, and the handler /
    /// ref-impl flags. See [`ImplFacts`]. Recorded in the `Item::Impl` arm,
    /// read by `reify_impl`.
    pub(crate) impl_facts: IndexMap<AstId, ImplFacts>,
    /// Resolved `with` clause per function / method declaration. The body walk
    /// resolves it while the effect parameters are still in scope and stashes
    /// the result here, so reify drops the `Vec<EffectRef>` straight into
    /// [`crate::tir::TirFunction::effects`] — it has no
    /// `current_effect_param_decls` scope to redo the lookup faithfully.
    pub(crate) function_effects: IndexMap<AstId, Vec<EffectRef>>,
    /// The result `task return` delivers, per `async` function / method, keyed
    /// by [`AstId`]. Reify sets `TirFunction::task_return_type` from it, so
    /// resource-store inference sees the `Response` in a `Result<Response, _>`.
    /// The name-keyed `function_return_types` cannot serve: a later
    /// registration of the same name overwrites it.
    pub(crate) function_task_returns: IndexMap<AstId, TypeId>,
    /// Impl-level type parameters as `Elaborator::resolve_method` (the
    /// battle-tested original path) computed them, keyed per impl-method
    /// `AstId`. Reify reads this instead of recomputing the
    /// impl-type-param scheme with its own logic — the single source of truth
    /// for the scheme is the elaborator. Reify reads it only for
    /// explicitly-written methods (unique key); default-method bodies land
    /// under their owning module.
    pub(crate) method_impl_type_params: IndexMap<AstId, Vec<TirTypeParam>>,
    /// Resolved parameter types per function/method `AstId`, in declaration
    /// order (for impl methods, including the receiver `&self` → `&Self`), as
    /// `resolve_function` / `resolve_method` resolved them. Reify reads these
    /// instead of re-resolving each param.
    pub(crate) fn_param_types: IndexMap<AstId, Vec<tir::TypeId>>,
    /// The `affine` binders a function/method body, or a struct's field
    /// defaults, see, per the declaration's `AstId`, by type: what the move
    /// check and reify treat as move-only there.
    pub(crate) decl_affine_params: IndexMap<AstId, Vec<tir::TypeId>>,
    /// Resolved return type per function/method `AstId`.
    /// Reify reads it instead of re-resolving the return annotation.
    pub(crate) fn_return_types: IndexMap<AstId, tir::TypeId>,
    /// What each function's / method's declaration attributes state, per its
    /// `AstId`, checked against the signature they name.
    pub(crate) fn_declared_attrs: IndexMap<AstId, DeclaredAttrs>,
    /// Each `#[param]` global's build input, per the global's `AstId`.
    pub(crate) global_params: IndexMap<AstId, tir::ParamSpec>,
    /// Resolved operation signatures per effect / resource decl `AstId`
    /// (params, return type, `cm` name), as the body walk resolved them
    /// with the decl's type-param / `Self` scope in place. Reify reads these
    /// instead of re-resolving the op signatures itself.
    pub(crate) effect_ops: IndexMap<AstId, Vec<TirEffectOp>>,
    /// TIR type params per declaration `AstId` (function, method, struct,
    /// variant), with each `default` resolved while the decl's type-param scope
    /// was alive (so a default referencing an earlier param resolves
    /// correctly). Effect params are filtered out and indices are dense.
    /// Reify reads these instead of re-projecting / re-resolving them after
    /// its own scope is torn down. `AstId` is dense per module across all
    /// item kinds, so function and decl entries never collide.
    pub(crate) decl_type_params: IndexMap<AstId, Vec<TirTypeParam>>,
    /// The holder of each parameter or field default, keyed by the default's
    /// expression: the signature its declaration's walk typed it with.
    pub(crate) default_holders: IndexMap<AstId, DefaultHolderSig>,
    /// The type pack a spread operand's static call is made on
    /// (`..F::method()`), keyed by the spread's inner expression. Only the
    /// scope that wrote `F` can say it is a pack rather than a plain type
    /// param, so the body walk answers and reify reads.
    pub(crate) pack_spread_subjects: IndexMap<AstId, TypeId>,
    /// Per-impl-method mangled / display names as `resolve_method` computed
    /// them (`MethodName::format_local(struct_name, trait_name, method_name)`
    /// and the trait-omitted display form). Reify reads these instead of
    /// re-running `format_local` against the impl facts' `struct_name`.
    pub(crate) method_names: IndexMap<AstId, MethodNames>,
    /// Resolved field types per struct decl, in declaration order. Unlike
    /// `tysys.data.struct_fields`, these follow `pub use` re-export chains.
    pub(crate) struct_field_types: IndexMap<AstId, Vec<tir::TypeId>>,
    /// Place classification for each identifier that resolves to one — local,
    /// `&mut`-deref-capture, or global — so `assign_to_target` can validate
    /// l-values and global mutability without reading the now-placeholder
    /// resolved `target.kind`. An ident resolving to a function, variant, enum,
    /// flags or constant leaves no entry and is not an l-value. Outside
    /// [`BodyFacts`] because an identifier's place does not depend on the
    /// element a tuple `for-of` binds, so the effect check reads one copy.
    pub(crate) assign_places: IndexMap<AstId, AssignPlace>,
    /// The patterns naming one float a rounding step can miss, as written,
    /// keyed by the span of the arm or statement holding them: what the
    /// `float_literal_pattern` lint reports, where no `allow` waives it.
    /// Outside [`BodyFacts`] because a pattern names the same float whichever
    /// element a tuple `for-of` binds.
    pub(crate) inexact_float_patterns: IndexMap<Span, IndexSet<String>>,
    /// Each destructuring assignment that keeps its desugaring, keyed by its
    /// span. One that is absent from every walk is an `index_swap`.
    pub(crate) destructuring_fallbacks: IndexMap<Span, FallbackSite>,
}

/// What a function's declaration attributes state: the facts a body-less one
/// declares with `#[storage]` and `#[side_effect]`, the parameters
/// `#[immediate]` names, the item `#[compiler_item]` names, and the items
/// `#[optimizer_callee]` is rewritten from.
#[derive(Clone)]
pub(crate) struct DeclaredAttrs {
    pub(crate) facts: Option<BuiltinFacts<String>>,
    pub(crate) immediates: Vec<String>,
    pub(crate) compiler_item: Option<CompilerItem>,
    pub(crate) optimizer_callee: Option<Vec<CompilerItem>>,
}

/// A destructuring assignment that keeps its desugaring, which copies each
/// value it reads (WEP: Destructuring Assignment § A fallback that makes a
/// value copy is reported, an affine one is an error).
#[derive(Clone, Debug)]
pub(crate) struct FallbackSite {
    /// Why, where the desugaring reports no error of its own.
    pub(crate) cause: Option<DestructuringFallback>,
    /// The right side's elements that read a target: the copies the fallback
    /// makes, and so the ones the cause is noted on.
    pub(crate) target_reads: Vec<Span>,
}

#[derive(Clone, Debug)]
pub(crate) enum DestructuringFallback {
    NotAPermutation,
    /// Every target is owned, so a copy survives only for a reference.
    ReferenceReadable,
    NotOwned,
    OtherContainer,
    UnplainIndex,
    ContainerNotLocal,
    Rebindable,
    NoIndexSwap {
        container: String,
        /// The key a read of the subscript selects, where one does.
        key: Option<String>,
    },
}

impl DestructuringFallback {
    pub(crate) fn note(&self) -> String {
        match self {
            Self::NotAPermutation => "the right side is not a permutation of the targets".into(),
            Self::ReferenceReadable => {
                "a reference to a target is readable after the statement".into()
            }
            Self::NotOwned => "a target is not owned, and the statement is not a \
                 transposition within one container"
                .into(),
            Self::OtherContainer => "the two subscripts name different containers, or one \
                 the compiler cannot show to be the same"
                .into(),
            Self::UnplainIndex => "an index is not a literal, a constant, a local, a field \
                 path from one, or arithmetic over them, or it reads the container"
                .into(),
            Self::ContainerNotLocal => "the container is not reached from a local".into(),
            Self::Rebindable => "an index reads a mutable global, an index local is \
                 referenced or captured, or a reference the container is reached through is \
                 held where something else may rebind it"
                .into(),
            Self::NoIndexSwap {
                container,
                key: None,
            } => {
                format!("`{container}` does not implement `IndexSwap`")
            }
            Self::NoIndexSwap {
                container,
                key: Some(key),
            } => format!("`{container}` does not implement `IndexSwap<{key}>`"),
        }
    }
}

impl std::ops::Deref for TypeAnnotations {
    type Target = BodyFacts;
    fn deref(&self) -> &BodyFacts {
        &self.body
    }
}

impl std::ops::DerefMut for TypeAnnotations {
    fn deref_mut(&mut self) -> &mut BodyFacts {
        &mut self.body
    }
}

/// Assignment-target place classification recorded for an identifier by
/// [`super::super::Elaborator::resolve_ident`]. See
/// [`TypeAnnotations::assign_places`].
#[derive(Clone)]
pub(crate) enum AssignPlace {
    /// A function-frame local — always a valid l-value.
    Local,
    /// A `&mut`-captured outer binding accessed through `*$ref` inside a
    /// closure body. Assignable iff the captured reference is `&mut T`
    /// (`through_mut_ref`); a shared-`&` capture is not assignable.
    DerefCapture { through_mut_ref: bool },
    /// A module global. Carries the resolved name (for the immutable-global
    /// diagnostic) and mutability so the assign path validates the write and
    /// projects the `GlobalVarSet`. The module source / original name needed
    /// to rebuild the `GlobalVarSet` are re-derived by reify from the AST, so
    /// they are not stored here.
    Global { name: String, mutable: bool },
}

impl BodyFacts {
    /// Every callee a dispatch decision in this walk names, as
    /// `(use site, declaration)` pairs.
    ///
    /// A pair is absent where no declaration backs the callee — an auto-derived
    /// `Eq` / `Ord`, a receiver that is a type parameter whose block
    /// monomorphization picks.
    fn dispatch_edges(&self) -> impl Iterator<Item = (AstId, DefId)> + '_ {
        let methods = self
            .method_dispatch
            .iter()
            .filter_map(|(id, d)| Some((*id, d.method_def?)));
        let statics = self
            .static_method_dispatch
            .iter()
            .filter_map(|(id, d)| Some((*id, d.method_def?)));
        let operators = self
            .operator_dispatch
            .iter()
            .chain(&self.index_assign_dispatch)
            .chain(&self.index_swap_dispatch)
            .filter_map(|(id, op)| Some((*id, op.method_def?)));
        let iterators = self
            .for_of_iterator
            .iter()
            .flat_map(|(id, info)| {
                [info.start.as_ref().and_then(|s| s.def), info.next_def]
                    .into_iter()
                    .flatten()
                    .map(move |def| (*id, def))
            })
            .chain(self.for_of_index_walks.iter().flat_map(|(id, walk)| {
                [walk.len.def, walk.read.method_def, walk.write.method_def]
                    .into_iter()
                    .flatten()
                    .map(move |def| (*id, def))
            }));
        let literals = self
            .literal_conversions
            .iter()
            .filter_map(|(id, conversion)| Some((id, &conversion.call.as_ref()?.callee)))
            .chain(
                self.sequence_coercions
                    .iter()
                    .map(|(id, facts)| (id, &facts.call.callee)),
            )
            // A `..base` member merges through `LiteralSpread`, a second callee
            // at the same site.
            .chain(self.key_value_coercions.iter().flat_map(|(id, facts)| {
                std::iter::once((id, &facts.call.callee))
                    .chain(facts.spread.as_ref().map(|spread| (id, spread)))
            }))
            .filter_map(|(id, callee)| Some((*id, callee.method_def?)));
        let conversions = self
            .from_call_facts
            .iter()
            .filter_map(|(id, facts)| Some((*id, facts.method_def?)));

        methods
            .chain(statics)
            .chain(operators)
            .chain(iterators)
            .chain(literals)
            .chain(conversions)
    }
}

impl TypeAnnotations {
    /// The module's own body facts, then every overlay a tuple `for-of`
    /// peeled off them.
    pub(crate) fn walks(&self) -> impl Iterator<Item = &BodyFacts> {
        std::iter::once(&self.body).chain(self.tuple_overlays.values().flatten().flatten())
    }

    /// Every value recorded for `id` in `map`: the module's own walk's first,
    /// then one per tuple `for-of` element whose walk reached the node.
    pub(crate) fn all<'a, V: 'a>(
        &'a self,
        map: fn(&BodyFacts) -> &IndexMap<AstId, V>,
        id: AstId,
    ) -> impl Iterator<Item = &'a V> + 'a {
        self.walks().filter_map(move |facts| map(facts).get(&id))
    }

    /// Every dispatch recorded for the call at `id`, one per walk that reached
    /// it. A checker must satisfy all of them: a tuple `for-of` body dispatches
    /// once per element, and one element's callee is not the others'.
    pub(crate) fn static_dispatches(
        &self,
        id: AstId,
    ) -> impl Iterator<Item = &StaticMethodDispatch> {
        self.all(|facts| &facts.static_method_dispatch, id)
    }

    /// Every callee a dispatch decision names, as `(use site, declaration)`
    /// pairs, over every walk — see [`BodyFacts::dispatch_edges`].
    pub(crate) fn dispatched_callees(&self) -> impl Iterator<Item = (AstId, DefId)> + '_ {
        self.walks().flat_map(BodyFacts::dispatch_edges)
    }

    /// The `impl <effect> for <handler>` blocks each handler binding installs.
    /// Apart from [`Self::dispatched_callees`] because the target is a block,
    /// not one method — the caller expands it through the declaration table.
    pub(crate) fn handler_impl_blocks(&self) -> impl Iterator<Item = (AstId, DefId)> + '_ {
        self.walks()
            .flat_map(|facts| facts.handler_bindings.iter())
            .flat_map(|(id, facts)| {
                facts
                    .effects
                    .iter()
                    .filter_map(move |effect| Some((*id, effect.impl_def?)))
            })
    }

    /// How many facts have been recorded, for the guard that a *query* left no
    /// trace. A count suffices: every recording grows one of these maps.
    #[cfg(debug_assertions)]
    pub(crate) fn fact_count(&self) -> usize {
        self.walks().map(BodyFacts::fact_count).sum::<usize>()
            + self.impl_facts.len()
            + self.function_effects.len()
            + self.function_task_returns.len()
            + self.method_impl_type_params.len()
            + self.fn_param_types.len()
            + self.decl_affine_params.len()
            + self.fn_return_types.len()
            + self.fn_declared_attrs.len()
            + self.global_params.len()
            + self.effect_ops.len()
            + self.decl_type_params.len()
            + self.default_holders.len()
            + self.pack_spread_subjects.len()
            + self.method_names.len()
            + self.struct_field_types.len()
            + self.assign_places.len()
    }
}

/// The defaults a site leaves out, and what it settled the type parameters of
/// their declaration to. Reify calls each default's holder with them.
#[derive(Clone)]
pub(crate) struct DefaultSite {
    pub(crate) span: Span,
    /// The module that wrote the defaults, whose facts hold their holders.
    pub(crate) home: ModuleSource,
    /// What `Self` stands for, where the declaration binds one.
    pub(crate) self_type: Option<TypeId>,
    /// Each parameter of the declaration's frame the site settled, by the
    /// declaration owning it and its name.
    pub(crate) settled: Vec<(DefId, String, TypeId)>,
    /// Each default left out, by its expression, with the type the site
    /// settled its parameter or field to.
    pub(crate) defaults: Vec<(AstId, TypeId)>,
}

impl DefaultSite {
    /// The type arguments a call of `holder` takes here, one per parameter it
    /// declares.
    pub(crate) fn holder_type_args(&self, holder: &DefaultHolderSig) -> Vec<TypeId> {
        (holder.type_params.iter())
            .map(|param| {
                self.settled_arg(param).unwrap_or_else(|| {
                    panic!(
                        "a site settles every parameter a default it leaves out reads, \
                         `mismatched_defaults` reporting one it leaves open; `{}` at {:?}",
                        param.name, self.span
                    )
                })
            })
            .collect()
    }

    /// The first parameter `holder` reads that this site leaves open: a bound
    /// writing no argument for it names no type.
    pub(crate) fn open_param<'h>(&self, holder: &'h DefaultHolderSig) -> Option<&'h str> {
        (holder.type_params.iter())
            .find(|param| self.settled_arg(param).is_none())
            .map(|param| param.name.as_str())
    }

    /// What this site settled `param` to.
    fn settled_arg(&self, param: &TirTypeParam) -> Option<TypeId> {
        if let Some(&(.., settled)) = (self.settled.iter())
            .find(|(owner, name, _)| *owner == param.id.owner && *name == param.name)
        {
            return Some(settled);
        }
        if param.name == "Self" {
            return self.self_type;
        }
        None
    }

    /// What a call of `holder` here returns: its declared type under the
    /// type arguments [`Self::holder_type_args`] gives it.
    pub(crate) fn holder_returns(
        &self,
        holder: &DefaultHolderSig,
        table: &mut TypeTable,
    ) -> TypeId {
        let subst = (holder.type_params.iter())
            .map(|param| param.id)
            .zip(self.holder_type_args(holder))
            .collect();
        table.substitute_type_params(holder.returns, &subst)
    }

    /// Whether a default returning `returns` stands for `expected` because
    /// `expected` is the newtype whose inherited static this site calls: the
    /// static's `Self` is the newtype, and its default the base value.
    pub(crate) fn stands_for_self(
        &self,
        expected: TypeId,
        returns: TypeId,
        table: &TypeTable,
    ) -> bool {
        self.self_type == Some(expected) && table.newtype_chain_holds(expected, returns)
    }
}

/// The parameters a located holder takes its caller's site in, `#file`'s,
/// `#line`'s and `#function`'s in that order, by name and type. A default's
/// walk binds them as locals, which a closure there captures by name.
pub(crate) fn site_params(table: &mut TypeTable) -> [(&'static str, TypeId); 3] {
    let string_type = table.make_compiler_struct(CompilerItem::String);
    [
        (DEFAULT_SITE_FILE, string_type),
        (DEFAULT_SITE_LINE, TypeTable::I32),
        (DEFAULT_SITE_FUNCTION, string_type),
    ]
}

/// The function a default is reified into once, which every site leaving the
/// argument out calls. See [`TypeAnnotations::default_holders`].
#[derive(Clone)]
pub(crate) struct DefaultHolderSig {
    pub(crate) name: String,
    /// The declaration the default belongs to.
    pub(crate) of: DefId,
    /// The parameter's or field's position in its declaration.
    pub(crate) index: u32,
    /// Every binder of the declaration's frame, in the order a site passes
    /// their arguments.
    pub(crate) type_params: Vec<TirTypeParam>,
    /// The names of the earlier parameters the default names, in declaration
    /// order, which the holder takes.
    pub(crate) named: Vec<String>,
    /// Whether the holder takes the site's location after them: written where
    /// the default holds a location literal or a call, which may reach one.
    pub(crate) located: bool,
    /// The type the default was checked against.
    pub(crate) returns: TypeId,
}

/// Mangled and display names for one impl method, as
/// `Elaborator::resolve_method` computes them. Display omits the trait
/// (`Struct::method`); mangled includes it
/// (`Struct^Trait::method`). See [`TypeAnnotations::method_names`].
#[derive(Clone)]
pub(crate) struct MethodNames {
    pub(crate) display: String,
    pub(crate) mangled: String,
}

/// The `From<T>::from` call a `?` converts its error through
/// (`expr.rs:resolve_question_mark_result`). Reify reads these to rebuild the
/// same `TirExprKind::Call` without re-walking loaded modules to find the
/// impl's home or re-mangling the method name.
#[derive(Clone)]
pub(crate) struct FromCallFacts {
    /// The `from` method the conversion calls: the impl's, or the trait's
    /// where the receiver is a type parameter.
    pub(crate) method_def: Option<DefId>,
    /// Module that hosts the `impl From<From> for Target` block, or the `?`'s
    /// own where the receiver is a type parameter.
    pub(crate) module_source: ModuleSource,
    /// The receiver the call's method name is built from.
    pub(crate) target_name: FqTypeName,
    /// Whether the receiver is a type parameter, which each instance's
    /// dispatch resolves: `F` in `fn f<F: From<E>>() -> Result<T, F>`.
    pub(crate) type_param_receiver: bool,
    /// The `From<…>` the callee's name carries: as the selected block writes
    /// it, or as the `?` asks it where no block is selected.
    pub(crate) trait_name: FqTraitName,
    /// The target's arguments at a generic block, which the callee's name
    /// carries; empty for a concrete one.
    pub(crate) receiver_args: Vec<TypeId>,
    /// What a generic block's instance is keyed by: `receiver_args`, or every
    /// slot where the trait arguments name one the target does not.
    pub(crate) impl_type_args: Vec<TypeId>,
}

/// The trait method a literal lowers to (WEP 2026-08-24): an
/// `impl From<Array<…>>`'s `from`, or an `impl LiteralSpread`'s `spread_literal`.
#[derive(Clone)]
pub(crate) struct LiteralCallee {
    /// The method the literal calls. A literal spells no name, so nothing else
    /// names it.
    pub(crate) method_def: Option<DefId>,
    /// The impl block declaring [`Self::method_def`].
    pub(crate) impl_def: Option<DefId>,
    /// Module that hosts the impl block.
    pub(crate) impl_module_source: ModuleSource,
    /// The trait as the impl block declares it — the spelling the method
    /// template is registered under, and what the mangled name discriminates
    /// on. A generic impl writes its own parameter here (`From<Array<T>>`), so
    /// it must not be rebuilt from the call's types.
    pub(crate) trait_name: FqTraitName,
    /// The target's base head name, fq (e.g. `core:prelude/list.wado/List`).
    pub(crate) target_base_name: FqTypeName,
    /// Type-arg `TypeId`s on the target (e.g. `[i32]` for `List<i32>`).
    pub(crate) type_arg_ids: Vec<tir::TypeId>,
    /// Type-arg names parallel to `type_arg_ids`, kept structured.
    pub(crate) type_arg_names: Vec<FqTypeName>,
    pub(crate) method: &'static str,
}

impl LiteralCallee {
    /// Recompute the names from the recorded `TypeId`s. They are a function of
    /// the types alone, so the body's sweep calls this once a solved
    /// inference variable changes one.
    pub(crate) fn remangle(&mut self, tt: &TypeTable) {
        self.type_arg_names = self
            .type_arg_ids
            .iter()
            .map(|&t| tt.fq_type_name_solved(t))
            .collect();
    }

    /// The called method, the target's arguments spelled in.
    pub(crate) fn method_info(&self) -> LocalMethodName {
        LocalMethodName::new(
            self.target_base_name.clone(),
            Some(self.trait_name.clone()),
            self.method.to_string(),
        )
        .with_struct_type_args(&self.type_arg_names)
    }
}

/// The `Output::from(value)` a literal, or one of its elements, lowers to.
#[derive(Clone)]
pub(crate) struct LiteralFromCall {
    /// What `from` receives: the `Array<…>` a literal materializes, or a
    /// leaf's own type where an element converts into its slot.
    pub(crate) from_type: tir::TypeId,
    /// What `from` returns. Equal to [`Self::from_type`] when the target is an
    /// `Array<E>` itself, which needs no conversion at all.
    pub(crate) output_type: tir::TypeId,
    pub(crate) callee: LiteralCallee,
}

/// How a scalar literal reaches its target: through the `From` of the first
/// link of the target's newtype chain that has one, or as itself where that
/// link is the literal's own type (`call` is `None`), the result cast back to
/// the target.
#[derive(Clone)]
pub(crate) struct LiteralConversion {
    /// The type the literal has without the conversion.
    pub(crate) literal_type: tir::TypeId,
    pub(crate) call: Option<LiteralFromCall>,
    pub(crate) newtype_cast_to: Option<tir::TypeId>,
}

/// The `From<Array<E>>` a `[e0, e1, …]` literal coerces through (WEP
/// 2026-08-24). See [`TypeAnnotations::sequence_coercions`].
#[derive(Clone)]
pub(crate) struct SequenceCoercionFacts {
    /// The type each element takes — `E`.
    pub(crate) element_type: tir::TypeId,
    /// When `Some`, the literal targets a newtype over the call's output type
    /// and reify casts the `from` result to it.
    pub(crate) newtype_cast_to: Option<tir::TypeId>,
    pub(crate) call: LiteralFromCall,
}

/// The `From<Array<[K, V]>>` a `{ k: v, … }` literal coerces through (WEP
/// 2026-08-24). See [`TypeAnnotations::key_value_coercions`].
#[derive(Clone)]
pub(crate) struct KeyValueCoercionFacts {
    /// `V` — the type each value takes.
    pub(crate) value_type: tir::TypeId,
    /// `[K, V]` — one entry of the array the literal materializes.
    pub(crate) pair_type: tir::TypeId,
    /// When `Some`, the literal targets a newtype over the call's output type
    /// and reify casts the `from` result to it.
    pub(crate) newtype_cast_to: Option<tir::TypeId>,
    pub(crate) call: LiteralFromCall,
    /// The merge a `..base` member lowers to; `None` when the literal has no
    /// spread.
    pub(crate) spread: Option<LiteralCallee>,
}

/// Static-method call dispatch decision. See
/// [`TypeAnnotations::static_method_dispatch`].
#[derive(Clone)]
pub(crate) struct StaticMethodDispatch {
    /// The declaration dispatch selected. A static call through a blanket
    /// (`Point::tag()` answered by `impl<T: Marker> Tag for T`) names it here
    /// and nowhere else.
    pub(crate) method_def: Option<DefId>,
    /// The resolved callee — `module_source`, mangled `name`,
    /// `method_info`, `monomorph_info` — as the elaborator constructed
    /// it after impl lookup and mangling.
    pub(crate) function_ref: tir::FunctionRef,
    /// Per-argument `is_mut` flag, from the callee's parameters. Reify zips it
    /// with the reified argument exprs to build [`crate::tir::CallArg`]s with
    /// the same `is_mut` shape annotate produced.
    pub(crate) param_is_mut: Vec<bool>,
    /// The exact `type_args` the production builder put on the resulting
    /// `TirExprKind::Call`. For a static method on a generic struct the
    /// impl (struct) type args live in `function_ref.monomorph_info`, so
    /// this list carries only the method-level type args (often empty);
    /// for a free generic function it carries the function's type args.
    /// Reify replays this verbatim instead of re-deriving from
    /// `generic_instantiations`, which would (wrongly) feed the impl args
    /// in as method-level type args and mangle `Container<i32>::make` as
    /// `Container::make<i32>`.
    pub(crate) type_args: Vec<tir::TypeId>,
    /// The callee's `(param_name, default_expr)` list in declaration order,
    /// used by reify to pad trailing arguments the call omitted. Empty when
    /// the method declares no defaults (or for variant / builtin dispatches).
    pub(crate) param_defaults: Vec<(String, Option<Expr>)>,
    /// The callee's resolved parameter types in declaration order, which reify
    /// needs to type a default it materializes — a default on a trait method
    /// has no body for annotate to walk, so nothing recorded its type.
    pub(crate) param_types: Vec<tir::TypeId>,
    /// The receiver is spelled as the first call-site argument — the
    /// trait-qualified (UFCS) shape `Trait::method(recv, …)` — so the
    /// arguments align with the callee's *full* parameter list including
    /// `self`. False for every ordinary static call, whose arguments start
    /// at the first value parameter. Consumers zipping parameters with
    /// arguments (effect parameter resolution) branch on this.
    pub(crate) self_in_args: bool,
}

/// What a call sees of its callee's parameters: the three lists it checks and
/// pads against, and whether the receiver leads them. One derivation, because a
/// site that counts `self` in one list and not another misreads every argument.
#[derive(Default)]
pub(crate) struct CalleeParams {
    pub(crate) param_is_mut: Vec<bool>,
    pub(crate) param_defaults: Vec<(String, Option<Expr>)>,
    pub(crate) param_types: Vec<TypeId>,
    pub(crate) self_in_args: bool,
    /// The module the defaults were written in: the declaring module, or the
    /// trait's for a method implementing one. `None` only where no signature
    /// answered, which leaves no default to resolve.
    pub(crate) defaults_module: Option<ModuleSource>,
}

impl CalleeParams {
    /// The qualified spelling, the only one reaching here, writes the receiver
    /// as the first argument, so every list leads with an entry for it where
    /// the callee declares one: never omitted, hence no default, and `mut`
    /// exactly when the method takes `&mut self`.
    ///
    /// `sig` is `None` for a callee no signature lookup answers — a trait static
    /// on a primitive receiver, say. The lists are empty and a consumer reads
    /// the call's own arguments instead.
    pub(crate) fn of_signature(sig: Option<&sig::MethodSig>) -> Self {
        let Some(sig) = sig else {
            return Self::default();
        };
        let receiver = sig.self_kind != ast::SelfKind::None;
        Self {
            param_is_mut: receiver
                .then(|| sig.self_kind == ast::SelfKind::MutRef)
                .into_iter()
                .chain(sig::Param::is_mut_flags(&sig.params))
                .collect(),
            param_defaults: receiver
                .then(|| ("self".to_string(), None))
                .into_iter()
                .chain(sig::Param::named_defaults(&sig.params))
                .collect(),
            // Whole list: it leads with the receiver exactly where the callee
            // declares one, which is exactly where the spelling writes one.
            param_types: sig.decl.param_types.clone(),
            self_in_args: receiver,
            defaults_module: Some(sig.defaults_module.clone()),
        }
    }
}

impl StaticMethodDispatch {
    /// The dispatch a call records, from the same [`CalleeParams`] its site
    /// checked against, so the recorded fact says what the call was built to.
    pub(crate) fn of_params(
        method_def: Option<DefId>,
        function_ref: FunctionRef,
        type_args: Vec<TypeId>,
        params: CalleeParams,
    ) -> Self {
        Self {
            method_def,
            function_ref,
            type_args,
            param_is_mut: params.param_is_mut,
            param_defaults: params.param_defaults,
            param_types: params.param_types,
            self_in_args: params.self_in_args,
        }
    }
}

/// Generic-instantiation decision at a call, struct-literal, or
/// variant-construction site. `type_args` holds the concrete type per generic
/// parameter in declaration order, `instance_type` the resulting
/// instance's id or the call's monomorphic target — recorded together so
/// reify drops into the TIR slot without re-running `make_generic_instance`.
#[derive(Clone)]
pub(crate) struct GenericInstantiation {
    pub(crate) type_args: Vec<TypeId>,
    pub(crate) instance_type: TypeId,
    /// Mangled name the body walk computed, which reify writes onto the TIR
    /// node (`StructLiteral::struct_name`, `Call::FuncRef::name`, ...).
    /// `None` for sites that don't carry a mangled name (e.g. when the
    /// instantiation is recorded purely for type-arg replay).
    ///
    /// Recording it here lets reify drop its own `mangle_generic_name`
    /// reconstruction at struct-literal / call sites — the parity-bug
    /// class WEP 2026-05-26 §"Reify — mechanical" calls out (`type_name(t)`
    /// drift between annotate and reify) goes away by construction.
    pub(crate) mangled_name: Option<String>,
    /// True for an anonymous composition (`{ ..a, ..b }`): reify projects the
    /// union fields from the spread bases instead of the explicit fields alone.
    pub(crate) is_union: bool,
}

/// A single mutating outer-binding captured by a closure. The closure
/// pre-pass materialises a
/// `let $ref_<var_name> = &mut <var_name>;` in the outer scope before
/// opening the closure body; reify replays the same `add_local` at the
/// same point. The fields below carry every value the replay needs.
#[derive(Clone)]
pub(crate) struct MutCapture {
    /// Original outer-binding name (the source-level identifier).
    pub(crate) var_name: String,
    /// Synthesised reference binding name (`$ref_<var_name>`).
    pub(crate) ref_name: String,
    /// `TypeId` of the inner value (`T`).
    pub(crate) inner_type: TypeId,
    /// `TypeId` of the mut-ref (`&mut T`).
    pub(crate) ref_type: TypeId,
}

/// One entry in the closure's capture list: the binding it holds and the type
/// annotate settled on, which hole inference may still substitute into.
#[derive(Clone)]
pub(crate) struct CaptureEntry {
    pub(crate) name: String,
    pub(crate) type_id: TypeId,
}

/// What [`super::super::Elaborator::resolve_closure`] settles for reify and the
/// effect checker: the capture analysis, and the types the closure was checked
/// against.
/// Keyed by the closure expression's [`AstId`] in
/// [`TypeAnnotations::closure_captures`].
#[derive(Clone)]
pub(crate) struct ClosureCaptureInfo {
    /// Mut-captures the outer scope must materialise before the closure
    /// body opens, in declaration order. Reify replays each as
    /// `let $ref_<var> = &mut <var>;`.
    pub(crate) mut_captures: Vec<MutCapture>,
    /// Final capture list the closure surfaces to its caller, in the
    /// order `FunctionContext::get_captures` produced.
    pub(crate) captures: Vec<CaptureEntry>,
    /// True when any capture mutates its outer binding. Drives the
    /// `fn mut(...)` vs `fn(...)` choice at the closure type.
    pub(crate) is_mutating: bool,
    /// The `|…| -> Type` annotation, resolved in the scope the closure was
    /// written in. `None` when the closure declares no return type.
    ///
    /// `Self` and `Self::Item` mean something only in that scope, so this is
    /// the answer — reify re-resolving the annotation has no `Self` bound and
    /// would disagree with what the caller was type-checked against.
    pub(crate) declared_return: Option<TypeId>,
    /// The closure's return type, as its `fn` type states it.
    pub(crate) return_type: TypeId,
    /// The closure's row: a variable, which the effect check writes its
    /// solution back over.
    pub(crate) effects: Vec<EffectRef>,
}

/// One power-assert capture slot — a sub-expression of the assert
/// condition that the [`super::super::assert::CaptureScanner`] flagged
/// for capture so the panic template can quote its value.
#[derive(Clone)]
pub(crate) struct AssertSlot {
    /// The flagged sub-expression's [`AstId`].
    pub(crate) ast_id: AstId,
    /// The user-facing label the panic template uses for this slot.
    pub(crate) capture_label: String,
    /// A short-circuit can skip this operand, so it is captured where it sits
    /// and renders `<not evaluated>` when the run stopped before it.
    pub(crate) conditional: bool,
    /// A binding the failure branch can re-read, so the slot needs none of its
    /// own — straight-line code makes the read exact.
    pub(crate) is_place: bool,
    /// Bound ahead of the condition rather than where the operand sits — sound
    /// only while all that precedes it is bound too. Its scope then covers the
    /// failure branch as well.
    pub(crate) hoisted: bool,
}

/// Power-assert capture map recorded by
/// [`super::super::Elaborator::desugar_assert`]. Reify walks the
/// condition AST and consults `slots` to decide which sub-expressions
/// become `let $vK = …;` (slots whose AST evaporated during
/// resolution stay unbound and are skipped by the template).
#[derive(Clone)]
pub(crate) struct AssertCaptureInfo {
    /// The condition as source, quoted on the failure's `condition:` line.
    pub(crate) condition_source: String,
    /// 1-based line of the `assert`.
    pub(crate) line: u32,
    pub(crate) slots: Vec<AssertSlot>,
}

/// Handler-binding resolution facts recorded once per
/// [`crate::ast::EffectHandlerBinding`] at annotate time. Reify
/// reads this entry to enumerate the
/// `TirHandlerBinding`s without re-running
/// `collect_effect_impls_for_type` or the explicit-form
/// `trait_env` validation.
#[derive(Clone)]
pub(crate) struct HandlerBindingFacts {
    /// One entry per effect this binding installs. For the
    /// explicit form (`Effect => handler_expr`) this is a
    /// single element; for the bundled form
    /// (`with handler_expr do { ... }`) one element per effect
    /// the handler value's type implements.
    pub(crate) effects: Vec<HandlerEffectEntry>,
    /// Shared `bundle_group` id when this binding came from a
    /// bundled clause. `None` for the explicit form. Reify
    /// writes this onto every emitted `TirHandlerBinding`'s
    /// `bundle_group` field so dispatch synthesis allocates one
    /// shared `$h_<bundle>` local across all the effects this
    /// bundled clause installs.
    pub(crate) bundle_group: Option<u32>,
    /// The handler value's underlying type after reference
    /// peeling. Reify writes this onto every emitted
    /// `TirHandlerBinding`'s `handler_type` field so codegen
    /// routes to the right `impl E for T` methods.
    pub(crate) handler_type: TypeId,
}

/// One effect a handler binding installs. Mirrors the per-effect
/// component the elaborator computes inside
/// `resolve_explicit_handler_binding` /
/// `resolve_bundled_handler_binding`.
#[derive(Clone)]
pub(crate) struct HandlerEffectEntry {
    /// The `impl <effect> for <handler>` block this binding installs — the only
    /// thing naming the methods dispatch synthesis routes operations to.
    pub(crate) impl_def: Option<DefId>,
    pub(crate) effect: DeclaredHead,
    pub(crate) trait_type_args: Vec<TypeId>,
}

/// Impl-block resolution facts recorded once per `impl` block at
/// annotate time. Reify reads this entry
/// keyed by the [`crate::ast::ImplBlock`]'s [`AstId`] and uses
/// every field verbatim — no re-resolution of the impl target,
/// the trait reference, the type params, or the associated
/// types happens inside `reify_impl`.
#[derive(Clone)]
pub(crate) struct ImplFacts {
    /// The trait this block implements, named by the module that declares it
    /// and carrying the header's type arguments (`Stream<u8>`) — `None` for an
    /// inherent impl. Lives on `FunctionRef::method_info`'s `trait_name`.
    ///
    /// The declaration and the instantiated spelling travel together, so two
    /// modules' same-named traits stay apart in the `trait_env` dispatch
    /// indices and in the method mangle alike.
    pub(crate) trait_name: Option<FqTraitName>,
    /// Concrete `TypeId`s of the trait/resource type arguments at the
    /// impl site (`impl Future<i32> for …` → `[i32]`; `impl<T> Stream<T>`
    /// → the impl's `TypeParam` id). Written onto each method's
    /// `LocalMethodName::trait_type_args`, and the instantiation the
    /// effect-dispatch synthesis builds a generic effect's infrastructure for.
    pub(crate) trait_type_args: Vec<tir::TypeId>,
    /// True iff the impl target is `&T` / `&mut T`, whose `&self` holds two
    /// layers over the pointee.
    pub(crate) is_ref_impl: bool,
    /// Mangled struct name the elaborator feeds into
    /// [`crate::name::MethodName::format_local`] when naming the impl's methods.
    /// Reify reads it verbatim rather than rebuilding it from [`Self::self_type`],
    /// which would mean re-encoding the `&` / `&mut` / tuple cases and the
    /// `&T`-blanket carve-out that `get_type_name` already handles.
    pub(crate) struct_name: FqTypeName,
    /// The impl target's typed receiver, decided from the AST type at record
    /// time (`Receiver::Ref` for `&T` / `&mut T`, `Receiver::Type` otherwise).
    /// Reify builds the method's `LocalMethodName` from this so a ref impl's
    /// receiver stays typed end-to-end — no string is re-inspected to recover
    /// the `&` shape. `head_key()` reproduces [`Self::struct_name`].
    pub(crate) receiver: Receiver,
    /// Per-instantiation owner name (`"List<u8>"`) when this impl is a fully
    /// concrete generic instantiation (`impl List<u8>`, `impl Tag for
    /// List<u8>`) — `None` otherwise. Reify names such methods
    /// `List<u8>::method` and emits them as standalone concrete functions
    /// (no impl type params, no monomorphization). Computed AST-side (with
    /// declared impl type params excluded) so it agrees with method dispatch's
    /// `from_concrete_impl`, regardless of how `self_type` resolved a param
    /// that happens to be named like a known type.
    pub(crate) concrete_owner: Option<FqTypeName>,
}

/// Operator-dispatch decision recorded when the elaborator lowers a binary
/// or index expression to a trait method call. Reify checks this map before
/// falling back to the native [`crate::tir::TirExprKind::Binary`] /
/// [`crate::tir::TirExprKind::Index`] path.
#[derive(Clone)]
pub(crate) struct OperatorDispatch {
    /// The trait method to dispatch to. Carries the impl block's
    /// module source, mangled name, and `LocalMethodName` metadata
    /// the elaborator already populated.
    pub(crate) function_ref: FunctionRef,
    /// The declaration the dispatch selected.
    pub(crate) method_def: Option<DefId>,
    /// Self-kind of the trait method's receiver, which reify feeds with
    /// [`impl_self_layers`] into `adjust_receiver_for_self_kind`.
    pub(crate) self_kind: ast::SelfKind,
    /// Per-argument flag: `true` when the operator's trait parameter
    /// is declared as `&T` / `&mut T` and reify must wrap the
    /// argument in `Unary { Ref }` / `Unary { MutRef }` before
    /// passing it. Indexed in the same order the elaborator's
    /// argument-walk produces (LHS-first for binary; the lone index
    /// for `IndexExpr`).
    pub(crate) arg_ref_wraps: Vec<bool>,
    /// Return type the elaborator resolved for the method call. Pinned
    /// here so reify reads it without re-running impl-table lookups.
    pub(crate) return_type: TypeId,
    /// `true` when reify must wrap the method call in an outer
    /// `Unary { Deref }` — the `Index` trait returns `&Output`, so
    /// `expr[i]` lowers to `*expr.index(i)`. `IndexValue` and the
    /// arithmetic/comparison operator dispatches return the value
    /// directly and set this `false`. Recorded explicitly because the
    /// return-type shape alone is ambiguous: an `IndexValue` whose
    /// `Output` is itself a reference (`List<&i32>::index_value` →
    /// `&i32`) would otherwise be mistaken for the `Index` shape and
    /// double-dereferenced.
    pub(crate) needs_deref: bool,
}

impl OperatorDispatch {
    /// Whether the answering impl is written for a reference (`impl Eq for
    /// &T`).
    pub(crate) fn is_ref_impl(&self) -> bool {
        self.function_ref
            .method_info
            .as_ref()
            .is_some_and(|info| info.ref_receiver().is_some())
    }
}

/// How many references the `Self` of the impl `func` belongs to holds over
/// `receiver`'s pointee: a value's impl none, but the ones a cell's own impl's
/// `Self` is (the cell's and any its `T` holds), one for `&X`'s, and every one
/// `receiver` holds for a blanket `&T`'s, whose `T` takes the rest.
pub(crate) fn impl_self_layers(
    func: &FunctionRef,
    receiver: TypeId,
    type_table: &TypeTable,
) -> usize {
    match func.method_info.as_ref().map(|info| &info.receiver) {
        None => 0,
        Some(Receiver::Type(_)) if dispatched_on_cell(func, receiver, type_table) => {
            type_table.spelled_ref_depth(type_table.peel_spelled_refs(receiver))
        }
        Some(Receiver::Type(_)) => 0,
        Some(Receiver::RefTo(..)) => 1,
        Some(Receiver::Ref(_)) => type_table.spelled_ref_depth(receiver),
    }
}

/// Whether `func` is an impl written for the cell `receiver` reaches, or for a
/// newtype on the way down to it: the cell's own method rather than one of
/// what it holds.
pub(crate) fn dispatched_on_cell(
    func: &FunctionRef,
    receiver: TypeId,
    type_table: &TypeTable,
) -> bool {
    let Some(written) = func.method_info.as_ref().map(|info| &info.receiver) else {
        return false;
    };
    let mut link = type_table.peel_spelled_refs(receiver);
    if !type_table.is_cell(link) {
        return false;
    }
    loop {
        if *written == type_table.impl_receiver_key(link) {
            return true;
        }
        if matches!(type_table.get(link), ResolvedType::Shared(_)) {
            return false;
        }
        link = type_table
            .link_below(link)
            .expect("a cell's chain ends at it");
    }
}

/// Whether `func` is an impl written for the newtype over a reference that
/// `receiver` is, or for a newtype on its chain above the reference.
pub(crate) fn dispatched_on_newtype(
    func: &FunctionRef,
    receiver: TypeId,
    type_table: &TypeTable,
) -> bool {
    let Some(written) = func.method_info.as_ref().map(|info| &info.receiver) else {
        return false;
    };
    let mut link = receiver;
    while let ResolvedType::Newtype { base_type, .. } = *type_table.get(link) {
        if *written == type_table.impl_receiver_key(link) {
            return true;
        }
        link = base_type;
    }
    false
}

/// How a loop reaches the iterator a place holds, each turn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InPlaceWalk {
    /// Through the `&mut` taken of the place once, before the first turn.
    Held,
    /// By a `next` on the place itself, the reference it is reached through
    /// read once: a variable, or a type that is not `RefMut`, whose `&mut`
    /// lasts one turn.
    EachTurn,
}

/// `for x of expr` iterator dispatch result.
/// Recorded only on the iterator path (`DesugarKind::ForOfIterator`);
/// tuple and variadic paths don't dispatch, so they don't record here.
///
/// Its `FunctionRef`s are the same dispatch targets the elaborator
/// resolved through `resolve_method_call_with(method_id: None,
/// call_id: None)`, captured here so reify emits the synthetic calls
/// without re-dispatching.
#[derive(Clone)]
pub(crate) struct ForOfIteratorInfo {
    /// What the loop walks the operand as: a cell is walked as the `&mut` it
    /// is stored as, unless it is an iterator of its own.
    pub(crate) operand_type: TypeId,
    /// The call that turns the operand into what the loop walks. `None` where
    /// the loop walks the operand as it stands: an iterator.
    pub(crate) start: Option<ForOfStart>,
    /// How the loop advances an iterator in a place, so a `break` leaves it
    /// where the loop stopped. `None` where the operand is no such place.
    pub(crate) in_place: Option<InPlaceWalk>,
    /// The `next` declaration dispatch chose. The loop spells no method name,
    /// so nothing else names it.
    pub(crate) next_def: Option<DefId>,
    /// Resolved `Iterator::next` dispatch target.
    pub(crate) next: FunctionRef,
    /// Receiver-adjustment kind for the `.next()` call.
    pub(crate) next_self_kind: ast::SelfKind,
    /// The parameters of `next` past its receiver, with their defaults: a
    /// `ForOf` state's own `next` may declare one, which the loop fills.
    pub(crate) next_params: Vec<(String, Option<Expr>)>,
    /// Item type — what the loop variable is bound to. Reify uses this
    /// to type-annotate the synthesised `let <var> = …;`.
    pub(crate) item_type: TypeId,
    /// Iterator type: what `start` returns, or the operand's own type.
    /// Reify uses this to type the synthesised iterator local
    /// `let mut $iter_N: <iter_type> = …;` without re-running
    /// method dispatch.
    pub(crate) iter_type: TypeId,
}

/// A `for let v of &mut xs` that walks `xs` by index, its element read into a
/// temp each turn and assigned back when the turn ends (WEP: Writable
/// References).
#[derive(Clone)]
pub(crate) struct ForOfIndexWalk {
    pub(crate) len: ForOfStart,
    pub(crate) read: OperatorDispatch,
    pub(crate) write: OperatorDispatch,
    /// What the loop variable binds: `&mut` of the element.
    pub(crate) item_type: TypeId,
}

/// A method call a for-of loop makes on what it walks: the
/// `IntoIterator::into_iter` or `ForOf::start` it opens with, or the `len` an
/// index walk reads.
#[derive(Clone)]
pub(crate) struct ForOfStart {
    /// The declaration dispatch chose.
    pub(crate) def: Option<DefId>,
    pub(crate) func: FunctionRef,
    /// Receiver-adjustment kind for the call.
    pub(crate) self_kind: ast::SelfKind,
}

/// Where a call reads its callee from, when that callee is a value and not a
/// named function. Reify builds the same indirect call from this tag instead of
/// asking the question a second time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndirectCallee {
    /// A local, parameter, or captured binding holding a `fn(...)` value.
    Binding,
    /// A global of `fn(...)` type, in this module or imported.
    Global,
    /// Any other expression of callable type — `arr[i](x)`, `(f.g)(x)`.
    Expr,
}

/// Which TIR-direct desugar path the body walk took at a source-level
/// rewrite site. The variants enumerate every surface form whose
/// lowering bypasses synthetic AST construction (see
/// `docs/compiler.md`); reify reads
/// this tag to pick the same expansion without re-deciding the shape.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesugarKind {
    /// `assert cond[, msg];` → power-assert capture + guard expansion.
    Assert,
    /// `expr matches { PATTERN }` → two-arm `match` expression.
    Matches,
    /// `a < b < c` → `(a < b) & (b < c)` with middle-term let bindings.
    /// Only recorded when the chain has 2+ comparisons (single
    /// comparisons collapse to a plain `Binary` and are not tagged).
    ComparisonChain,
    /// `for let v of tuple { body }` → unrolled body per element.
    ForOfTuple,
    /// `for let v of variadic_tuple { body }` → deferred `VariadicForOf`
    /// TIR node consumed by monomorphization.
    ForOfVariadic,
    /// `for let v of expr { body }` → `IntoIterator` / `next()` loop.
    /// Not recorded when the iterable fails the `IntoIterator` check.
    ForOfIterator,
    /// `for let v of expr { body }` over a `!` iterable → `expr;`. No value
    /// reaches the loop, so it never starts.
    ForOfNever,
    /// `for (init; cond; update) { body }` → labeled-block + loop with
    /// init, conditional break, body, update (the C-style for desugar).
    CStyleFor,
    /// `while cond { body }` → `loop { if !cond { break } body }`.
    While,
    /// `while let chain { body }` → let-chain `match` with break arm.
    WhileLetChain,
    /// `if let chain { … } else { … }` → let-chain `match` with the
    /// else block as the wildcard arm.
    IfLetChain,
    /// `x += y` (and other compound ops) → `x = x + y` style rewrite.
    CompoundAssign,
    /// `[a, b] = value` → `let [$da_0, $da_1] = value; a = $da_0; b = $da_1;`.
    DestructuringAssign,
    /// `T::from(x)` where `x` is already a `T` — the elaborator collapses
    /// the call to `x` itself. Reify reads this tag on the outer `Call`'s
    /// [`AstId`] and emits the inner argument's TIR directly, skipping the
    /// call construction.
    NewtypeFromCollapse,
    /// `Base::from(x)` where `Base` lies down the newtype chain of `x`'s
    /// type — the elaborator lowers to a `Cast` of the argument to the base.
    /// Reify reads this tag on the outer `Call`'s `AstId` and emits the same
    /// shape.
    NewtypeFromUnwrap,
    /// `Newtype::from(x)` where `x`'s type lies down `Newtype`'s chain — the
    /// elaborator lowers to a `Cast` of the argument to the newtype. Reify
    /// reads this tag on the outer `Call`'s `AstId` and emits the same shape.
    NewtypeFromWrap,
}
