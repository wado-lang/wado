// AST definitions for Wado

use crate::attribute::{
    ALLOW, AMBIENT, CM, CM_EXPORT, COVERAGE, EXPECT_TRAP, GENERATED, NO_PRELUDE, STDLIB, SYNOPSIS,
    TODO, UNAVAILABLE, WADO_HOST_BOUND, WASM_MODULE, WORKLOAD, WadoHost, timeout_seconds,
};
use std::borrow::Cow;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crate::canonical::{CanonicalIntrinsic, RESOURCE_DROP};
use crate::defs::DefId;
use crate::escape::escape_string;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::lexer::{LexError, WILDCARD};
use crate::name::{RefKind, UNIT_TYPE_NAME, namespaced_name, repeated_element};
use crate::path::is_cwd_relative;
use crate::token::{Delimiter, Quote, Span};

/// Identity of one `AstId` allocation space — one per parse. Each top-level
/// [`crate::parser::Parser`] draws a fresh one from a process-global counter and
/// stamps it into every id, so a full [`AstId`] is globally unique while
/// [`AstId::local`] stays dense per module; sub-parsers continue an existing
/// space. Ids identify a *parse* and never survive a re-parse.
/// [`crate::token::Span`] carries one too, which is what lets a span say which
/// text its offsets index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AstIdSpace(u32);

/// [`AstIdSpace::FRESH`], never the first allocated space: a default-constructed
/// [`crate::token::Span`] belongs to no parse.
impl Default for AstIdSpace {
    fn default() -> Self {
        Self::FRESH
    }
}

impl AstIdSpace {
    /// Space reserved for [`AstId::fresh`] transient ids, and for a
    /// [`crate::token::Span`] no parse produced. Never returned by
    /// [`Self::next`].
    pub const FRESH: Self = Self(u32::MAX);

    /// Allocate the next allocation space from the process-global counter.
    #[must_use]
    pub fn next() -> Self {
        use core::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let v = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(v != u32::MAX, "AstIdSpace counter exhausted");
        Self(v)
    }
}

/// Globally-unique identifier for a semantically-significant AST node: an
/// [`AstIdSpace`] plus a module-local dense index assigned in DFS order. Spaces
/// differ per module, so a per-node fact map keys by bare `AstId` without
/// collision. Ordering is `(space, local)` — ids within a module order by
/// allocation, which parser rollback and [`crate::comment::TriviaMap`] rely on.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AstId {
    space: AstIdSpace,
    local: u32,
}

impl std::fmt::Debug for AstId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AstId({}:{})", self.space.0, self.local)
    }
}

impl AstId {
    /// Build an id in `space` with the given dense `local` index. Callers are
    /// the parser, [`Module::alloc_ast_id`], and tests; everything else
    /// should treat ids as opaque.
    #[must_use]
    pub fn new(space: AstIdSpace, local: u32) -> Self {
        Self { space, local }
    }

    /// The module-local dense index (`0..Module::ast_id_count()` for nodes in
    /// a module tree).
    #[must_use]
    pub fn local(self) -> u32 {
        self.local
    }

    /// The allocation space this id was drawn from.
    #[must_use]
    pub fn space(self) -> AstIdSpace {
        self.space
    }

    /// Whether this id was minted by [`Self::fresh`] — a synthesized node that
    /// no module owns and no source position wrote. The resolution table is
    /// built from the modules, so it never answers for one, and a consumer
    /// asserting "every reference site is resolved" must exempt them.
    #[must_use]
    pub fn is_synthetic(self) -> bool {
        self.space == AstIdSpace::FRESH
    }

    /// A globally-unique `AstId` for a transient node never owned by a
    /// [`Module`] — synthesized `Type::Named` / `Type::Generic` operands for
    /// type-query functions, and test fixtures. It lives in the reserved
    /// `AstIdSpace::FRESH` space, so it never collides with a
    /// parser-allocated id (and must never become a fact / symbol key).
    #[must_use]
    pub fn fresh() -> Self {
        use core::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self::new(AstIdSpace::FRESH, NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Discriminator for the kind of AST node an [`AstPtr`] points to.
///
/// Mirrors the shape of `Item` and the named members reachable from items
/// (struct fields, enum/variant cases, params, etc.). Used to disambiguate
/// nodes that share a span (e.g. a single-field struct and its sole field
/// at the same opening brace position).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AstNodeKind {
    Function,
    Struct,
    Enum,
    Variant,
    Flags,
    Trait,
    Newtype,
    Effect,
    Global,
    Resource,
    World,
    Impl,
    Use,
    Test,
    TupleType,
    StructField,
    EnumCase,
    VariantCase,
    FlagsVariant,
    AssocTypeDecl,
    AssocConst,
    AssocTypeBinding,
    GenericParam,
    Param,
}

/// Position-resolvable pointer to an AST node.
///
/// Pairs an [`AstNodeKind`] with the source [`Span`] of the node. Two pointers
/// compare equal iff both halves match, which is sufficient as a stable
/// identity within a single module version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AstPtr {
    pub kind: AstNodeKind,
    pub span: Span,
}

/// The text a module was parsed from. Its `Debug` leaves the text out, so the
/// AST's says only what was parsed: two spellings of one program, such as a
/// source and its formatted form, read the same.
#[derive(Clone)]
struct SourceText(Arc<str>);

impl fmt::Debug for SourceText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SourceText(..)")
    }
}

/// A module's items, shared by every clone of one parse, so the compiles and
/// snapshots a parse serves hold one copy of it. A write through a clone takes
/// that clone a copy of its own first.
#[derive(Clone, Default)]
pub struct Items(Arc<Vec<Item>>);

impl Deref for Items {
    type Target = Vec<Item>;

    fn deref(&self) -> &Vec<Item> {
        &self.0
    }
}

impl DerefMut for Items {
    fn deref_mut(&mut self) -> &mut Vec<Item> {
        Arc::make_mut(&mut self.0)
    }
}

impl Items {
    /// Write out each bare pack an `impl` header holds. Items with none stay
    /// the shared parse.
    pub(crate) fn spell_out_bare_packs(&mut self) {
        let bare: Vec<usize> = (self.iter().enumerate())
            .filter(|(_, item)| matches!(item, Item::Impl(block) if block.has_bare_pack()))
            .map(|(at, _)| at)
            .collect();
        for at in bare {
            let Item::Impl(block) = &mut self[at] else {
                unreachable!("collected above")
            };
            block.spell_out_bare_packs();
        }
    }
}

impl From<Vec<Item>> for Items {
    fn from(items: Vec<Item>) -> Self {
        Self(Arc::new(items))
    }
}

impl<'a> IntoIterator for &'a Items {
    type Item = &'a Item;
    type IntoIter = std::slice::Iter<'a, Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut Items {
    type Item = &'a mut Item;
    type IntoIter = std::slice::IterMut<'a, Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.deref_mut().iter_mut()
    }
}

impl fmt::Debug for Items {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone)]
pub struct Module {
    /// The text parsed, which every span's byte offsets index. Empty for a
    /// module built from tokens or by hand.
    source: SourceText,
    pub items: Items,
    /// Inner attributes like `#![no_prelude]`
    pub inner_attributes: Vec<InnerAttribute>,
    /// Shebang line, if present (e.g., "#!/usr/bin/env wado").
    shebang: Option<String>,
    /// Content of the __DATA__ section, if present in the source file.
    /// This is available after parsing for tooling (test harnesses, IDEs).
    data_section: Option<String>,
    /// Paths referenced by `#include_str` and `#include_bytes` literals, collected during parsing,
    /// each with the span of its first reference.
    include_paths: IndexMap<String, Span>,
    /// The [`AstIdSpace`] this module's ids were allocated from (the parsing
    /// `Parser`'s space). [`Self::alloc_ast_id`] continues it.
    ast_id_space: AstIdSpace,
    /// Total number of [`AstId`]s allocated for this module during parsing.
    /// Id locals occupy the range `0..ast_id_count`.
    ast_id_count: u32,
    /// Span of every syntax error the parse recovered from, including
    /// block-internal ones that leave no `Item::Error`. Travels with the AST
    /// so `Semantics::is_complete` can refuse to treat a partial parse as
    /// complete, and reify can leave out the bodies they fall in.
    syntax_errors: Vec<Span>,
    /// Span of every token the parse read against its lexical class, in source
    /// order: an identifier read as a keyword (`test "…" { }`, `..trap`), or a
    /// keyword read as a name (`let type = 1`, `x.match`). Only the parse tells
    /// those two readings apart, so it records its own, and every other token's
    /// lexical class is its role. Read by `wado_lsp::semantic_tokens`.
    contextual_keywords: Vec<Span>,
    /// [`crate::lexer::LexResult::invalid_literals`], which count as syntax
    /// errors.
    invalid_literals: Vec<LexError>,
    /// The paths of each `internal(…)` modifier, by the id its
    /// [`Visibility::Within`] carries.
    path_scopes: PathScopes,
    /// The declaration each [`Self::decl_ident`] names, by the identifier's id.
    decl_refs: IndexMap<AstId, AstId>,
}

/// A module's `internal(…)` modifiers, by the id each one's
/// [`Visibility::Within`] carries.
pub type PathScopes = IndexMap<AstId, PathScope>;

/// The paths an `internal("./p", …)` modifier lists.
#[derive(Debug, Clone)]
pub struct PathScope {
    pub paths: Vec<ScopePath>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ScopePath {
    pub path: StrLit,
    pub span: Span,
}

/// Inner attribute like `#![no_prelude]`, `#![wasm_module("mem")]`, or
/// `#![generated(by = "tool", sources = ["path"])]`.
///
/// Arguments use the same `AttrArg` representation as outer attributes so that
/// key-value and key-array metadata (e.g. `by = "tool"`,
/// `sources = ["a.wit", "b.wit"]`) survive unparse/reformat.
#[derive(Debug, Clone)]
pub struct InnerAttribute {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub span: Span,
}

impl InnerAttribute {
    /// Find the first key = "value" argument with the given key.
    ///
    /// For `#![generated(by = "gale")]`, `attr.kv_value("by")` returns `Some("gale")`.
    /// Key = \[...\] array arguments are ignored — use [`Self::kv_array`] for those.
    pub fn kv_value(&self, key: &str) -> Option<&str> {
        self.args.iter().find_map(|arg| {
            if let AttrArg::KeyValue(k, v) = arg {
                if k == key { Some(v.as_str()) } else { None }
            } else {
                None
            }
        })
    }

    /// Find the first key = \["value", ...\] argument with the given key and
    /// return its values.
    ///
    /// For `#![generated(sources = ["a.wit", "b.wit"])]`,
    /// `attr.kv_array("sources")` returns the slice `["a.wit", "b.wit"]`.
    pub fn kv_array(&self, key: &str) -> Option<&[StrLit]> {
        self.args.iter().find_map(|arg| {
            if let AttrArg::KeyArray(k, vs) = arg {
                if k == key { Some(vs.as_slice()) } else { None }
            } else {
                None
            }
        })
    }
}

impl Module {
    /// Creates a new module with the given items and no data section.
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            source: SourceText(Arc::from("")),
            items: items.into(),
            inner_attributes: Vec::new(),
            shebang: None,
            data_section: None,
            include_paths: IndexMap::default(),
            ast_id_space: AstIdSpace::next(),
            ast_id_count: 0,
            syntax_errors: Vec::new(),
            contextual_keywords: Vec::new(),
            invalid_literals: Vec::new(),
            path_scopes: IndexMap::default(),
            decl_refs: IndexMap::default(),
        }
    }

    /// Creates a new module with the given items, shebang, and data section.
    pub fn with_metadata(
        source: Arc<str>,
        items: Vec<Item>,
        inner_attributes: Vec<InnerAttribute>,
        shebang: Option<String>,
        data_section: Option<String>,
        include_paths: IndexMap<String, Span>,
        ast_id_space: AstIdSpace,
        ast_id_count: u32,
        syntax_errors: Vec<Span>,
        contextual_keywords: Vec<Span>,
    ) -> Self {
        Self {
            source: SourceText(source),
            items: items.into(),
            inner_attributes,
            shebang,
            data_section,
            include_paths,
            ast_id_space,
            ast_id_count,
            syntax_errors,
            contextual_keywords,
            invalid_literals: Vec::new(),
            path_scopes: IndexMap::default(),
            decl_refs: IndexMap::default(),
        }
    }

    pub fn invalid_literals(&self) -> &[LexError] {
        &self.invalid_literals
    }

    pub fn path_scopes(&self) -> &PathScopes {
        &self.path_scopes
    }

    pub(crate) fn add_path_scopes(&mut self, scopes: PathScopes) {
        for (id, scope) in scopes {
            let previous = self.path_scopes.insert(id, scope);
            assert!(previous.is_none(), "a scope's id is allocated once");
        }
    }

    pub(crate) fn set_invalid_literals(&mut self, errors: Vec<LexError>) {
        self.invalid_literals = errors;
    }

    pub fn source(&self) -> &str {
        &self.source.0
    }

    /// Span of every token this module's parse read against its lexical class:
    /// an identifier read as a keyword, or a keyword read as a name. `self` and
    /// `Self` count as keywords, so one naming a member is among them.
    pub fn contextual_keywords(&self) -> &[Span] {
        &self.contextual_keywords
    }

    /// True if parsing recovered from one or more syntax errors, or the source
    /// holds a literal whose text denotes no value.
    pub fn has_syntax_errors(&self) -> bool {
        self.syntax_error_spans().next().is_some()
    }

    /// Where each syntax error [`Self::has_syntax_errors`] counts stands.
    pub fn syntax_error_spans(&self) -> impl Iterator<Item = &Span> {
        (self.syntax_errors.iter()).chain(self.invalid_literals.iter().map(|e| &e.span))
    }

    /// The [`AstIdSpace`] this module's ids live in.
    pub fn ast_id_space(&self) -> AstIdSpace {
        self.ast_id_space
    }

    /// Returns the total number of [`AstId`]s allocated for this module.
    /// Id locals occupy `0..ast_id_count()`.
    pub fn ast_id_count(&self) -> u32 {
        self.ast_id_count
    }

    /// Allocate a fresh dense [`AstId`] at the end of this module's range, for
    /// post-parse synthesis injecting a node into [`Self::items`]. Prefer it
    /// over [`AstId::fresh`] for anything entering a module tree: that mints
    /// into the reserved transient space, outside this dense range, where
    /// machinery keyed on the range cannot find it.
    #[must_use]
    pub fn alloc_ast_id(&mut self) -> AstId {
        let id = AstId::new(self.ast_id_space, self.ast_id_count);
        self.ast_id_count += 1;
        id
    }

    /// An identifier naming `decl`, for code the compiler writes into this
    /// module. It means that declaration whatever the module's scope holds; its
    /// spelling is only for a reader.
    #[must_use]
    pub fn decl_ident(&mut self, decl: &NamedDecl, span: Span) -> Ident {
        let id = self.alloc_ast_id();
        self.decl_refs.insert(id, decl.id);
        Ident {
            id,
            name: decl.name.clone(),
            span,
        }
    }

    /// [`Self::decl_ident`] as a type position names it.
    #[must_use]
    pub fn decl_type(&mut self, decl: &NamedDecl, span: Span) -> Type {
        let named = self.decl_ident(decl, span);
        Type::Named(NamedType::new(named.id, named.name, span))
    }

    pub fn decl_refs(&self) -> &IndexMap<AstId, AstId> {
        &self.decl_refs
    }

    /// Return the [`Span`] of the AST node bearing the given [`AstId`].
    /// Returns `None` if no id-bearing node in this module has that id.
    pub fn span_of_ast_id(&self, target: AstId) -> Option<Span> {
        struct SpanFinder {
            target: AstId,
            result: Option<Span>,
        }
        impl AstVisitor<'_> for SpanFinder {
            fn visit_id(&mut self, id: AstId, span: Span) {
                if self.result.is_none() && id == self.target {
                    self.result = Some(span);
                }
            }
        }
        let mut finder = SpanFinder {
            target,
            result: None,
        };
        for item in &self.items {
            finder.visit_item(item);
            if finder.result.is_some() {
                break;
            }
        }
        finder.result
    }

    /// Find the top-level [`Item`] whose own `AstId` (i.e. [`Item::id`])
    /// equals `id`.
    ///
    /// Used to resolve an `AstId` recorded by an index (e.g.
    /// `TraitEnv::impl_headers`) back to its declaration, instead of a
    /// positional index into `items` that a reload could reorder. `id` must
    /// name a top-level item, not a nested node (field, method, case, …) —
    /// those have no entry here.
    pub fn item_by_id(&self, id: AstId) -> Option<&Item> {
        self.items.iter().find(|item| item.id() == id)
    }
}

/// Structural AST visitor, for id-based queries (LSP position lookup, density
/// checks) and scope-aware analyses. Every `visit_*` defaults to its free
/// `walk_*`, which recurses through the visitor's own methods, so an implementer
/// overrides only where its behaviour differs from plain traversal. `visit_id`
/// sees every [`AstId`] / [`Span`] pair, containers and leaves alike.
///
/// `'ast` is the tree's own lifetime, so a visitor may keep what it visits. One
/// that keeps nothing implements `AstVisitor<'_>` and writes its overrides with
/// elided lifetimes.
pub trait AstVisitor<'ast>: Sized {
    /// Invoked for every [`AstId`] emitted during traversal.
    ///
    /// Default is a no-op; an id-emitter overrides this to collect all ids,
    /// a scope-aware visitor leaves it as no-op and overrides the relevant
    /// `visit_*` methods instead.
    fn visit_id(&mut self, _id: AstId, _span: Span) {}

    /// A name that is a node of its own: a path's segment, an alias, a label.
    fn visit_ident(&mut self, ident: &'ast Ident) {
        self.visit_id(ident.id, ident.span);
    }

    /// A `with` clause's reference site, kept apart from [`Self::visit_id`]
    /// because it carries the effect name the site spells.
    fn visit_effect_name(&mut self, effect: &'ast EffectName) {
        self.visit_id(effect.id, effect.span);
    }

    /// `body`, the walk of a node carrying `attrs`: an item, a method, a `let`,
    /// a parameter, a field, a case, an associated type or constant. Overridable
    /// because an attribute such as `#[allow]` scopes to what the node encloses.
    fn visit_attributed(&mut self, attrs: &'ast [Attribute], body: impl FnOnce(&mut Self)) {
        walk_idents(self, ambient_names(attrs));
        body(self);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        walk_item(self, item);
    }

    fn visit_function(&mut self, func: &'ast Function) {
        walk_function(self, func);
    }

    /// A function's own parameter. Overridable because a scope-aware visitor
    /// binds each one after the default it writes, which cannot read it.
    fn visit_param(&mut self, param: &'ast Param) {
        walk_param(self, param);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        walk_block(self, block);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        walk_stmt(self, stmt);
    }

    fn visit_condition(&mut self, cond: &'ast Condition) {
        walk_condition(self, cond);
    }

    fn visit_match_expr(&mut self, m: &'ast MatchExpr) {
        walk_match_expr(self, m);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pat: &'ast Pattern) {
        walk_pattern(self, pat);
    }

    /// A declaration's type parameters. Overridable because a bound is a
    /// reference site and a visitor resolving one needs the bound itself, not
    /// just the id [`walk_generic_params`] emits.
    fn visit_generic_params(&mut self, params: &'ast [GenericParam]) {
        walk_generic_params(self, params);
    }

    /// Every list of trait bounds reaches a visitor here — a parameter's
    /// `<T: Trait>`, a trait's supertraits, an associated type's `type A:
    /// Trait`. They are the same kind of reference, so a visitor that answers
    /// for one answers for all three.
    fn visit_trait_bounds(&mut self, bounds: &'ast [TraitBound]) {
        walk_trait_bounds(self, bounds);
    }

    /// A generic associated type's own parameters, and `body` written where
    /// they are in scope. Overridable because a scope-aware visitor binds them
    /// for `body` alone.
    fn visit_assoc_type_params(
        &mut self,
        params: &'ast [GenericParam],
        body: impl FnOnce(&mut Self),
    ) {
        self.visit_generic_params(params);
        body(self);
    }

    fn visit_type(&mut self, ty: &'ast Type) {
        walk_type(self, ty);
    }

    /// An expression where a lend may be written: an argument, a scrutinee
    /// with an arm, a loop's iterable, a handler, what a projection yields.
    fn visit_lendable_expr(&mut self, expr: &'ast Expr) {
        self.visit_expr(expr);
    }

    /// A type where a lend may be written: a parameter's, or what a function
    /// returns.
    fn visit_lendable_type(&mut self, ty: &'ast Type) {
        self.visit_type(ty);
    }

    /// The value a struct literal gives a field.
    fn visit_field_value(&mut self, field: &'ast StructLiteralField) {
        self.visit_expr(&field.value);
    }
}

/// The head name a type spells, or `None` for a shape with no nameable head.
#[must_use]
pub fn type_head_name(ty: &Type) -> Option<&str> {
    match ty {
        Type::Named(n) => Some(n.name.as_str()),
        Type::Generic(g) => Some(g.name.as_str()),
        Type::NamespacedGeneric(g) => Some(g.name.as_str()),
        _ => None,
    }
}

/// Where a module declares a function. What a declaration there may leave out,
/// and what qualifies its name, follow from this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionSite<'a> {
    /// A module-level `fn`.
    Free,
    /// An `impl` method, under its type head where the head has a name.
    Impl(Option<&'a str>),
    /// A trait method.
    Trait(&'a str),
    /// An `interface` operation.
    Interface(&'a str),
    /// A `resource` method.
    Resource(&'a str),
}

impl<'a> FunctionSite<'a> {
    /// The name qualifying a declaration written here.
    #[must_use]
    pub fn owner(self) -> Option<&'a str> {
        match self {
            FunctionSite::Free => None,
            FunctionSite::Impl(owner) => owner,
            FunctionSite::Trait(owner)
            | FunctionSite::Interface(owner)
            | FunctionSite::Resource(owner) => Some(owner),
        }
    }

    /// Whether a declaration written here may carry `#[unavailable]`.
    /// See [WEP: Declared Absence](../../docs/wep-2026-09-13-declared-absence.md).
    #[must_use]
    pub fn allows_unavailable(self) -> bool {
        matches!(
            self,
            FunctionSite::Free
                | FunctionSite::Impl(_)
                | FunctionSite::Trait(_)
                | FunctionSite::Resource(_)
        )
    }

    /// Whether a declaration written here needs a body of its own. An
    /// operation of a trait, interface, or resource is a signature.
    #[must_use]
    pub fn needs_body(self) -> bool {
        matches!(self, FunctionSite::Free | FunctionSite::Impl(_))
    }
}

/// Call `f` for every function `module` declares, with the site declaring it.
pub fn for_each_function<'a>(
    module: &'a Module,
    mut f: impl FnMut(FunctionSite<'a>, &'a Function),
) {
    for item in &module.items {
        match item {
            Item::Function(func) => f(FunctionSite::Free, func),
            Item::Impl(block) => {
                let site = FunctionSite::Impl(type_head_name(&block.ty));
                for method in &block.methods {
                    f(site, method);
                }
            }
            Item::Trait(decl) => {
                for method in &decl.methods {
                    f(FunctionSite::Trait(&decl.name), method);
                }
            }
            Item::Interface(decl) => {
                for method in &decl.methods {
                    f(FunctionSite::Interface(&decl.name), method);
                }
            }
            Item::Resource(decl) => {
                for method in &decl.methods {
                    f(FunctionSite::Resource(&decl.name), method);
                }
            }
            Item::Use(_)
            | Item::Struct(_)
            | Item::Enum(_)
            | Item::Variant(_)
            | Item::Flags(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Error(_) => {}
        }
    }
}

/// Every attribute-carrying node is reached through
/// [`AstVisitor::visit_attributed`], once, by the walk of what contains it.
pub fn walk_item<'ast, V: AstVisitor<'ast>>(v: &mut V, item: &'ast Item) {
    v.visit_attributed(item.attrs(), |v| walk_item_contents(v, item));
}

/// What [`walk_item`] visits under the item's attributes.
pub fn walk_item_contents<'ast, V: AstVisitor<'ast>>(v: &mut V, item: &'ast Item) {
    match item {
        Item::Use(u) => {
            v.visit_id(u.id, u.span);
            v.visit_id(u.source_id, u.source_span);
            for it in &u.items {
                match it {
                    UseItem::Simple {
                        id,
                        name_span,
                        alias,
                        ..
                    } => {
                        v.visit_id(*id, *name_span);
                        walk_idents(v, alias);
                    }
                    UseItem::InterfaceFunctions {
                        id,
                        name_span,
                        functions,
                        ..
                    } => {
                        v.visit_id(*id, *name_span);
                        for function in functions {
                            v.visit_id(function.id, function.name_span);
                            walk_idents(v, &function.alias);
                        }
                    }
                    UseItem::Namespace(name) => v.visit_ident(name),
                    UseItem::Wildcard => {}
                }
            }
        }
        Item::Function(func) => v.visit_function(func),
        Item::Interface(e) => {
            v.visit_id(e.id, e.span);
            walk_methods(v, &e.methods);
        }
        Item::Struct(s) => {
            v.visit_id(s.id, s.span);
            v.visit_generic_params(&s.type_params);
            for field in &s.fields {
                v.visit_attributed(&field.attrs, |v| {
                    v.visit_id(field.id, field.span);
                    v.visit_type(&field.ty);
                    // A field default is an expression written here; see
                    // `walk_param`'s parameter defaults.
                    if let Some(default) = &field.default {
                        v.visit_expr(default);
                    }
                });
            }
        }
        Item::Enum(e) => {
            v.visit_id(e.id, e.span);
            v.visit_generic_params(&e.type_params);
            for case in &e.cases {
                v.visit_attributed(&case.attrs, |v| v.visit_id(case.id, case.span));
            }
        }
        Item::Variant(vr) => {
            v.visit_id(vr.id, vr.span);
            v.visit_generic_params(&vr.type_params);
            for case in &vr.cases {
                v.visit_attributed(&case.attrs, |v| {
                    v.visit_id(case.id, case.span);
                    if let Some(payload) = &case.payload {
                        v.visit_type(payload);
                    }
                });
            }
        }
        Item::Flags(fl) => {
            v.visit_id(fl.id, fl.span);
            for va in &fl.flags {
                v.visit_attributed(&va.attrs, |v| v.visit_id(va.id, va.span));
            }
        }
        Item::Newtype(n) => {
            v.visit_id(n.id, n.span);
            v.visit_generic_params(&n.type_params);
            v.visit_type(&n.ty);
        }
        Item::TupleTypeDecl(t) => {
            v.visit_id(t.id, t.span);
            v.visit_type(&t.head);
        }
        Item::BuiltinTypeDecl(d) => {
            v.visit_id(d.id, d.span);
            v.visit_generic_params(&d.type_params);
        }
        Item::Impl(i) => {
            v.visit_id(i.id, i.span);
            v.visit_generic_params(&i.type_params);
            if let Some(trait_ty) = &i.trait_type {
                v.visit_type(trait_ty);
            }
            v.visit_type(&i.ty);
            for binding in &i.associated_types {
                v.visit_attributed(&binding.attrs, |v| {
                    v.visit_id(binding.id, binding.span);
                    v.visit_assoc_type_params(&binding.type_params, |v| {
                        v.visit_type(&binding.ty);
                    });
                });
            }
            for c in &i.constants {
                v.visit_attributed(&c.attrs, |v| {
                    v.visit_id(c.id, c.span);
                    v.visit_type(&c.ty);
                    v.visit_expr(&c.value);
                });
            }
            walk_methods(v, &i.methods);
        }
        Item::Trait(t) => {
            v.visit_id(t.id, t.span);
            v.visit_generic_params(&t.type_params);
            v.visit_trait_bounds(&t.supertraits);
            if let TraitHead::Fixed { effects, .. } = &t.head {
                walk_effect_names(v, effects);
            }
            for assoc in &t.associated_types {
                v.visit_attributed(&assoc.attrs, |v| {
                    v.visit_id(assoc.id, assoc.span);
                    v.visit_assoc_type_params(&assoc.type_params, |v| {
                        v.visit_trait_bounds(&assoc.bounds);
                    });
                });
            }
            walk_methods(v, &t.methods);
        }
        Item::Resource(r) => {
            v.visit_id(r.id, r.span);
            v.visit_generic_params(&r.type_params);
            if let Some(parent) = &r.parent {
                v.visit_type(parent);
            }
            walk_methods(v, &r.methods);
        }
        Item::World(w) => {
            v.visit_id(w.id, w.span);
            walk_idents(v, w.interfaces());
            for export in &w.exports {
                match export {
                    WorldExport::Interface(_) => {}
                    // An exported signature declares parameters like any other.
                    WorldExport::Function(f) => {
                        for param in &f.params {
                            v.visit_attributed(&param.attrs, |v| walk_param(v, param));
                        }
                        if let Some(return_type) = &f.return_type {
                            v.visit_type(return_type);
                        }
                    }
                }
            }
        }
        Item::Test(t) => {
            v.visit_id(t.id, t.span);
            v.visit_block(&t.body);
        }
        Item::Global(g) => {
            v.visit_id(g.id, g.span);
            v.visit_type(&g.ty);
            v.visit_expr(&g.initializer);
        }
        Item::Error(e) => v.visit_id(e.id, e.span),
    }
}

fn walk_idents<'ast>(v: &mut impl AstVisitor<'ast>, idents: impl IntoIterator<Item = &'ast Ident>) {
    for ident in idents {
        v.visit_ident(ident);
    }
}

/// The methods of an `impl`, a trait, an interface or a resource.
fn walk_methods<'ast, V: AstVisitor<'ast>>(v: &mut V, methods: &'ast [Function]) {
    for method in methods {
        v.visit_attributed(&method.attrs, |v| v.visit_function(method));
    }
}

/// What a parameter writes, wherever one is declared: by a function or by a
/// world export.
pub fn walk_param<'ast, V: AstVisitor<'ast>>(v: &mut V, param: &'ast Param) {
    v.visit_id(param.id, param.span);
    v.visit_lendable_type(&param.ty);
    // A default argument is an expression written in the declaring module, so
    // its names are reference sites like any other and the walk answers for
    // them from that vantage (WEP 2026-08-12 §3).
    if let Some(default) = &param.default {
        v.visit_lendable_expr(default);
    }
}

pub fn walk_function<'ast, V: AstVisitor<'ast>>(v: &mut V, func: &'ast Function) {
    walk_function_signature(v, func);
    if let Some(body) = &func.body {
        v.visit_block(body);
    }
}

/// Everything [`walk_function`] visits but the body.
pub fn walk_function_signature<'ast, V: AstVisitor<'ast>>(v: &mut V, func: &'ast Function) {
    v.visit_id(func.id, func.span);
    for target in &func.export_targets {
        walk_idents(v, &target.namespace);
        walk_idents(v, [&target.world, &target.name]);
    }
    v.visit_generic_params(&func.type_params);
    for param in &func.params {
        v.visit_attributed(&param.attrs, |v| v.visit_param(param));
    }
    if let Some(ret) = &func.return_type {
        v.visit_lendable_type(ret);
    }
    walk_effect_names(v, &func.effects);
}

/// Every [`AstId`] the walk announces: names, fields and method segments, plus
/// each statement's and expression's own — the node a dispatch fact is keyed
/// under.
#[derive(Default)]
pub struct IdCollector {
    pub ids: Vec<AstId>,
}

impl AstVisitor<'_> for IdCollector {
    fn visit_id(&mut self, id: AstId, _span: Span) {
        self.ids.push(id);
    }
}

pub fn walk_block<'ast, V: AstVisitor<'ast>>(v: &mut V, block: &'ast Block) {
    v.visit_id(block.id, block.span);
    for stmt in &block.stmts {
        v.visit_stmt(stmt);
    }
}

pub fn walk_stmt<'ast, V: AstVisitor<'ast>>(v: &mut V, stmt: &'ast Stmt) {
    v.visit_id(stmt.id(), stmt.span());
    match stmt {
        Stmt::Let(s) => v.visit_attributed(&s.attrs, |v| {
            if let Some(ty) = &s.ty {
                v.visit_type(ty);
            }
            if let Some(val) = &s.value {
                v.visit_expr(val);
            }
            // The `else` block runs where the pattern did not match, so it
            // comes before the binding it never sees.
            if let Some(eb) = &s.else_block {
                v.visit_block(eb);
            }
            v.visit_pattern(&s.pattern);
        }),
        Stmt::Expr(s) => v.visit_expr(&s.expr),
        Stmt::Return(s) => {
            if let Some(val) = &s.value {
                match s.keyword {
                    ReturnKeyword::Yield => v.visit_lendable_expr(val),
                    ReturnKeyword::Return | ReturnKeyword::Resume => v.visit_expr(val),
                }
            }
        }
        Stmt::TaskReturn(s) => v.visit_expr(&s.value),
        Stmt::If(s) => {
            v.visit_condition(&s.condition);
            v.visit_block(&s.then_block);
            if let Some(eb) = &s.else_block {
                v.visit_block(eb);
            }
        }
        Stmt::While(_) | Stmt::For(_) | Stmt::ForOf(_) | Stmt::Loop(_) => {
            walk_loop_entry(v, stmt);
            walk_loop_turns(v, stmt);
        }
        Stmt::Match(m) => v.visit_match_expr(m),
        Stmt::Break(s) => {
            walk_idents(v, &s.label);
            if let Some(val) = &s.value {
                v.visit_expr(val);
            }
        }
        Stmt::Continue(_) => {}
        Stmt::Assert(s) => {
            v.visit_expr(&s.condition);
            if let Some(msg) = &s.message {
                v.visit_expr(msg);
            }
        }
        Stmt::LabeledBlock(s) => {
            walk_idents(v, [&s.label]);
            v.visit_block(&s.block);
        }
        Stmt::Item(item) => v.visit_item(item),
        Stmt::Error(_) => {}
    }
}

/// Walks what the loop `stmt` runs once, ahead of its first turn. An unlabeled
/// jump there is one of the code around the loop.
pub fn walk_loop_entry<'ast, V: AstVisitor<'ast>>(v: &mut V, stmt: &'ast Stmt) {
    match stmt {
        Stmt::For(s) => {
            if let Some(init) = &s.init {
                v.visit_stmt(init);
            }
        }
        Stmt::ForOf(s) => v.visit_lendable_expr(&s.iterable),
        Stmt::While(_) | Stmt::Loop(_) => {}
        _ => unreachable!("the statement is a loop"),
    }
}

/// Walks what the loop `stmt` runs each turn. An unlabeled jump there is the
/// loop's.
pub fn walk_loop_turns<'ast, V: AstVisitor<'ast>>(v: &mut V, stmt: &'ast Stmt) {
    match stmt {
        Stmt::While(s) => {
            v.visit_condition(&s.condition);
            v.visit_block(&s.body);
        }
        Stmt::For(s) => {
            if let Some(cond) = &s.condition {
                v.visit_condition(cond);
            }
            if let Some(update) = &s.update {
                v.visit_expr(update);
            }
            v.visit_block(&s.body);
        }
        Stmt::ForOf(s) => {
            v.visit_pattern(&s.binding);
            v.visit_block(&s.body);
        }
        Stmt::Loop(s) => v.visit_block(&s.body),
        _ => unreachable!("the statement is a loop"),
    }
}

pub fn walk_condition<'ast, V: AstVisitor<'ast>>(v: &mut V, cond: &'ast Condition) {
    match cond {
        Condition::Expr(e) => v.visit_expr(e),
        Condition::LetChain { elements, .. } => {
            for el in elements {
                match el {
                    // A let chain binds from its scrutinee, so the scrutinee
                    // comes first: the names the pattern binds reach nothing
                    // written inside it.
                    ConditionElement::Let { pattern, expr, .. } => {
                        v.visit_lendable_expr(expr);
                        v.visit_pattern(pattern);
                    }
                    ConditionElement::Expr(e) => v.visit_expr(e),
                }
            }
        }
    }
}

pub fn walk_match_expr<'ast, V: AstVisitor<'ast>>(v: &mut V, m: &'ast MatchExpr) {
    // NOTE: `m.id` is emitted by the caller (`walk_expr` for `Expr::Match` or
    // `walk_stmt` for `Stmt::Match`), since both share the same `MatchExpr::id`.
    v.visit_lendable_expr(&m.expr);
    for arm in &m.arms {
        v.visit_id(arm.id, arm.span);
        v.visit_pattern(&arm.pattern);
        if let Some(guard) = &arm.guard {
            v.visit_expr(guard);
        }
        v.visit_expr(&arm.body);
    }
}

pub fn walk_expr<'ast, V: AstVisitor<'ast>>(v: &mut V, expr: &'ast Expr) {
    v.visit_id(expr.id(), expr.span());
    match expr {
        Expr::Ident(i) => {
            walk_idents(v, &i.segments);
            // `Opt::<V>::None` pins its turbofish here rather than on a call.
            for ty in &i.type_args {
                v.visit_type(ty);
            }
        }
        Expr::Literal(_) => {}
        Expr::Binary(e) => {
            v.visit_expr(&e.left);
            v.visit_expr(&e.right);
        }
        Expr::Unary(e) => v.visit_expr(&e.expr),
        Expr::Assign(e) => match &e.target {
            AssignTarget::Place(place) => {
                v.visit_expr(place);
                v.visit_expr(&e.value);
            }
            AssignTarget::Destructuring { places, .. } => {
                v.visit_expr(&e.value);
                for place in places {
                    v.visit_expr(place);
                }
            }
        },
        Expr::CompoundAssign(e) => {
            v.visit_expr(&e.target);
            v.visit_expr(&e.value);
        }
        Expr::ComparisonChain(e) => {
            v.visit_expr(&e.first);
            for c in &e.comparisons {
                v.visit_id(c.id, c.op_span);
                v.visit_expr(&c.right);
            }
        }
        Expr::Call(e) => {
            v.visit_expr(&e.callee);
            for ty in &e.type_args {
                v.visit_type(ty);
            }
            for a in &e.args {
                v.visit_lendable_expr(a);
            }
        }
        Expr::MethodCall(e) => {
            v.visit_expr(&e.receiver);
            v.visit_id(e.method_id, e.method_span);
            for ty in &e.type_args {
                v.visit_type(ty);
            }
            for a in &e.args {
                v.visit_lendable_expr(a);
            }
        }
        Expr::StaticMethodCall(e) => {
            v.visit_type(&e.target_type);
            if let Some(self_type) = &e.self_type {
                v.visit_type(self_type);
            }
            v.visit_id(e.method_id, e.method_span);
            for ty in &e.type_args {
                v.visit_type(ty);
            }
            for a in &e.args {
                v.visit_lendable_expr(a);
            }
        }
        Expr::FieldAccess(e) => {
            v.visit_expr(&e.expr);
            v.visit_id(e.field_id, e.field_span);
        }
        Expr::Index(e) => {
            v.visit_expr(&e.expr);
            v.visit_expr(&e.index);
        }
        Expr::Block(b) => v.visit_block(b),
        Expr::If(e) => {
            v.visit_condition(&e.condition);
            v.visit_block(&e.then_block);
            if let Some(eb) = &e.else_block {
                v.visit_block(eb);
            }
        }
        Expr::Match(m) => v.visit_match_expr(m),
        Expr::Matches(m) => {
            v.visit_lendable_expr(&m.expr);
            v.visit_pattern(&m.pattern);
            if let Some(guard) = &m.guard {
                v.visit_expr(guard);
            }
        }
        Expr::Closure(c) => {
            for p in &c.params {
                v.visit_attributed(&p.attrs, |v| {
                    v.visit_id(p.id, p.name_span);
                    if let Some(ty) = &p.ty {
                        v.visit_lendable_type(ty);
                    }
                });
            }
            if let Some(ty) = &c.return_type {
                v.visit_type(ty);
            }
            v.visit_expr(&c.body);
        }
        Expr::TemplateString(t) => {
            for expr in t.interpolations() {
                v.visit_expr(expr);
            }
        }
        Expr::TaggedTemplate(t) => {
            v.visit_expr(&t.tag);
            for expr in t.template.interpolations() {
                v.visit_expr(expr);
            }
        }
        Expr::Cast(c) => {
            v.visit_expr(&c.expr);
            v.visit_type(&c.target_type);
        }
        Expr::StructLiteral(s) => {
            if let Some(path) = &s.path {
                walk_idents(v, &path.segments);
            }
            for ty in &s.type_args {
                v.visit_type(ty);
            }
            for field in &s.fields {
                v.visit_id(field.name_id, field.name_span);
                v.visit_field_value(field);
            }
            for spread in &s.spreads {
                v.visit_expr(&spread.expr);
            }
        }
        Expr::TupleLiteral(t) => {
            for el in &t.elements {
                v.visit_expr(el);
            }
        }
        Expr::TupleComprehension(c) => {
            v.visit_lendable_expr(&c.iterable);
            v.visit_pattern(&c.binding);
            v.visit_expr(&c.body);
        }
        Expr::LabeledBlock(lb) => {
            walk_idents(v, [&lb.label]);
            v.visit_block(&lb.block);
        }
        Expr::TryOp(t) => v.visit_expr(&t.expr),
        Expr::Spread(inner, _) => v.visit_expr(inner),
        Expr::Range(r) => {
            v.visit_expr(&r.start);
            v.visit_expr(&r.end);
        }
        Expr::WithHandler(w) => {
            for binding in &w.handlers {
                // A bundled binding (`with &mut h do`) writes no effect type,
                // so it answers with its own span.
                match &binding.effect {
                    Some(effect) => {
                        v.visit_id(binding.id, effect.span());
                        v.visit_type(effect);
                    }
                    None => v.visit_id(binding.id, binding.span),
                }
                v.visit_lendable_expr(&binding.handler);
            }
            v.visit_block(&w.body);
        }
        Expr::Error(_) => {}
    }
}

pub fn walk_pattern<'ast, V: AstVisitor<'ast>>(v: &mut V, pat: &'ast Pattern) {
    match pat {
        Pattern::Ident { id, span, .. } | Pattern::MutIdent { id, span, .. } => {
            v.visit_id(*id, *span);
        }
        Pattern::Tuple(ps, _) | Pattern::Or(ps) => {
            for p in ps {
                v.visit_pattern(p);
            }
        }
        Pattern::Struct { path, fields, .. } => {
            if let Some(path) = path {
                walk_idents(v, &path.segments);
            }
            for field in fields {
                v.visit_id(field.id, field.span);
                v.visit_pattern(&field.pattern);
            }
        }
        Pattern::Variant {
            name_id,
            name_span,
            variant_qualifier,
            bindings,
            ..
        } => {
            v.visit_id(*name_id, *name_span);
            // `Type::CONST` / `Type::Case` in pattern position: the qualifier
            // is a reference site like any written type, so the walk answers
            // for it rather than leaving the consumer to split the spelling
            // (WEP 2026-08-12 §3).
            if let Some(qualifier) = variant_qualifier {
                v.visit_type(qualifier);
            }
            for p in bindings {
                v.visit_pattern(p);
            }
        }
        Pattern::Typed { pattern, ty, .. } => {
            v.visit_pattern(pattern);
            v.visit_type(ty);
        }
        // A bare-name bound is a constant reference, as an `==` operand is.
        Pattern::Range { start, end, .. } => {
            for bound in [start, end] {
                match &**bound {
                    Pattern::Ident { id, span, .. } => v.visit_id(*id, *span),
                    other => v.visit_pattern(other),
                }
            }
        }
        // The operand names a constant and binds nothing, so it is walked as
        // the reference it is rather than as a pattern.
        Pattern::Equal { operand, .. } => match &**operand {
            Pattern::Ident { id, span, .. } => v.visit_id(*id, *span),
            Pattern::Variant {
                name_id,
                name_span,
                variant_qualifier,
                ..
            } => {
                v.visit_id(*name_id, *name_span);
                if let Some(qualifier) = variant_qualifier {
                    v.visit_type(qualifier);
                }
            }
            other => unreachable!("the parser makes an `==` operand a path, not {other:?}"),
        },
        // A literal converted through `From` dispatches at its own id.
        Pattern::Literal { id, span, .. } => v.visit_id(*id, *span),
        Pattern::Wildcard | Pattern::Error(_) => {}
    }
}

/// Every name a pattern binds, however deeply nested, in source order. An
/// or-pattern gives each name once per alternative.
pub fn for_each_pattern_name(pat: &Pattern, f: &mut impl FnMut(PatternName<'_>)) {
    struct Names<'a, F>(&'a mut F);

    impl<F: FnMut(PatternName<'_>)> AstVisitor<'_> for Names<'_, F> {
        fn visit_pattern(&mut self, pat: &Pattern) {
            if let Some(name) = pat.as_name() {
                (self.0)(name);
            }
            walk_pattern(self, pat);
        }
    }

    Names(f).visit_pattern(pat);
}

/// Walk a declaration's type parameters: each binder's own id, then the
/// reference sites inside its bounds. A bound names a trait and its associated
/// types, so it is a reference site like any other and must be reachable by an
/// id-collecting walk (WEP 2026-08-12).
pub fn walk_generic_params<'ast, V: AstVisitor<'ast>>(v: &mut V, params: &'ast [GenericParam]) {
    for p in params {
        v.visit_attributed(&p.attrs, |v| {
            v.visit_id(p.id, p.span);
            v.visit_trait_bounds(&p.bounds);
            if let Some(default) = &p.default {
                v.visit_type(default);
            }
        });
    }
}

pub fn walk_trait_bounds<'ast, V: AstVisitor<'ast>>(v: &mut V, bounds: &'ast [TraitBound]) {
    for bound in bounds {
        walk_idents(v, &bound.namespace);
        v.visit_id(bound.id, bound.name_span);
        for arg in &bound.type_args {
            v.visit_type(arg);
        }
        for assoc in &bound.assoc_types {
            v.visit_id(assoc.id, assoc.span);
            v.visit_type(&assoc.ty);
        }
        for assoc in &bound.assoc_bounds {
            v.visit_id(assoc.id, assoc.span);
            v.visit_trait_bounds(&assoc.bounds);
        }
        if let Some(signature) = &bound.fn_signature {
            walk_function_type(v, signature);
        }
    }
}

/// The types and effect names a function signature carries, whether it stands
/// as a [`Type::Function`] or as a trait bound's `fn_signature`.
fn walk_function_type<'ast, V: AstVisitor<'ast>>(v: &mut V, ft: &'ast FunctionType) {
    for p in &ft.params {
        v.visit_lendable_type(p);
    }
    v.visit_type(&ft.return_type);
    walk_effect_names(v, &ft.effects);
}

fn walk_effect_names<'ast, V: AstVisitor<'ast>>(v: &mut V, effects: &'ast [EffectName]) {
    for effect in effects {
        v.visit_effect_name(effect);
    }
}

pub fn walk_type<'ast, V: AstVisitor<'ast>>(v: &mut V, ty: &'ast Type) {
    match ty {
        Type::Named(t) => v.visit_id(t.id, t.span),
        Type::Generic(t) => {
            v.visit_id(t.id, t.name_span);
            for a in &t.args {
                v.visit_type(a);
            }
        }
        Type::NamespacedGeneric(t) => {
            walk_idents(v, &t.qualifier);
            v.visit_id(t.id, t.name_span);
            for a in &t.args {
                v.visit_type(a);
            }
        }
        Type::Function(ft) => walk_function_type(v, ft),
        Type::Tuple(ts) => {
            for t in ts {
                v.visit_type(t);
            }
        }
        Type::Reference(t) | Type::MutReference(t) => v.visit_type(t),
        Type::TypePackSpread(spread) => v.visit_id(spread.id, spread.span),
        Type::Infer(_) => {}
        Type::Error(_) => {}
    }
}

impl Module {
    /// Returns the inner attributes.
    pub fn inner_attributes(&self) -> &[InnerAttribute] {
        &self.inner_attributes
    }

    /// The functions it declares at its top level.
    pub fn functions(&self) -> impl Iterator<Item = &Function> {
        self.items.iter().filter_map(|item| {
            let Item::Function(func) = item else {
                return None;
            };
            Some(func)
        })
    }

    /// The `use` declarations at its top level.
    pub fn use_decls(&self) -> impl Iterator<Item = &UseDecl> {
        self.items.iter().filter_map(|item| {
            let Item::Use(use_decl) = item else {
                return None;
            };
            Some(use_decl)
        })
    }

    /// Whether it names its own world: a function of it maps to a world export
    /// by `export(World::name)`.
    #[must_use]
    pub fn names_its_world(&self) -> bool {
        self.functions().any(|func| !func.export_targets.is_empty())
    }

    /// Whether an `impl` here may answer in a program that never imports this
    /// module: one whose trait and whose type other modules declare. An impl is
    /// visible everywhere, but reaching any other takes a name only this
    /// module gives.
    #[must_use]
    pub fn has_impl_between_others(&self) -> bool {
        let declared: IndexSet<&str> = self
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Trait(d) => Some(d.name.as_str()),
                Item::Interface(d) => Some(d.name.as_str()),
                Item::Resource(d) => Some(d.name.as_str()),
                Item::TupleTypeDecl(_)
                | Item::BuiltinTypeDecl(_)
                | Item::Struct(_)
                | Item::Enum(_)
                | Item::Variant(_)
                | Item::Flags(_)
                | Item::Newtype(_)
                | Item::Use(_)
                | Item::Function(_)
                | Item::Impl(_)
                | Item::World(_)
                | Item::Test(_)
                | Item::Global(_)
                | Item::Error(_) => item.type_decl().map(|decl| decl.name),
            })
            .collect();
        self.items.iter().any(|item| match item {
            Item::Impl(block) => !std::iter::once(&block.ty)
                .chain(&block.trait_type)
                .filter_map(Type::head_base_name)
                .any(|head| {
                    declared.contains(head) && !block.type_params.iter().any(|p| p.name == head)
                }),
            _ => false,
        })
    }

    /// Returns true if the module has the `#![no_prelude]` attribute.
    pub fn has_no_prelude(&self) -> bool {
        self.inner_attributes.iter().any(|a| a.name == NO_PRELUDE)
    }

    /// Returns true if the module has the `#![TODO]` attribute.
    /// All tests in a TODO module must fail; passing tests become failures.
    pub fn has_todo(&self) -> bool {
        self.inner_attributes.iter().any(|a| a.name == TODO)
    }

    /// Returns true if the module has the `#![generated]` attribute.
    /// Indicates machine-generated code (e.g. wado-from-idl, gale).
    pub fn has_generated(&self) -> bool {
        self.inner_attributes.iter().any(|a| a.name == GENERATED)
    }

    /// Returns true if the module has the `#![coverage(off)]` attribute.
    pub fn has_coverage_off(&self) -> bool {
        self.inner_attributes.iter().any(|a| a.name == COVERAGE)
    }

    /// The host `#![wado_host_bound(…)]` says a program importing this module
    /// runs on.
    #[must_use]
    pub fn wado_host_bound(&self) -> Option<WadoHost> {
        self.inner_attributes
            .iter()
            .find(|a| a.name == WADO_HOST_BOUND)
            .and_then(|a| WadoHost::from_args(&a.args))
    }

    /// Returns the `wasm_module` name if `#![wasm_module("name")]` is present.
    pub fn wasm_module(&self) -> Option<&str> {
        self.wasm_module_attribute()
            .and_then(|a| a.args.first())
            .map(AttrArg::as_str)
    }

    /// The attribute itself, for a diagnostic's span.
    #[must_use]
    pub fn wasm_module_attribute(&self) -> Option<&InnerAttribute> {
        self.inner_attributes.iter().find(|a| a.name == WASM_MODULE)
    }

    /// Returns the canonical bundled-stdlib import path declared by
    /// `#![stdlib("core:...")]` / `#![stdlib("wasi:...")]`, if any.
    ///
    /// This attribute is intended for use only by files inside
    /// `wado-compiler/lib/`. It declares the module's canonical identity
    /// independent of how the file is loaded (entry vs. transitive
    /// import), so the loader can pin the entry to its `Core`/`Wasi`
    /// `ModuleSource` and dedup against the bundled cache when an editor
    /// opens the file directly.
    pub fn stdlib_identity(&self) -> Option<&str> {
        self.stdlib_identity_attribute()
            .and_then(|a| a.args.first())
            .map(AttrArg::as_str)
    }

    /// The attribute itself: a malformed one has no identity, but has a span.
    #[must_use]
    pub fn stdlib_identity_attribute(&self) -> Option<&InnerAttribute> {
        self.inner_attributes.iter().find(|a| a.name == STDLIB)
    }

    /// Returns the value of a scalar `key = "value"` argument on any
    /// `#![generated(...)]` inner attribute.
    ///
    /// Scans all `#![generated(...)]` attributes and returns the first matching
    /// `key = "value"` pair. For example, given
    /// `#![generated(by = "wado-from-idl")]`,
    /// `module.generated_meta("by")` returns `Some("wado-from-idl")`.
    pub fn generated_meta(&self, key: &str) -> Option<&str> {
        self.inner_attributes
            .iter()
            .filter(|a| a.name == GENERATED)
            .find_map(|a| a.kv_value(key))
    }

    /// Returns the values of a `key = ["v1", "v2", ...]` array argument on any
    /// `#![generated(...)]` inner attribute.
    ///
    /// For `#![generated(sources = ["a.wit", "b.wit"])]`,
    /// `module.generated_meta_array("sources")` returns `["a.wit", "b.wit"]`.
    pub fn generated_meta_array(&self, key: &str) -> Option<&[StrLit]> {
        self.inner_attributes
            .iter()
            .filter(|a| a.name == GENERATED)
            .find_map(|a| a.kv_array(key))
    }

    /// Returns the shebang line, if present.
    pub fn shebang(&self) -> Option<&str> {
        self.shebang.as_deref()
    }

    /// Returns the content of the __DATA__ section, if present.
    pub fn data_section(&self) -> Option<&str> {
        self.data_section.as_deref()
    }

    pub fn include_paths(&self) -> &IndexMap<String, Span> {
        &self.include_paths
    }
}

#[derive(Debug, Clone)]
pub enum Item {
    Use(UseDecl),
    Function(Function),
    Interface(InterfaceDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Variant(VariantDecl),
    Flags(FlagsDecl),
    Newtype(Newtype),
    TupleTypeDecl(TupleTypeDecl),
    BuiltinTypeDecl(BuiltinTypeDecl),
    Impl(ImplBlock),
    Trait(TraitDecl),
    Resource(ResourceDecl),
    World(WorldDecl),
    Test(TestDecl),
    Global(GlobalDecl),
    /// Unparsable token run, emitted by error recovery so one syntax error
    /// doesn't discard the rest of the module.
    Error(ErrorItem),
}

/// What [`Item::bodies`] answers.
pub enum ItemBodies<'a> {
    /// A function's, or each method's: a trait's or an interface operation's
    /// default included. A function without a body is a signature.
    Functions(&'a [Function]),
    Test(&'a TestDecl),
    /// Its initializer.
    Global(&'a GlobalDecl),
    None,
}

impl Item {
    /// Whether a reader in another package can name this item.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.visibility().is_some_and(Visibility::is_public)
    }

    #[must_use]
    pub fn as_trait(&self) -> Option<&TraitDecl> {
        let Item::Trait(t) = self else {
            return None;
        };
        Some(t)
    }

    /// The bodies this item carries.
    #[must_use]
    pub fn bodies(&self) -> ItemBodies<'_> {
        match self {
            Item::Function(func) => ItemBodies::Functions(std::slice::from_ref(func)),
            Item::Impl(block) => ItemBodies::Functions(&block.methods),
            Item::Trait(decl) => ItemBodies::Functions(&decl.methods),
            Item::Interface(decl) => ItemBodies::Functions(&decl.methods),
            Item::Resource(decl) => ItemBodies::Functions(&decl.methods),
            Item::Test(test) => ItemBodies::Test(test),
            Item::Global(global) => ItemBodies::Global(global),
            Item::Struct(_)
            | Item::Enum(_)
            | Item::Variant(_)
            | Item::Flags(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::World(_)
            | Item::Use(_)
            | Item::Error(_) => ItemBodies::None,
        }
    }

    /// The `AstId` of this item's declaration node. Every variant carries
    /// one — there is no id-less item — so this is the canonical way to
    /// find an item by identity (e.g. resolving an index built during
    /// `TraitEnv::build` back to the source item) instead of a positional
    /// index into `Module::items`, which a reload can reorder.
    pub fn id(&self) -> AstId {
        match self {
            Item::Use(d) => d.id,
            Item::Function(d) => d.id,
            Item::Interface(d) => d.id,
            Item::Struct(d) => d.id,
            Item::Enum(d) => d.id,
            Item::Variant(d) => d.id,
            Item::Flags(d) => d.id,
            Item::Newtype(d) => d.id,
            Item::TupleTypeDecl(d) => d.id,
            Item::BuiltinTypeDecl(d) => d.id,
            Item::Impl(d) => d.id,
            Item::Trait(d) => d.id,
            Item::Resource(d) => d.id,
            Item::World(d) => d.id,
            Item::Test(d) => d.id,
            Item::Global(d) => d.id,
            Item::Error(d) => d.id,
        }
    }

    /// The source [`Span`] of this item's declaration.
    pub fn span(&self) -> Span {
        match self {
            Item::Use(d) => d.span,
            Item::Function(d) => d.span,
            Item::Interface(d) => d.span,
            Item::Struct(d) => d.span,
            Item::Enum(d) => d.span,
            Item::Variant(d) => d.span,
            Item::Flags(d) => d.span,
            Item::Newtype(d) => d.span,
            Item::TupleTypeDecl(d) => d.span,
            Item::BuiltinTypeDecl(d) => d.span,
            Item::Impl(d) => d.span,
            Item::Trait(d) => d.span,
            Item::Resource(d) => d.span,
            Item::World(d) => d.span,
            Item::Test(d) => d.span,
            Item::Global(d) => d.span,
            Item::Error(d) => d.span,
        }
    }

    /// Declared visibility, or `None` for items that carry no modifier.
    pub fn visibility(&self) -> Option<Visibility> {
        match self {
            Item::Function(d) => Some(d.visibility),
            Item::Interface(d) => Some(d.visibility),
            Item::Struct(d) => Some(d.visibility),
            Item::Enum(d) => Some(d.visibility),
            Item::Variant(d) => Some(d.visibility),
            Item::Flags(d) => Some(d.visibility),
            Item::Newtype(d) => Some(d.visibility),
            Item::TupleTypeDecl(d) => Some(d.visibility),
            Item::BuiltinTypeDecl(d) => Some(d.visibility),
            Item::Trait(d) => Some(d.visibility),
            Item::Resource(d) => Some(d.visibility),
            Item::Global(d) => Some(d.visibility),
            Item::Use(_) | Item::Impl(_) | Item::World(_) | Item::Test(_) | Item::Error(_) => None,
        }
    }

    /// The head of a type a component may publish: any but a file-private one,
    /// which no signature that crosses the boundary may name. An `internal`
    /// type crosses as a field of a `pub` one.
    pub fn publishable_type_decl(&self) -> Option<TypeDeclHead<'_>> {
        self.visibility()
            .is_some_and(Visibility::reaches_beyond_file)
            .then(|| self.type_decl())
            .flatten()
    }

    /// The head of a `struct`, `enum`, `variant`, `flags` or newtype: the
    /// declarations a Component Model interface can publish.
    pub fn type_decl(&self) -> Option<TypeDeclHead<'_>> {
        let (name, is_export, type_params): (&str, bool, &[GenericParam]) = match self {
            Item::Struct(d) => (&d.name, d.is_export, &d.type_params),
            Item::Enum(d) => (&d.name, d.is_export, &d.type_params),
            Item::Variant(d) => (&d.name, d.is_export, &d.type_params),
            Item::Flags(d) => (&d.name, d.is_export, &[]),
            Item::Newtype(d) => (&d.name, d.is_export, &d.type_params),
            Item::Use(_)
            | Item::Function(_)
            | Item::Interface(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::Impl(_)
            | Item::Trait(_)
            | Item::Resource(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Error(_) => return None,
        };
        Some(TypeDeclHead {
            name,
            is_export,
            type_params,
        })
    }

    /// [`Self::type_decl`]'s name, to rename the declaration.
    pub fn type_decl_name_mut(&mut self) -> Option<&mut String> {
        match self {
            Item::Struct(d) => Some(&mut d.name),
            Item::Enum(d) => Some(&mut d.name),
            Item::Variant(d) => Some(&mut d.name),
            Item::Flags(d) => Some(&mut d.name),
            Item::Newtype(d) => Some(&mut d.name),
            Item::Use(_)
            | Item::Function(_)
            | Item::Interface(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::Impl(_)
            | Item::Trait(_)
            | Item::Resource(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Error(_) => None,
        }
    }

    /// The span of the item's own name, or its whole span where it writes none.
    pub fn name_span(&self) -> Span {
        match self {
            Item::Function(d) => d.name_span,
            Item::Struct(d) => d.name_span,
            Item::Enum(d) => d.name_span,
            Item::Variant(d) => d.name_span,
            Item::Flags(d) => d.name_span,
            Item::Newtype(d) => d.name_span,
            Item::Trait(d) => d.name_span,
            Item::Interface(d) => d.name_span,
            Item::Global(d) => d.name_span,
            Item::BuiltinTypeDecl(d) => d.name_span,
            Item::Resource(d) => d.name_span,
            Item::World(d) => d.name_span,
            Item::TupleTypeDecl(_)
            | Item::Use(_)
            | Item::Impl(_)
            | Item::Test(_)
            | Item::Error(_) => self.span(),
        }
    }

    /// The attributes written before the item. Exhaustive on purpose: a new
    /// item kind that carries attributes must name them here to be read at all.
    pub fn attrs(&self) -> &[Attribute] {
        match self {
            Item::Function(d) => &d.attrs,
            Item::Struct(d) => &d.attrs,
            Item::Enum(d) => &d.attrs,
            Item::Variant(d) => &d.attrs,
            Item::Newtype(d) => &d.attrs,
            Item::Trait(d) => &d.attrs,
            Item::Interface(d) => &d.attrs,
            Item::Resource(d) => &d.attrs,
            Item::TupleTypeDecl(d) => &d.attrs,
            Item::BuiltinTypeDecl(d) => &d.attrs,
            Item::Use(d) => &d.attrs,
            Item::Impl(d) => &d.attrs,
            Item::World(d) => &d.attrs,
            Item::Test(d) => &d.attributes,
            Item::Global(d) => &d.attributes,
            Item::Flags(d) => d.attributes.as_deref().unwrap_or_default(),
            Item::Error(_) => &[],
        }
    }
}

/// A type declaration to be named from another module, by
/// [`Module::decl_ident`].
#[derive(Debug, Clone)]
pub struct NamedDecl {
    id: AstId,
    name: String,
}

impl NamedDecl {
    /// `None` where `item` declares no type.
    #[must_use]
    pub fn of(item: &Item) -> Option<Self> {
        Some(Self {
            id: item.id(),
            name: item.type_decl()?.name.to_string(),
        })
    }
}

/// What [`Item::type_decl`] answers.
#[derive(Debug, Clone, Copy)]
pub struct TypeDeclHead<'a> {
    pub name: &'a str,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    pub type_params: &'a [GenericParam],
}

/// Placeholder for a token run that failed to parse as an item. See [`Item::Error`].
#[derive(Debug, Clone)]
pub struct ErrorItem {
    pub id: AstId,
    pub span: Span,
}

/// Test declaration: `test "name" { ... }` or `test { ... }`
#[derive(Debug, Clone)]
pub struct TestDecl {
    pub id: AstId,
    /// Attributes applied to this test (e.g., `#[expect_trap]`).
    pub attributes: Vec<Attribute>,
    /// Optional test name. If None, identified by <file:line>.
    pub name: Option<StrLit>,
    pub body: Block,
    pub span: Span,
}

/// Where a TODO test's mark comes from: its own `#[TODO]`, or its module's
/// `#![TODO]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoMark {
    Test,
    Module,
}

impl TodoMark {
    /// What to do about a TODO test that passed, worded for a reader who has
    /// not met TODO tests before.
    #[must_use]
    pub fn resolved_advice(self) -> &'static str {
        match self {
            Self::Test => {
                "marked #[TODO] (expected to fail until the feature works), but it passed: \
                 remove #[TODO] so it runs as a regular test"
            }
            Self::Module => {
                "its module is #![TODO] (every test expected to fail until the feature works), \
                 but this test passed: replace #![TODO] with #[TODO] on each test that still fails"
            }
        }
    }
}

/// Test attributes resolved from a `TestDecl`'s `#[...]` annotations (plus the
/// enclosing module's `#![TODO]`). Shared by the annotate and reify walks so the
/// attribute semantics live in one place.
#[derive(Debug, Clone, Copy)]
pub struct TestMetadata {
    pub expect_trap: bool,
    pub is_todo: bool,
    pub timeout_seconds: Option<u64>,
    pub is_synopsis: bool,
    pub is_workload: bool,
}

impl TestDecl {
    /// Resolve this test's `#[expect_trap]` / `#[TODO]` / `#[timeout(..)]` /
    /// `#[synopsis]` / `#[workload]` attributes. `module_is_todo` folds in a
    /// module-level `#[TODO]`.
    pub fn metadata(&self, module_is_todo: bool) -> TestMetadata {
        TestMetadata {
            expect_trap: self.attributes.iter().any(|a| a.name == EXPECT_TRAP),
            is_todo: module_is_todo || self.attributes.iter().any(|a| a.name == TODO),
            is_synopsis: self.attributes.iter().any(|a| a.name == SYNOPSIS),
            is_workload: self.attributes.iter().any(|a| a.name == WORKLOAD),
            timeout_seconds: timeout_seconds(&self.attributes),
        }
    }
}

/// Global variable declaration: `global name: Type = expr;`
/// or `pub global mut name: Type = expr;`
#[derive(Debug, Clone)]
pub struct GlobalDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the identifier token alone (for LSP name-targeted queries).
    pub name_span: Span,
    pub ty: Type,
    pub initializer: Expr,
    pub mutable: bool,
    pub visibility: Visibility,
    pub attributes: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// A string literal outside an expression: a `use` specifier or an attribute's
/// text. Every reader takes its value; the formatter emits its spelling, which
/// keeps its escapes as an expression's string literal keeps them.
#[derive(Debug, Clone, Eq)]
pub struct StrLit {
    pub value: String,
    /// As written between the delimiters, escapes unresolved.
    pub raw: String,
    pub quote: Quote,
}

impl StrLit {
    /// A literal the compiler writes itself, spelled as `escape_string` spells
    /// its value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let raw = escape_string(&value);
        Self {
            value,
            raw,
            quote: Quote::Cooked,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// The literal as written, quotes included.
    #[must_use]
    pub fn as_written(&self) -> String {
        self.quote.write("", Delimiter::Quote, &self.raw)
    }
}

impl Deref for StrLit {
    type Target = str;

    fn deref(&self) -> &str {
        &self.value
    }
}

impl fmt::Display for StrLit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

/// Two spellings of one value are one literal.
impl PartialEq for StrLit {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl PartialEq<str> for StrLit {
    fn eq(&self, other: &str) -> bool {
        self.value == other
    }
}

impl PartialEq<&str> for StrLit {
    fn eq(&self, other: &&str) -> bool {
        self.value == *other
    }
}

/// A single argument in an attribute, keeping string literals, bare identifiers,
/// numbers, `key = value` pairs and `key = [array]` distinct so `unparse` can
/// reconstruct the original syntax — `#[inline(always)]` is `[Ident("always")]`
/// where `#[cm("wasi:cli/stdout")]` is `[Str(…)]`.
#[derive(Debug, Clone)]
pub enum AttrArg {
    /// A quoted string literal, e.g. `"value"`.
    Str(StrLit),
    /// A bare identifier, e.g. `always` or `default`.
    Ident(Ident),
    /// A key = "value" pair, e.g. `rename = "type"`.
    KeyValue(String, StrLit),
    /// A key = \["value", ...\] pair whose value is a string array literal,
    /// e.g. `sources = ["a.wit", "b.wit"]`.
    KeyArray(String, Vec<StrLit>),
    /// A `key = [ident, ...]` pair whose items name things in the source, e.g.
    /// `outside = [dst, src]`.
    KeyIdentArray(String, Vec<String>),
    /// A numeric literal, e.g. `120000`.
    Number(String),
    /// A `key = ident` pair, whose value names something in the source rather
    /// than carrying text, e.g. `negative = len`.
    KeyIdent(String, String),
    /// A `key = 3` pair, whose value is a number rather than text.
    KeyNumber(String, String),
}

impl AttrArg {
    /// A bare `word`, as no source writes it.
    #[cfg(test)]
    pub fn word(word: &str) -> Self {
        Self::Ident(Ident {
            id: AstId::fresh(),
            name: word.to_string(),
            span: Span::default(),
        })
    }

    /// The value this argument carries, the key side aside. An array answers
    /// with its first element, empty where it holds none.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Str(s) | Self::KeyValue(_, s) => s,
            Self::Ident(word) => &word.name,
            Self::Number(s) | Self::KeyIdent(_, s) | Self::KeyNumber(_, s) => s,
            Self::KeyArray(_, vs) => vs.first().map_or("", StrLit::as_str),
            Self::KeyIdentArray(_, vs) => vs.first().map_or("", String::as_str),
        }
    }

    /// The name this argument is written under: the key of a `key = ...` pair,
    /// or the argument itself where it is a bare word.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Str(s) => s,
            Self::Ident(word) => &word.name,
            Self::Number(s) => s,
            Self::KeyValue(k, _)
            | Self::KeyArray(k, _)
            | Self::KeyIdentArray(k, _)
            | Self::KeyIdent(k, _)
            | Self::KeyNumber(k, _) => k,
        }
    }
}

/// `#[wire(name_policy = "…")]`: the casing a name-keyed format spells a
/// declaration's members in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePolicy {
    Camel,
    Snake,
    ScreamingSnake,
    Pascal,
    Kebab,
    ScreamingKebab,
}

impl NamePolicy {
    pub const WRITTEN: [(&'static str, Self); 6] = [
        ("camelCase", Self::Camel),
        ("snake_case", Self::Snake),
        ("SCREAMING_SNAKE_CASE", Self::ScreamingSnake),
        ("PascalCase", Self::Pascal),
        ("kebab-case", Self::Kebab),
        ("SCREAMING-KEBAB-CASE", Self::ScreamingKebab),
    ];

    #[must_use]
    pub fn parse(written: &str) -> Option<Self> {
        Self::WRITTEN
            .iter()
            .find(|(name, _)| *name == written)
            .map(|&(_, policy)| policy)
    }

    /// `name` spelled under this policy. Source-casing-agnostic, since Wado
    /// casing is convention, not a rule.
    #[must_use]
    pub fn apply(self, name: &str) -> String {
        use heck::{
            ToKebabCase, ToLowerCamelCase, ToShoutyKebabCase, ToShoutySnakeCase, ToSnakeCase,
            ToUpperCamelCase,
        };
        match self {
            Self::Camel => name.to_lower_camel_case(),
            Self::Snake => name.to_snake_case(),
            Self::Pascal => name.to_upper_camel_case(),
            Self::ScreamingSnake => name.to_shouty_snake_case(),
            Self::Kebab => name.to_kebab_case(),
            Self::ScreamingKebab => name.to_shouty_kebab_case(),
        }
    }

    /// The wire name of a member: its `#[wire(name)]`, or else its source
    /// `name` under the declaration's `policy`.
    #[must_use]
    pub fn wire_name(overridden: Option<&str>, policy: Option<Self>, name: &str) -> String {
        match (overridden, policy) {
            (Some(written), _) => written.to_string(),
            (None, Some(policy)) => policy.apply(name),
            (None, None) => name.to_string(),
        }
    }
}

/// Attribute like #[cm("...")]
#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: String,
    /// Arguments passed to the attribute.
    ///
    /// - `#[canonical("wasi", "stream-new")]` → `[Str("wasi"), Str("stream-new")]`
    /// - `#[wire(name = "type")]`           → `[KeyValue("name", "type")]`
    /// - `#[wire(default)]`                   → `[Ident("default")]`
    pub args: Vec<AttrArg>,
    /// Component Model boundary metadata, populated by the parser when the
    /// attribute is `#[cm(...)]` or `#[canonical(...)]`. A `Some` value means
    /// the carrying item (function, method, effect, resource, variant case,
    /// world, ...) participates in the Component Model boundary in some form.
    pub cm_boundary: Option<CmBoundary>,
    pub span: Span,
}

/// The lint names `#[allow(...)]` takes.
pub mod lint {
    /// A binder taking a name that already reaches something.
    pub const SHADOWED_NAME: &str = "shadowed_name";
    /// An item nothing reaches from the export boundary.
    pub const DEAD_CODE: &str = "dead_code";
    /// A `use` bringing in a name its module never refers to.
    pub const UNUSED_IMPORTS: &str = "unused_imports";
    /// A variable or parameter nothing reads.
    pub const UNUSED_VARIABLES: &str = "unused_variables";
    /// A discarded value of a type declared `#[must_use]`.
    pub const UNUSED_MUST_USE: &str = "unused_must_use";
    /// A trait head that says nothing about what its impls may do.
    pub const UNDECIDED_EFFECTS: &str = "undecided_effects";
    /// An `#[ambient]` outside the standard library.
    pub const UNDECLARED_EFFECTS: &str = "undeclared_effects";
    /// A handler scope leaving out an operation its body reaches through the
    /// `extends` family of a resource it handles.
    pub const UNHANDLED_OPERATION: &str = "unhandled_operation";
    /// A by-value `self` on a type every value of which is copyable.
    pub const SELF_BY_VALUE: &str = "self_by_value";
    /// A comparison of an expression with itself: `x == x`.
    pub const SELF_COMPARISON: &str = "self_comparison";
    /// Integer literals alone overflowing their type, `200 as u8 + 100`, or a
    /// literal shift amount outside the bit width, `x << 9` on a `u8`.
    pub const ARITHMETIC_OVERFLOW: &str = "arithmetic_overflow";
    /// An integer `/` or `%` that always traps: `x / 0`.
    pub const UNCONDITIONAL_TRAP: &str = "unconditional_trap";
    /// A hex literal ending in digits that read as a float type: `0x1_f32`.
    pub const HEX_SUFFIX_LOOKALIKE: &str = "hex_suffix_lookalike";
    /// A `let … else` whose pattern binds no name: `let == X = y else { … }`.
    pub const BINDING_FREE_LET_ELSE: &str = "binding_free_let_else";
    /// A pattern naming one float a rounding step can miss: `1.5 =>`.
    pub const FLOAT_LITERAL_PATTERN: &str = "float_literal_pattern";
    /// A read of a `&` that an assignment to its place left behind.
    pub const STALE_REFERENCE: &str = "stale_reference";
    /// A `use` of a module only a `wado` host the component is not built for
    /// links.
    pub const UNPORTABLE_IMPORT: &str = "unportable_import";
}

/// Whether `#[allow(<lint>)]` sits among `attrs`. The one reading of an allow
/// attribute, so every lint honours it the same way.
#[must_use]
pub fn attrs_allow(attrs: &[Attribute], lint: &str) -> bool {
    attrs
        .iter()
        .any(|attr| attr.name == ALLOW && args_name(&attr.args, lint))
}

/// [`attrs_allow`] for a module's `#![allow(...)]`, which waives the lint for
/// the whole file.
#[must_use]
pub fn inner_attrs_allow(attrs: &[InnerAttribute], lint: &str) -> bool {
    attrs
        .iter()
        .any(|attr| attr.name == ALLOW && args_name(&attr.args, lint))
}

fn args_name(args: &[AttrArg], lint: &str) -> bool {
    args.iter()
        .any(|arg| matches!(arg, AttrArg::Ident(word) if word.name == lint))
}

/// The effects each `#[ambient(…)]` among `attrs` names, each a node of its
/// own. The schema refuses an argument of another shape.
pub fn ambient_names(attrs: &[Attribute]) -> impl Iterator<Item = &Ident> {
    (attrs.iter().filter(|attr| attr.name == AMBIENT))
        .flat_map(|attr| &attr.args)
        .filter_map(|arg| match arg {
            AttrArg::Ident(name) => Some(name),
            _ => None,
        })
}

impl Attribute {
    /// Find the value of a key-value argument by key name.
    ///
    /// For `#[wire(name = "type")]`, `attr.kv_value("name")` returns `Some("type")`.
    pub fn kv_value(&self, key: &str) -> Option<&str> {
        self.args.iter().find_map(|arg| {
            if let AttrArg::KeyValue(k, v) = arg {
                if k == key { Some(v.as_str()) } else { None }
            } else {
                None
            }
        })
    }

    /// Return true if any arg matches the given name as an identifier, string, or key in a key-value pair.
    ///
    /// For `#[wire(default)]`, `attr.has_arg("default")` returns `true`.
    pub fn has_arg(&self, name: &str) -> bool {
        self.args.iter().any(|arg| arg.name() == name)
    }

    /// The sentence `#[unavailable(...)]` reports, as its one string argument.
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.args.iter().find_map(|arg| match arg {
            AttrArg::Str(s) => Some(s.as_str()),
            _ => None,
        })
    }

    /// The linearity `#[cm(..., linearity=...)]` declares, if any.
    pub fn cm_resource_linearity(&self) -> Option<CmResourceLinearity> {
        if self.name != CM {
            return None;
        }
        self.kv_value("linearity")
            .and_then(CmResourceLinearity::parse)
    }

    /// Returns the parsed CM interface import (`namespace:package/interface[@v][#fn]`)
    /// carried by this attribute, if any. Returns `None` for `#[canonical(...)]`,
    /// for `#[cm("simple-name")]`, and for non-CM attributes.
    pub fn as_cm_import(&self) -> Option<&CmImport> {
        self.cm_boundary.as_ref().and_then(CmBoundary::as_import)
    }

    /// Returns the CM-side identifier carried by a `#[cm("...")]` attribute,
    /// reconstructed from the parsed `CmBoundary` payload rather than read
    /// from `self.args`. Returns `None` for `#[canonical(...)]` and for
    /// non-CM attributes.
    pub fn cm_identifier(&self) -> Option<String> {
        self.cm_boundary
            .as_ref()
            .and_then(CmBoundary::cm_identifier)
    }
}

/// The CM import among `attrs`, wherever it sits. Reading only the first
/// attribute loses the binding on a declaration that carries an `#[allow(…)]`
/// ahead of it, and the phases then disagree about what is a CM import.
#[must_use]
pub fn cm_import_of(attrs: &[Attribute]) -> Option<&CmImport> {
    attrs.iter().find_map(Attribute::as_cm_import)
}

/// The interface name a `use` spells the interface carrying `attrs` by: the
/// one an imported component exports it under (`#[cm_export]`), where that is
/// not the CM import it binds, else that import.
#[must_use]
pub fn cm_interface_name_of(attrs: &[Attribute]) -> Option<CmImport> {
    let exported = attrs.iter().find(|a| a.name == CM_EXPORT).map(|a| {
        let name = a
            .args
            .first()
            .expect("`#[cm_export]` takes the interface name");
        CmImport::parse(name.as_str()).expect("`#[cm_export]` names an interface")
    });
    exported.or_else(|| cm_import_of(attrs).cloned())
}

/// The world-level function import among `attrs`, wherever it sits: the bare
/// function name the dependency's world exports.
#[must_use]
pub fn world_import_of(attrs: &[Attribute]) -> Option<&str> {
    attrs
        .iter()
        .find_map(|a| a.cm_boundary.as_ref()?.as_world_import())
}

/// The CM identifier of `function` in the interface at `interface_path`.
#[must_use]
pub fn cm_function_path(interface_path: &str, function: &str) -> String {
    format!("{interface_path}#{function}")
}

/// Which Component Model boundary a `#[cm(…)]` / `#[canonical(…)]` declaration
/// crosses: `Canonical` lowers to a CM canonical built-in such as
/// `canon.task.return`, `Import` resolves to a real import from
/// `namespace:package/interface[@version][#function]`, and `Name` is a bare
/// CM-side identifier naming a field, case or method.
#[derive(Debug, Clone)]
pub enum CmBoundary {
    Canonical {
        namespace: String,
        name: String,
    },
    Import(CmImport),
    /// A world-level function import: the dependency component exports the
    /// function directly in its world (not under an interface), so its only
    /// CM-side identity is the bare function name. See Phase 9 in
    /// `docs/wep-2026-06-26-wasm-cm-component-import.md`.
    WorldImport(String),
    Name(String),
}

/// `Affine` is move-only with a drop obligation, `Unrestricted` a copyable value.
/// See `docs/wep-2026-04-28-resource-inheritance.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmResourceLinearity {
    Affine,
    Unrestricted,
}

impl CmResourceLinearity {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "affine" => Some(Self::Affine),
            "unrestricted" => Some(Self::Unrestricted),
            _ => None,
        }
    }
}

/// The one representation `#[cm(..., repr = "...")]` names: a Wasm `externref`,
/// which the collector reclaims.
pub const EXTERNREF_REPR: &str = "externref";

/// Whether these attributes declare `#[cm(..., repr = "externref")]`, which the
/// parser admits only beside `linearity = "unrestricted"`.
pub fn declares_extern_handle(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.name == CM && a.kv_value("repr") == Some(EXTERNREF_REPR))
}

/// The class numbers `#[cm(..., classes = "lo..=hi")]` gives a resource's
/// handles: its own is `lo`, the rest belong to the resources extending it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandleClasses {
    pub lo: u16,
    pub hi: u16,
}

impl HandleClasses {
    pub fn parse(value: &str) -> Option<Self> {
        let (lo, hi) = value.split_once("..=")?;
        let (lo, hi) = (lo.parse().ok()?, hi.parse().ok()?);
        (lo <= hi).then_some(Self { lo, hi })
    }

    /// Whether `inner` lies past this range's own class and inside the rest.
    #[must_use]
    pub fn encloses(self, inner: Self) -> bool {
        self.lo < inner.lo && inner.hi <= self.hi
    }

    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        self.lo <= other.hi && other.lo <= self.hi
    }
}

impl std::fmt::Display for HandleClasses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}..={}", self.lo, self.hi)
    }
}

/// The classes these attributes declare, if any.
pub fn declared_handle_classes(attrs: &[Attribute]) -> Option<HandleClasses> {
    attrs.iter().find_map(|a| {
        if a.name != CM {
            return None;
        }
        a.kv_value("classes").and_then(HandleClasses::parse)
    })
}

impl CmBoundary {
    /// Returns the `CmImport` payload if this boundary is an interface import.
    pub fn as_import(&self) -> Option<&CmImport> {
        match self {
            CmBoundary::Import(cm) => Some(cm),
            CmBoundary::Canonical { .. } | CmBoundary::WorldImport(_) | CmBoundary::Name(_) => None,
        }
    }

    /// Returns the bare function name if this boundary is a world-level
    /// function import (Phase 9).
    pub fn as_world_import(&self) -> Option<&str> {
        match self {
            CmBoundary::WorldImport(func) => Some(func),
            CmBoundary::Canonical { .. } | CmBoundary::Import(_) | CmBoundary::Name(_) => None,
        }
    }

    /// Returns the CM-side identifier carried by this boundary.
    ///
    /// - `Canonical` returns `None` (canonical built-ins are addressed by a
    ///   `(namespace, name)` pair, not by a single string identifier).
    /// - `Import` reconstructs the full path
    ///   `"namespace:package/interface[@version][#function]"` from the parsed
    ///   components.
    /// - `Name` returns the bare CM-side name.
    pub fn cm_identifier(&self) -> Option<String> {
        match self {
            CmBoundary::Canonical { .. } => None,
            CmBoundary::Import(cm) => Some(cm.full_path()),
            CmBoundary::WorldImport(func) => Some(func.clone()),
            CmBoundary::Name(s) => Some(s.clone()),
        }
    }
}

/// Parsed Component Model import path
/// e.g., "wasi:cli/stdout@0.3.0-rc-2025-09-16#write-via-stream"
#[derive(Debug, Clone)]
pub struct CmImport {
    /// Namespace (e.g., "wasi")
    pub namespace: String,
    /// Package (e.g., "cli")
    pub package: String,
    /// Interface (e.g., "stdout")
    pub interface: String,
    /// Version (e.g., "0.3.0-rc-2025-09-16")
    pub version: Option<String>,
    /// Function name (e.g., "write-via-stream")
    pub function: Option<String>,
}

impl CmImport {
    /// Parse a CM import path string
    /// Format: "namespace:package/interface@version#function"
    /// Examples:
    ///   "wasi:cli/stdout@0.3.0-rc-2025-09-16#write-via-stream"
    ///   "wasi:cli/terminal-input@0.3.0-rc-2025-09-16"
    pub fn parse(s: &str) -> Option<CmImport> {
        // Split by '#' first to extract function name
        let (path, function) = if let Some(pos) = s.rfind('#') {
            (&s[..pos], Some(s[pos + 1..].to_string()))
        } else {
            (s, None)
        };

        // Split by '@' to extract version
        let (path, version) = if let Some(pos) = path.rfind('@') {
            (&path[..pos], Some(path[pos + 1..].to_string()))
        } else {
            (path, None)
        };

        // Split by ':' to extract namespace
        let (namespace, rest) = path.split_once(':')?;

        // Split by '/' to extract package and interface
        let (package, interface) = rest.split_once('/')?;

        Some(CmImport {
            namespace: namespace.to_string(),
            package: package.to_string(),
            interface: interface.to_string(),
            version,
            function,
        })
    }

    /// Get the full interface path (e.g., "wasi:cli/stdout@0.3.0-rc-2025-09-16")
    pub fn interface_path(&self) -> String {
        let mut path = format!("{}:{}/{}", self.namespace, self.package, self.interface);
        if let Some(ref ver) = self.version {
            path.push('@');
            path.push_str(ver);
        }
        path
    }

    /// Get the bare interface path without version or function
    /// (e.g., "wasi:cli/stdout").
    pub fn bare_path(&self) -> String {
        format!("{}:{}/{}", self.namespace, self.package, self.interface)
    }

    /// The interface name as a `use` writes it: `"wasi:cli/stdout@0.3.0"`.
    pub fn interface_path_as_written(&self) -> String {
        StrLit::new(self.interface_path()).as_written()
    }

    /// Whether `name`, an interface name written in a `use`, names this
    /// interface: a name without a version names it at any version.
    pub fn is_named_by(&self, name: &CmImport) -> bool {
        self.namespace == name.namespace
            && self.package == name.package
            && self.interface == name.interface
            && name
                .version
                .as_ref()
                .is_none_or(|v| self.version.as_ref() == Some(v))
    }

    /// Whether this is its package's default interface, the one named after the
    /// package (`acme:geo/geo`): what a Wado library exports.
    pub fn is_package_default(&self) -> bool {
        self.package.rsplit(':').next() == Some(self.interface.as_str())
    }

    /// Get the full path including the function fragment when present
    /// (e.g., "wasi:cli/stdout@0.3.0-rc-2025-09-16#write-via-stream").
    /// Reconstructs the canonical form parsed by `CmImport::parse`.
    pub fn full_path(&self) -> String {
        let path = self.interface_path();
        match &self.function {
            Some(f) => cm_function_path(&path, f),
            None => path,
        }
    }
}

/// Resource declaration like `resource Foo;` or `resource Foo<T> { fn method(...); }`
#[derive(Debug, Clone)]
pub struct ResourceDecl {
    pub id: AstId,
    pub name: String,
    pub name_span: Span,
    pub visibility: Visibility,
    /// Generic type parameters: `resource Future<T> { ... }`
    pub type_params: Vec<GenericParam>,
    /// The parent named by `resource Child extends Parent`, unresolved.
    /// See `docs/wep-2026-04-28-resource-inheritance.md`.
    pub parent: Option<Type>,
    pub attrs: Vec<Attribute>,
    /// Methods declared within the resource block. An operation of a resource
    /// with a host is a signature only, since a CM import backs it; one of a
    /// resource with none may carry a default implementation.
    pub methods: Vec<Function>,
    pub doc: Option<String>,
    pub span: Span,
}

impl ResourceDecl {
    /// Whether the host implements this resource: `#[cm]` on it or on any of
    /// its operations. `Stream<T>` and its kin declare none of their own, but
    /// their operations bind the canonical built-ins. A resource with no host
    /// is the program's own, and a guest value backs every handle of it (WEP:
    /// Guest-Backed Resources).
    #[must_use]
    pub fn has_host(&self) -> bool {
        let binds_cm = |attrs: &[Attribute]| attrs.iter().any(|a| a.name == CM);
        binds_cm(&self.attrs) || self.methods.iter().any(|m| binds_cm(&m.attrs))
    }

    /// The operation releasing a handle of this resource, where it declares
    /// one.
    #[must_use]
    pub fn release_operation(&self) -> Option<&Function> {
        self.methods.iter().find(|m| m.releases_resource())
    }

    /// The CM name this resource's release operation binds. None where it
    /// declares none, or one no host answers. `Err` where it binds a name
    /// ending no handle.
    pub fn drop_cm_name(&self) -> Result<Option<String>, UnknownDrop> {
        let Some(release) = self.release_operation() else {
            return Ok(None);
        };
        for attr in &release.attrs {
            if let Some(CmBoundary::Name(name)) = &attr.cm_boundary
                && name != RESOURCE_DROP
                && !CanonicalIntrinsic::names_handle_end(name)
            {
                return Err(UnknownDrop {
                    cm_name: name.clone(),
                    span: attr.span,
                });
            }
        }
        Ok(release.attrs.iter().find_map(Attribute::cm_identifier))
    }
}

/// A release operation bound to a name that ends no handle.
#[derive(Debug, Clone)]
pub struct UnknownDrop {
    pub cm_name: String,
    pub span: Span,
}

/// World declaration
/// ```wado
/// world CliCommand {
///     import Stdout {
///         write_via_stream,
///     }
///     export async fn run() -> Result<(), ()>;
/// }
/// ```
#[derive(Debug, Clone)]
pub struct WorldDecl {
    pub id: AstId,
    pub name: String,
    pub name_span: Span,
    pub visibility: Visibility,
    pub attrs: Vec<Attribute>,
    pub imports: Vec<WorldImport>,
    pub exports: Vec<WorldExport>,
    pub span: Span,
}

impl WorldDecl {
    /// The interfaces the world imports and exports, as it names them.
    pub fn interfaces(&self) -> impl Iterator<Item = &Ident> {
        let imports = self.imports.iter().map(|import| &import.interface);
        imports.chain(self.exports.iter().filter_map(|export| match export {
            WorldExport::Interface(export) => Some(&export.interface),
            WorldExport::Function(_) => None,
        }))
    }
}

/// A world import declaration — a bare `import Stdout;`, WIT-faithful. Wado has
/// no `from "<package>"` or `as` qualification: every importable interface is a
/// `pub interface Foo` whose `#[cm("…")]` is the source of truth for its CM FQ
/// name, and resource methods and types reach call sites through ordinary `use`.
#[derive(Debug, Clone)]
pub struct WorldImport {
    pub interface: Ident,
    pub span: Span,
}

/// A world export declaration. Two shapes:
/// - Interface export (`export Foo;`) — references a `pub interface Foo`
///   declaration; the CM-side instance export is materialized by codegen
///   from the interface's functions and `#[cm("...")]`.
/// - Function export (`export [async] fn name(...) -> ret;`) — a direct
///   freestanding-function export. Used by synthetic worlds (test world)
///   and for WIT worlds whose export is a bare freestanding function.
#[derive(Debug, Clone)]
pub enum WorldExport {
    Interface(WorldExportInterface),
    Function(WorldExportFn),
}

#[derive(Debug, Clone)]
pub struct WorldExportInterface {
    pub interface: Ident,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct WorldExportFn {
    pub name: String,
    pub is_async: bool,
    pub params: Vec<Param>,
    /// `(` through `)` of the parameter list — see [`Function::params_span`].
    pub params_span: Span,
    pub return_type: Option<Type>,
    pub span: Span,
}

impl WorldExport {
    pub fn span(&self) -> Span {
        match self {
            WorldExport::Interface(i) => i.span,
            WorldExport::Function(f) => f.span,
        }
    }
}

/// Use declaration item with optional renaming
/// Supports simple imports, effect function imports, wildcard imports, and namespace imports:
/// - Simple: `name` or `name as alias`
/// - Effect functions: `Effect::{func1, func2}`
/// - Wildcard: `_` (load module without binding names)
/// - Namespace: `use name from "..."` (import entire module as namespace)
#[derive(Debug, Clone)]
pub enum UseItem {
    /// Simple import: `name`, `name as alias`, or `"ns:pkg/iface" as alias`
    Simple {
        /// `AstId` for the name identifier — used by LSP to record a use→def
        /// edge from the specifier name back to the imported symbol.
        id: AstId,
        name: String,
        spelling: UseNameSpelling,
        /// Span of just the `name` identifier (narrower than the whole item).
        name_span: Span,
        /// The name after `as`, which this import binds in place of `name`.
        alias: Option<Ident>,
    },
    /// Effect with functions: `Effect::{func1, func2}`
    InterfaceFunctions {
        /// `AstId` for the interface name, the site of its use→def edge.
        id: AstId,
        interface_name: String,
        /// Span of the interface name identifier — where the item starts.
        name_span: Span,
        /// The whole item, through its closing `}`.
        span: Span,
        functions: Vec<UseItemSimple>,
    },
    /// Wildcard import: `use _ from "..."` (load module for side effects only)
    Wildcard,
    /// Namespace import: `use name from "..."` (import entire module as namespace)
    Namespace(Ident),
}

impl UseItem {
    /// The names it gives of its own: each alias, or the namespace.
    pub fn given_names(&self) -> impl Iterator<Item = &Ident> {
        let (own, functions) = match self {
            Self::Simple { alias, .. } => (alias.as_ref(), &[][..]),
            Self::InterfaceFunctions { functions, .. } => (None, functions.as_slice()),
            Self::Namespace(ns) => (Some(ns), &[][..]),
            Self::Wildcard => (None, &[][..]),
        };
        own.into_iter()
            .chain(functions.iter().filter_map(|f| f.alias.as_ref()))
    }
}

/// The name a `use` specifier binds: the alias where one is written.
#[must_use]
pub fn bound_name<'a>(name: &'a str, alias: Option<&'a Ident>) -> &'a str {
    alias.map_or(name, |alias| &alias.name)
}

/// How a `use` item spells the name it imports.
#[derive(Debug, Clone)]
pub enum UseNameSpelling {
    Ident,
    /// A full interface name as a string (`"wasi:cli/stdout"`), which always
    /// takes `as`, since a string is no identifier to bind. The literal is
    /// kept for printing it back.
    InterfaceName(CmImport, StrLit),
}

/// Simple use item (used within effect function imports)
#[derive(Debug, Clone)]
pub struct UseItemSimple {
    /// `AstId` for the name, the site of its use→def edge.
    pub id: AstId,
    pub name: String,
    pub name_span: Span,
    /// The name after `as`, which this import binds in place of `name`.
    pub alias: Option<Ident>,
}

/// Generic attribute-value tree produced by `with { ... }` clauses.
///
/// Scalars and containers only — no identifier references or expressions,
/// per WEP 2026-04-12 (Kiln) §M5. Deterministic insertion order via
/// [`IndexMap`] keeps round-tripping and cache-key encoding stable.
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    String(StrLit),
    Int(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<AttrItem>),
    Object(AttrObject),
}

/// One element of an attribute array, with the span of its value, which is
/// what places a comment between two elements.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrItem {
    pub span: Span,
    pub value: AttrValue,
}

/// An attribute object's entries, in parse order, each keyed by its name.
pub type AttrObject = IndexMap<String, AttrEntry>;

/// The value at `key`, dropping the key span stored beside it.
#[must_use]
pub fn attr_value<'a>(object: &'a AttrObject, key: &str) -> Option<&'a AttrValue> {
    object.get(key).map(|entry| &entry.value)
}

/// One `key: value` entry of an attribute object. `key_span` is what lets a
/// reader point at the key rather than at the whole `with { … }`.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrEntry {
    pub key_span: Span,
    pub value_span: Span,
    pub value: AttrValue,
}

impl AttrValue {
    /// A string value the compiler writes itself.
    #[must_use]
    pub fn string(value: impl Into<String>) -> Self {
        Self::String(StrLit::new(value))
    }

    /// Borrow the inner string, if this is a [`AttrValue::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            AttrValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Borrow the inner object, if this is a [`AttrValue::Object`].
    #[must_use]
    pub fn as_object(&self) -> Option<&AttrObject> {
        match self {
            AttrValue::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The name a diagnostic gives this value's kind.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            AttrValue::String(_) => "string",
            AttrValue::Int(_) => "integer",
            AttrValue::Float(_) => "float",
            AttrValue::Bool(_) => "bool",
            AttrValue::Array(_) => "array",
            AttrValue::Object(_) => "object",
        }
    }
}

/// Import attributes for `with { ... }` clause.
///
/// Stores every key/value pair as a generic [`AttrValue`] tree, read through
/// the accessors below. A clause naming a [`Self::GENERATOR`] is Kiln's to
/// check; any other may carry only [`Self::STRING_KEYS`].
#[derive(Debug, Clone, Default)]
pub struct ImportAttributes {
    /// Top-level key/value entries, in parse order.
    pub entries: AttrObject,
    /// The braces, `{` through `}`.
    pub span: Span,
}

impl ImportAttributes {
    /// The key making the import a generated one.
    pub const GENERATOR: &str = "generator";

    /// The key saying how the file is read: the only one a generated import may
    /// carry beside [`Self::GENERATOR`], which receives it.
    pub const TYPE: &str = "type";

    /// Every other key a clause may carry, each taking a string.
    pub const STRING_KEYS: [&str; 10] = [
        Self::TYPE,
        "provider",
        "git",
        "ref",
        "directory",
        "registry",
        "package",
        "version",
        Self::PATH,
        Self::INTEGRITY,
    ];

    /// The keys giving a dependency's source inline, as a `[dependencies]`
    /// value gives it.
    pub const SOURCE_KEYS: [&str; 7] = [
        "git",
        "ref",
        "directory",
        "registry",
        "package",
        "version",
        Self::PATH,
    ];

    /// The key naming a dependency's directory, relative to the module that
    /// writes it.
    pub const PATH: &str = "path";

    /// The key pinning a remote file to the digest of its content.
    pub const INTEGRITY: &str = "integrity";

    fn get_str(&self, key: &str) -> Option<String> {
        assert!(
            Self::STRING_KEYS.contains(&key),
            "`{key}` is not a string key"
        );
        self.get(key)
            .and_then(AttrValue::as_str)
            .map(str::to_string)
    }

    #[must_use]
    pub fn version(&self) -> Option<String> {
        self.get_str("version")
    }

    /// Inline registry override for a single-file dependency source
    /// (`with { registry: "oci://…" }`).
    #[must_use]
    pub fn registry(&self) -> Option<String> {
        self.get_str("registry")
    }

    /// Real coordinate a `lib:` alias resolves to, for a single-file dependency
    /// source (`with { package: "ns:pkg" }`).
    #[must_use]
    pub fn package(&self) -> Option<String> {
        self.get_str("package")
    }

    /// Inline git repository URL for a single-file source dependency
    /// (`with { git: "https://…" }`).
    #[must_use]
    pub fn git(&self) -> Option<String> {
        self.get_str("git")
    }

    /// Inline git ref (tag, branch, or SHA) paired with [`ImportAttributes::git`]
    /// (`with { git: "…", ref: "main" }`).
    #[must_use]
    pub fn git_ref(&self) -> Option<String> {
        self.get_str("ref")
    }

    /// Subdirectory of a git repository holding the package (monorepo)
    /// (`with { git: "…", directory: "packages/foo" }`).
    #[must_use]
    pub fn directory(&self) -> Option<String> {
        self.get_str("directory")
    }

    /// Inline path source: a dependency's directory, relative to the module
    /// writing the clause (`with { path: "../greet" }`).
    #[must_use]
    pub fn path(&self) -> Option<String> {
        self.get_str(Self::PATH)
    }

    #[must_use]
    pub fn type_hint(&self) -> Option<String> {
        self.get_str(Self::TYPE)
    }

    /// The `integrity` entry, a remote file's pin as written.
    #[must_use]
    pub fn integrity(&self) -> Option<&AttrEntry> {
        self.entries.get(Self::INTEGRITY)
    }

    /// Whether the file is Wado source: the clause names neither a generator
    /// nor a `type`, whatever the path's extension.
    #[must_use]
    pub fn reads_as_source(&self) -> bool {
        !self.is_generated() && self.type_hint().is_none()
    }

    /// Whether the clause gives a dependency's source inline.
    #[must_use]
    pub fn gives_source(&self) -> bool {
        Self::SOURCE_KEYS
            .iter()
            .any(|key| self.entries.contains_key(*key))
    }

    /// Whether the clause names a Kiln generator (`with { generator: … }`),
    /// whatever its value.
    #[must_use]
    pub fn is_generated(&self) -> bool {
        self.entries.contains_key(Self::GENERATOR)
    }

    /// The generator's `module`, where it names one by a relative path.
    #[must_use]
    pub fn generator_path(&self) -> Option<&str> {
        let generator = self.get(Self::GENERATOR)?.as_object()?;
        attr_value(generator, "module")
            .and_then(AttrValue::as_str)
            .filter(|module| is_cwd_relative(module))
    }

    /// Inline provider source (`with { provider: "./ext.wado" }`): a Wado file
    /// compiled on-demand into a component that satisfies the imported
    /// dependency's guest-effect imports (research-cm-boundary-callbacks.md).
    /// The path comes with the span it is written at.
    #[must_use]
    pub fn provider_path(&self) -> Option<(&str, Span)> {
        let entry = self.entries.get("provider")?;
        Some((entry.value.as_str()?, entry.value_span))
    }

    /// Raw lookup for any top-level attribute.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&AttrValue> {
        attr_value(&self.entries, key)
    }
}

/// Symbol visibility ladder, orthogonal to `is_export` (the Component Model
/// surface flag). See docs/wep-2026-06-25-visibility-internal-pub-export.md.
///
/// The modifier as written. How far it reaches is a [`crate::reach::Reach`],
/// which only compares as a set: two path-scoped reaches need not nest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Visibility {
    /// No modifier: visible only within the defining file.
    #[default]
    Private,
    /// `internal("./p", …)`: visible to the defining file and the modules its
    /// paths match, which [`Module::path_scopes`] holds under this id.
    Within(AstId),
    /// `internal`: visible to other files in the same package.
    Internal,
    /// `pub`: visible to other Wado packages (the library API).
    Public,
}

impl Visibility {
    pub fn is_public(self) -> bool {
        matches!(self, Visibility::Public)
    }

    /// `internal`, with paths or without.
    pub fn is_internal(self) -> bool {
        matches!(self, Visibility::Internal | Visibility::Within(_))
    }

    pub fn reaches_beyond_file(self) -> bool {
        !matches!(self, Visibility::Private)
    }

    /// The modifier with a trailing space (`""` for file-private). A `Within`
    /// spells its paths out as source writes them from the module's `scopes`,
    /// and a one-line summary with none at hand elides them: `internal(…) `.
    pub fn keyword(self, scopes: Option<&PathScopes>) -> String {
        match (self, scopes) {
            (Visibility::Private, _) => String::new(),
            (Visibility::Within(id), Some(scopes)) => format!("{} ", scopes[&id].written()),
            (Visibility::Within(_), None) => "internal(…) ".to_string(),
            (Visibility::Internal, _) => "internal ".to_string(),
            (Visibility::Public, _) => "pub ".to_string(),
        }
    }
}

impl PathScope {
    /// `internal("./a.wado", "./g4/**")`, as source writes it.
    pub fn written(&self) -> String {
        let paths: Vec<String> = self.paths.iter().map(|p| p.path.as_written()).collect();
        format!("internal({})", paths.join(", "))
    }
}

/// Use declaration with ESM-like syntax:
/// `use {items} from "source"`
/// `use {items} from "source" with { version: "1.0" }`
/// `pub use {items} from "source"` (re-export)
#[derive(Debug, Clone)]
pub struct UseDecl {
    pub id: AstId,
    /// Leading `#[…]` attributes, distinct from the `with { … }` clause the
    /// `attributes` field carries.
    pub attrs: Vec<Attribute>,
    /// Re-export visibility; `Private` is a local import, not re-exported.
    pub visibility: Visibility,
    /// `export use`: the importing package's Component Model interface
    /// publishes each type it names.
    pub is_export: bool,
    /// Import source (e.g., "core:cli", "wasi:filesystem", "./utils.wado")
    pub source: StrLit,
    /// Span of the source string literal (without surrounding quotes in the
    /// start/end columns; used by LSP for path jumps).
    pub source_span: Span,
    /// `AstId` for the source string literal — use→def target when a cursor
    /// lands inside the `"./path"` portion of a use declaration.
    pub source_id: AstId,
    /// Items being imported
    pub items: Vec<UseItem>,
    /// `{` through `}` of the item list, `None` for the wildcard and namespace
    /// forms, which have no braces. The formatter needs the delimiters, not
    /// just the items, to know what a comment sits inside.
    pub items_span: Option<Span>,
    /// Optional import attributes
    pub attributes: Option<ImportAttributes>,
    pub span: Span,
}

impl UseDecl {
    /// Whether its `with` names a Kiln generator, the only `use` that reads
    /// what the generator writes.
    #[must_use]
    pub fn names_generator(&self) -> bool {
        self.attributes
            .as_ref()
            .is_some_and(ImportAttributes::is_generated)
    }
}

#[derive(Debug, Clone)]
pub struct Function {
    pub id: AstId,
    pub name: String,
    /// Span of the function name identifier alone (for LSP name-targeted queries).
    pub name_span: Span,
    pub visibility: Visibility,
    /// Whether this function is exported at the Component Model boundary (world export)
    pub is_export: bool,
    /// The world exports `export(World::name, …)` names this function as.
    pub export_targets: Vec<ExportTarget>,
    /// Whether this is an async function (`export async fn`).
    /// Async functions use `task return` instead of `return` to deliver results
    /// without terminating the function.
    pub is_async: bool,
    /// Generic type parameters: `fn swap<T>(a: T, b: T) -> T`
    pub type_params: Vec<GenericParam>,
    pub attrs: Vec<Attribute>,
    pub params: Vec<Param>,
    /// `(` through `)` of the parameter list. The formatter needs the
    /// delimiters, not just the parameters, to know what a comment sits inside.
    pub params_span: Span,
    pub return_type: Option<Type>,
    /// Whether the result is written `yield T`, as a walk's is: it yields any
    /// number of times.
    pub walks: bool,
    pub effects: Vec<EffectName>,
    /// Where `effects` came from. The formatter prints what the source wrote.
    pub effects_source: EffectsSource,
    /// The trait method whose `contract` clauses this hidden default method
    /// holds, where it is one. Each impl of that method calls it at its head.
    pub holds_contracts_of: Option<AstId>,
    /// Function body. None indicates a compiler built-in (bodyless declaration
    /// like `pub fn foo();`). Its leading [`AssertStmt::contract`] statements
    /// are the `contract` clauses written ahead of it.
    pub body: Option<Block>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Where a function's effects come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectsSource {
    /// The `with` clause written here, or its absence.
    Written,
    /// The enclosing trait's head, against which the method writes no clause.
    Inherited,
    /// `with ()` on a trait method, overriding a head that is not pure.
    Pure,
}

/// One `World::name` in `export(…)`: the world export a function provides.
#[derive(Debug, Clone)]
pub struct ExportTarget {
    /// The namespace in `ns::World::name`.
    pub namespace: Option<Ident>,
    /// The world, `World` in `World::name`.
    pub world: Ident,
    /// The export of that world, `name` in `World::name`.
    pub name: Ident,
    pub span: Span,
}

impl Function {
    /// Whether this operation of a resource releases its handle: the `drop`
    /// taking `self` by value. A `drop` that keeps the handle, or takes none,
    /// is an ordinary operation.
    #[must_use]
    pub fn releases_resource(&self) -> bool {
        self.name == "drop"
            && self
                .params
                .first()
                .is_some_and(|p| p.self_kind == SelfKind::Value)
    }

    /// The `contract` clauses: the leading statements of the body.
    pub fn contracts(&self) -> impl Iterator<Item = &AssertStmt> {
        self.body
            .iter()
            .flat_map(|body| &body.stmts)
            .map_while(Stmt::as_contract)
    }

    /// The `contract` clauses that bind this function, declared by the trait
    /// it is a method of or implements, else by itself.
    pub fn binding_contracts<'a>(
        &'a self,
        declaring_trait: Option<&'a TraitDecl>,
    ) -> Vec<&'a AssertStmt> {
        match declaring_trait {
            Some(t) => t.method_contracts(&self.name).collect(),
            None => self.contracts().collect(),
        }
    }

    /// How a call of this function lends its result, where it is a projection:
    /// one whose return type is written as a `&` or `&mut`.
    #[must_use]
    pub fn lends(&self) -> Option<RefKind> {
        self.return_type.as_ref().and_then(RefKind::from_ast)
    }

    /// Whether this is the default method a trait declares, hidden, to hold
    /// the `contract` clauses of one of its methods.
    pub fn is_contract_holder(&self) -> bool {
        self.holds_contracts_of.is_some()
    }

    /// Whether this is an `export fn` exported under its own name: an
    /// `export(…)` names the world exports it provides instead.
    #[must_use]
    pub fn exports_own_name(&self) -> bool {
        self.is_export && self.export_targets.is_empty()
    }

    /// The effects the source wrote here. Empty when the enclosing trait's
    /// head supplied them.
    pub fn written_effects(&self) -> &[EffectName] {
        match self.effects_source {
            EffectsSource::Written => &self.effects,
            EffectsSource::Inherited | EffectsSource::Pure => &[],
        }
    }

    /// Whether the Component Model supplies this declaration's body.
    pub fn is_cm_import(&self) -> bool {
        self.body.is_none() && self.attrs.iter().any(|a| a.cm_boundary.is_some())
    }

    /// The `#[unavailable]` attribute this declaration carries, if any. Present
    /// even when malformed, so the check that rejects it sees it.
    pub fn unavailable_attr(&self) -> Option<&Attribute> {
        self.attrs.iter().find(|a| a.name == UNAVAILABLE)
    }

    /// Why a site naming this declaration cannot call it. `None` where there is
    /// no `#[unavailable]`, and where `analyze` rejects one as saying nothing.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable_attr()?
            .unavailable_reason()
            .filter(|reason| !reason.is_empty())
    }
}

/// Self parameter kind: &self or &mut self
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfKind {
    None,
    /// By-value `self` receiver (`fn drop(self)`) — transfers ownership. Legal
    /// only on a resource; a use of the binding after such a call is a move
    /// error (WEP 2026-05-21).
    Value,
    Ref,
    MutRef,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub id: AstId,
    /// `#[allow(...)]` and anything else written before the parameter.
    pub attrs: Vec<Attribute>,
    pub name: String,
    /// Span of the parameter name identifier (or `self` token for self params).
    pub name_span: Span,
    pub ty: Type,
    pub self_kind: SelfKind,
    pub is_mut: bool,
    /// Optional default value expression: `fn foo(x: i32 = 0)`.
    /// Must be a pure expression (no effects). Only trailing parameters may have defaults.
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub id: AstId,
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let(Box<LetStmt>),
    Expr(ExprStmt),
    Return(ReturnStmt),
    /// `task return expr;` — delivers the async task result without terminating the function.
    /// Only valid inside `export async fn` bodies.
    TaskReturn(TaskReturnStmt),
    If(Box<IfExpr>),
    While(Box<WhileStmt>),
    For(Box<ForStmt>),
    ForOf(Box<ForOfStmt>),
    Loop(LoopStmt),
    Match(Box<MatchExpr>),
    Break(BreakStmt),
    Continue(ContinueStmt),
    Assert(Box<AssertStmt>),
    LabeledBlock(LabeledBlockStmt),
    /// A type/impl declaration local to the enclosing block: `struct`,
    /// `enum`, `variant`, `flags`, `type` (newtype), `impl`, or `trait`.
    /// Scoped to the block that writes it and in scope for the whole of it, so
    /// a use may precede the declaration. `Parser::at_local_item_start`
    /// decides which keywords start one; `Parser::visibility_prefixed_local_item_starts_at`
    /// gives a dedicated error for a `pub`/`internal`/`export` prefix, since a
    /// local item is always private.
    Item(Box<Item>),
    /// Placeholder for a statement that failed to parse, emitted by error
    /// recovery so a broken statement inside a block leaves a node (with a
    /// stable span/id) instead of vanishing. Inert in every later phase; the
    /// batch path is fail-fast and never sees it.
    Error(ErrorStmt),
}

/// Placeholder for a token run that failed to parse as a statement. See
/// [`Stmt::Error`].
#[derive(Debug, Clone)]
pub struct ErrorStmt {
    pub id: AstId,
    pub span: Span,
}

/// Labeled block statement: `LABEL: { ... }`
/// Creates a new scope with local bindings. The label is required to reduce syntactic ambiguity.
#[derive(Debug, Clone)]
pub struct LabeledBlockStmt {
    pub id: AstId,
    pub label: Ident,
    pub block: Block,
    pub span: Span,
}

/// Assert statement: `assert expr;` or `assert expr, "message";`
/// If the expression is false, prints a power-assert style error message and calls unreachable
#[derive(Debug, Clone)]
pub struct AssertStmt {
    pub id: AstId,
    pub condition: Expr,
    /// Optional message expression (typically a String literal or template string)
    pub message: Option<Expr>,
    /// Written as a `contract` clause, which the parser places at the front of
    /// the body: a precondition the caller owes.
    pub contract: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct LetStmt {
    pub id: AstId,
    /// `#[allow(...)]` and anything else written before the `let`.
    pub attrs: Vec<Attribute>,
    pub pattern: Pattern,
    /// Span of the pattern's leading token: exactly the identifier for
    /// `Ident`/`MutIdent` patterns, or the opening delimiter/constructor for
    /// destructuring patterns. For LSP name queries this is sufficient for the
    /// simple cases; richer pattern-internal positions can be derived from
    /// `pattern` itself.
    pub name_span: Span,
    pub is_mut: bool,
    pub ty: Option<Type>,
    /// Initializer expression, or `None` for uninitialized declarations (`let x: i32;`).
    pub value: Option<Expr>,
    /// Diverging `else` block of a `let PAT = EXPR else { ... };`. When present
    /// the pattern may be refutable: on a match its bindings enter the enclosing
    /// scope, otherwise this block runs and must diverge.
    pub else_block: Option<Block>,
    pub span: Span,
}

impl LetStmt {
    /// The pattern a `let … else` tests: an annotation is the type pattern it
    /// ascribes, keyed by this statement's id.
    pub fn else_pattern(&self) -> Cow<'_, Pattern> {
        match &self.ty {
            Some(ty) => Cow::Owned(Pattern::Typed {
                id: self.id,
                pattern: Box::new(self.pattern.clone()),
                ty: ty.clone(),
                span: self.name_span.merge(&ty.span()),
            }),
            None => Cow::Borrowed(&self.pattern),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExprStmt {
    pub id: AstId,
    pub expr: Expr,
    pub span: Span,
}

/// `return value;`, `resume value;` in an effect handler method, or `yield
/// value;` in a projection. Each hands its value to the caller.
#[derive(Debug, Clone)]
pub struct ReturnStmt {
    pub id: AstId,
    pub keyword: ReturnKeyword,
    pub value: Option<Expr>,
    pub span: Span,
}

/// Which keyword a [`ReturnStmt`] was written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnKeyword {
    Return,
    /// Hands the value to the operation's caller.
    Resume,
    /// Lends the value to the projection's caller.
    Yield,
}

impl ReturnKeyword {
    /// The keyword as source spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Return => "return",
            Self::Resume => "resume",
            Self::Yield => "yield",
        }
    }
}

/// `task return expr;` — delivers the async task result without terminating the function.
/// Only valid inside `export async fn` bodies.
#[derive(Debug, Clone)]
pub struct TaskReturnStmt {
    pub id: AstId,
    pub value: Expr,
    pub span: Span,
}

/// A single element in a let-chain condition
#[derive(Debug, Clone)]
pub enum ConditionElement {
    /// `let PAT = EXPR` — pattern match element. `pattern` is boxed to keep
    /// the variant compact (without it, the enum is dominated by the
    /// 300+ byte `Pattern` and clippy fires `large_enum_variant`).
    Let {
        pattern: Box<Pattern>,
        expr: Expr,
        span: Span,
    },
    /// `BOOL_EXPR` — boolean expression element
    Expr(Expr),
}

impl ConditionElement {
    #[must_use]
    pub fn span(&self) -> Span {
        match self {
            Self::Let { span, .. } => *span,
            Self::Expr(e) => e.span(),
        }
    }

    /// The operand's expression: a `let`'s scrutinee, or the bool itself.
    #[must_use]
    pub fn expr(&self) -> &Expr {
        match self {
            Self::Let { expr, .. } | Self::Expr(expr) => expr,
        }
    }
}

/// Condition in control flow statements: either a regular expression or a let chain.
/// Used in `if`, `while`, and `for` statements.
#[derive(Debug, Clone)]
pub enum Condition {
    /// Regular boolean expression: `if x > 0 { ... }` or `while x > 0 { ... }`
    Expr(Expr),
    /// Let chain: `&&`-joined operands holding at least one `let PAT = EXPR`,
    /// as in `if BOOL && let PAT = EXPR && let PAT2 = EXPR2 { ... }`. A plain
    /// `if let PAT = EXPR { ... }` is the chain of one Let element.
    LetChain {
        elements: Vec<ConditionElement>,
        span: Span,
    },
}

impl Condition {
    /// Whether it is the literal `true`: a loop it heads ends only by a jump.
    #[must_use]
    pub fn is_always_true(&self) -> bool {
        matches!(self, Self::Expr(Expr::Literal(lit)) if matches!(lit.value, Literal::Bool(true)))
    }
}

#[derive(Debug, Clone)]
pub struct WhileStmt {
    pub id: AstId,
    pub condition: Condition,
    pub body: Block,
    pub span: Span,
}

/// C-style for loop: `for (init; condition; update) { body }`
/// Also supports pattern conditions: `for init; let Some(x) = iter.next(); update { body }`
#[derive(Debug, Clone)]
pub struct ForStmt {
    pub id: AstId,
    /// Initialization statement (e.g., `let i = 0`)
    pub init: Option<Box<Stmt>>,
    /// Loop condition (e.g., `i < 10` or `let Some(x) = iter.next()`)
    pub condition: Option<Condition>,
    /// Update expression (e.g., `i = i + 1`)
    pub update: Option<Expr>,
    pub body: Block,
    pub span: Span,
}

/// For-of loop: `for let item of array { body }`
/// Iterates over elements of a `List<T>`
#[derive(Debug, Clone)]
pub struct ForOfStmt {
    pub id: AstId,
    /// Pattern to bind each element (Ident for simple, Struct/Tuple for destructuring)
    pub binding: Pattern,
    /// Whether the binding is mutable
    pub is_mut: bool,
    /// The array expression to iterate over
    pub iterable: Expr,
    pub body: Block,
    pub span: Span,
}

/// Infinite loop: `loop { body }`
#[derive(Debug, Clone)]
pub struct LoopStmt {
    pub id: AstId,
    pub body: Block,
    pub span: Span,
}

/// Break statement: `break;`, `break label;`, or `break label: expr;`
#[derive(Debug, Clone)]
pub struct BreakStmt {
    pub id: AstId,
    /// Optional label to break to (for labeled blocks)
    pub label: Option<Ident>,
    /// Optional value to return from the labeled block
    pub value: Option<Box<Expr>>,
    pub span: Span,
}

impl BreakStmt {
    /// The label the statement names, where it names one.
    #[must_use]
    pub fn label_name(&self) -> Option<&str> {
        self.label.as_ref().map(|label| label.name.as_str())
    }
}

/// Continue statement: `continue;`
#[derive(Debug, Clone)]
pub struct ContinueStmt {
    pub id: AstId,
    pub span: Span,
}

impl Stmt {
    /// The `contract` clause this statement is, if it is one.
    pub fn as_contract(&self) -> Option<&AssertStmt> {
        match self {
            Stmt::Assert(clause) if clause.contract => Some(clause),
            _ => None,
        }
    }

    /// Returns the [`AstId`] for this statement.
    pub fn id(&self) -> AstId {
        match self {
            Stmt::Let(s) => s.id,
            Stmt::Expr(s) => s.id,
            Stmt::Return(s) => s.id,
            Stmt::TaskReturn(s) => s.id,
            Stmt::If(s) => s.id,
            Stmt::While(s) => s.id,
            Stmt::For(s) => s.id,
            Stmt::ForOf(s) => s.id,
            Stmt::Loop(s) => s.id,
            Stmt::Match(s) => s.id,
            Stmt::Break(s) => s.id,
            Stmt::Continue(s) => s.id,
            Stmt::Assert(s) => s.id,
            Stmt::LabeledBlock(s) => s.id,
            Stmt::Item(item) => item.id(),
            Stmt::Error(s) => s.id,
        }
    }

    /// Returns the source [`Span`] for this statement.
    pub fn span(&self) -> Span {
        match self {
            Stmt::Let(s) => s.span,
            Stmt::Expr(s) => s.span,
            Stmt::Return(s) => s.span,
            Stmt::TaskReturn(s) => s.span,
            Stmt::If(s) => s.span,
            Stmt::While(s) => s.span,
            Stmt::For(s) => s.span,
            Stmt::ForOf(s) => s.span,
            Stmt::Loop(s) => s.span,
            Stmt::Match(s) => s.span,
            Stmt::Break(s) => s.span,
            Stmt::Continue(s) => s.span,
            Stmt::Assert(s) => s.span,
            Stmt::LabeledBlock(s) => s.span,
            Stmt::Item(item) => item.span(),
            Stmt::Error(s) => s.span,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Expr {
    Ident(IdentExpr),
    Literal(LiteralExpr),
    Binary(Box<BinaryExpr>),
    Unary(Box<UnaryExpr>),
    Assign(Box<AssignExpr>),
    CompoundAssign(Box<CompoundAssignExpr>),
    ComparisonChain(Box<ComparisonChainExpr>),
    Call(Box<CallExpr>),
    MethodCall(Box<MethodCallExpr>),
    StaticMethodCall(Box<StaticMethodCallExpr>),
    FieldAccess(Box<FieldAccessExpr>),
    Index(Box<IndexExpr>),
    Block(Box<Block>),
    If(Box<IfExpr>),
    Match(Box<MatchExpr>),
    Matches(Box<MatchesExpr>),
    Closure(Box<ClosureExpr>),
    TemplateString(Box<TemplateStringExpr>),
    /// A template literal a path tags: `` sql`… ${x} …` ``. A call of the
    /// tag on the template's holes, not a string
    /// (`docs/wep-2026-01-10-tagged-template-literals.md`).
    TaggedTemplate(Box<TaggedTemplateExpr>),
    Cast(Box<CastExpr>),
    StructLiteral(Box<StructLiteralExpr>),
    TupleLiteral(Box<TupleLiteralExpr>),
    /// Tuple comprehension: `[for let v of tuple { expr }]`, one result element
    /// per source element. See `docs/wep-2026-03-14-variadic-type-parameters.md`.
    TupleComprehension(Box<TupleComprehensionExpr>),
    /// Labeled block expression: `label: { ... }` where the last expression is the value
    LabeledBlock(Box<LabeledBlockExpr>),
    /// Postfix `?` operator for error propagation on `Result<T, E>` and `Option<T>`.
    TryOp(Box<TryOpExpr>),
    /// Spread expression inside a tuple literal: `[..expr]`
    /// At compile time, splices the tuple's elements into the enclosing tuple.
    Spread(Box<Expr>, Span),
    /// Range expression: `a..<b` (exclusive) or `a..=b` (inclusive)
    Range(Box<RangeExpr>),
    /// Effect handler installation block: `with E1 => h1, E2 => h2 do { body }`.
    /// See `docs/wep-2026-04-11-effect-handler.md`.
    WithHandler(Box<WithHandlerExpr>),
    /// Placeholder for an expression that failed to parse, emitted by error
    /// recovery so one malformed expression doesn't discard its enclosing
    /// statement or list (e.g. a broken argument in a call). Resolves to
    /// `ResolvedType::Error` in the elaborator; the batch path never sees it
    /// because it is fail-fast on the first syntax error.
    Error(ErrorExpr),
}

/// Placeholder for a token run that failed to parse as an expression. See
/// [`Expr::Error`].
#[derive(Debug, Clone)]
pub struct ErrorExpr {
    pub id: AstId,
    pub span: Span,
}

/// `with E1 => h1, E2 => h2 do { body }` — installs effect handlers for the
/// duration of `body`. The block's value is the value of `body`.
#[derive(Debug, Clone)]
pub struct WithHandlerExpr {
    pub id: AstId,
    pub handlers: Vec<EffectHandlerBinding>,
    pub body: Block,
    /// Span of the contextual `do` keyword. It lexes as an identifier, so this
    /// is the only way to tell it from a variable.
    pub do_span: Span,
    pub span: Span,
}

/// A single `Effect => handler` binding inside `with ... do`.
///
/// `effect` is `None` for handler bundling: `with &mut value do { ... }`
/// installs the value as a handler for every effect it implements.
///
/// The effect is stored as a full `Type`, which lets the parser accept
/// generic effect names (e.g., `Stream<u8>`) without losing information;
/// later compiler phases decide which forms they actually support.
#[derive(Debug, Clone)]
pub struct EffectHandlerBinding {
    pub id: AstId,
    /// Effect type on the LHS of `=>` (e.g., `Stdout`, `Stream<u8>`). `None`
    /// for bundled handlers (`with &mut value do { ... }`).
    pub effect: Option<Type>,
    /// Handler expression, e.g., `&mut mock`.
    pub handler: Expr,
    pub span: Span,
}

/// Labeled block expression: `label: { ... }` that produces a value
/// The value is the last expression in the block (if any).
#[derive(Debug, Clone)]
pub struct LabeledBlockExpr {
    pub id: AstId,
    pub label: Ident,
    pub block: Block,
    pub span: Span,
}

/// Postfix `?` operator: `expr?`
#[derive(Debug, Clone)]
pub struct TryOpExpr {
    pub id: AstId,
    pub expr: Expr,
    pub span: Span,
}

/// Range kind: exclusive (..<) or inclusive (..=)
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RangeKind {
    Exclusive,
    Inclusive,
}

impl RangeKind {
    /// The operator that writes this kind: `..<` or `..=`.
    pub fn operator(self) -> &'static str {
        match self {
            RangeKind::Exclusive => "..<",
            RangeKind::Inclusive => "..=",
        }
    }
}

/// Range expression: `start..<end` or `start..=end`
#[derive(Debug, Clone)]
pub struct RangeExpr {
    pub id: AstId,
    pub start: Expr,
    pub end: Expr,
    pub kind: RangeKind,
    pub span: Span,
}

impl Expr {
    /// Whether this is `move place`, which gives the place's value away.
    pub fn is_move(&self) -> bool {
        matches!(self, Expr::Unary(unary) if unary.op == UnaryOp::Move)
    }

    /// The operand of every cast this expression starts with: `x` of
    /// `(x as T) as U`.
    pub fn past_casts(&self) -> &Expr {
        match self {
            Expr::Cast(cast) => cast.expr.past_casts(),
            _ => self,
        }
    }

    /// The call this expression marks `vouched`, or the expression itself.
    pub fn past_vouched(&self) -> &Expr {
        match self {
            Expr::Unary(unary) if unary.op == UnaryOp::Vouched => &unary.expr,
            _ => self,
        }
    }

    /// The places this expression writes by `=`, destructuring or a compound
    /// assignment, in the order it writes them; none for any other expression.
    pub fn assigned_places(&self) -> &[Expr] {
        match self {
            Expr::Assign(assign) => assign.places(),
            Expr::CompoundAssign(compound) => std::slice::from_ref(&compound.target),
            _ => &[],
        }
    }

    /// Returns the [`AstId`] for this expression.
    ///
    /// For `Expr::Spread(inner, _)` the id of the inner expression is returned,
    /// since spread is a compile-time splice operation without its own identity.
    pub fn id(&self) -> AstId {
        match self {
            Expr::Ident(e) => e.id,
            Expr::Literal(e) => e.id,
            Expr::Binary(e) => e.id,
            Expr::Unary(e) => e.id,
            Expr::Assign(e) => e.id,
            Expr::CompoundAssign(e) => e.id,
            Expr::ComparisonChain(e) => e.id,
            Expr::Call(e) => e.id,
            Expr::MethodCall(e) => e.id,
            Expr::StaticMethodCall(e) => e.id,
            Expr::FieldAccess(e) => e.id,
            Expr::Index(e) => e.id,
            Expr::Block(e) => e.id,
            Expr::If(e) => e.id,
            Expr::Match(e) => e.id,
            Expr::Matches(e) => e.id,
            Expr::Closure(e) => e.id,
            Expr::TemplateString(e) => e.id,
            Expr::TaggedTemplate(e) => e.id,
            Expr::Cast(e) => e.id,
            Expr::StructLiteral(e) => e.id,
            Expr::TupleLiteral(e) => e.id,
            Expr::TupleComprehension(e) => e.id,
            Expr::LabeledBlock(e) => e.id,
            Expr::TryOp(e) => e.id,
            Expr::Spread(inner, _) => inner.id(),
            Expr::Range(e) => e.id,
            Expr::WithHandler(e) => e.id,
            Expr::Error(e) => e.id,
        }
    }

    /// Get the source span for this expression
    pub fn span(&self) -> Span {
        match self {
            Expr::Ident(e) => e.span,
            Expr::Literal(e) => e.span,
            Expr::Binary(e) => e.span,
            Expr::Unary(e) => e.span,
            Expr::Assign(e) => e.span,
            Expr::CompoundAssign(e) => e.span,
            Expr::ComparisonChain(e) => e.span,
            Expr::Call(e) => e.span,
            Expr::MethodCall(e) => e.span,
            Expr::StaticMethodCall(e) => e.span,
            Expr::FieldAccess(e) => e.span,
            Expr::Index(e) => e.vouched.unwrap_or(e.span),
            Expr::Block(e) => e.span,
            Expr::If(e) => e.span,
            Expr::Match(e) => e.span,
            Expr::Matches(e) => e.span,
            Expr::Closure(e) => e.span,
            Expr::TemplateString(e) => e.span,
            Expr::TaggedTemplate(e) => e.span,
            Expr::Cast(e) => e.span,
            Expr::StructLiteral(e) => e.span,
            Expr::TupleLiteral(e) => e.span,
            Expr::TupleComprehension(e) => e.span,
            Expr::LabeledBlock(e) => e.span,
            Expr::TryOp(e) => e.span,
            Expr::Spread(_, span) => *span,
            Expr::Range(e) => e.span,
            Expr::WithHandler(e) => e.span,
            Expr::Error(e) => e.span,
        }
    }

    /// Create a copy of this expression with an updated span.
    /// Used for parenthesized expressions to include the parens in the span.
    pub fn with_span(self, new_span: Span) -> Expr {
        match self {
            Expr::Ident(mut e) => {
                e.span = new_span;
                Expr::Ident(e)
            }
            Expr::Literal(mut e) => {
                e.span = new_span;
                Expr::Literal(e)
            }
            Expr::Binary(mut e) => {
                e.span = new_span;
                Expr::Binary(e)
            }
            Expr::Unary(mut e) => {
                e.span = new_span;
                Expr::Unary(e)
            }
            Expr::Assign(mut e) => {
                e.span = new_span;
                Expr::Assign(e)
            }
            Expr::CompoundAssign(mut e) => {
                e.span = new_span;
                Expr::CompoundAssign(e)
            }
            Expr::ComparisonChain(mut e) => {
                e.span = new_span;
                Expr::ComparisonChain(e)
            }
            Expr::Call(mut e) => {
                e.span = new_span;
                Expr::Call(e)
            }
            Expr::MethodCall(mut e) => {
                e.span = new_span;
                Expr::MethodCall(e)
            }
            Expr::StaticMethodCall(mut e) => {
                e.span = new_span;
                Expr::StaticMethodCall(e)
            }
            Expr::FieldAccess(mut e) => {
                e.span = new_span;
                Expr::FieldAccess(e)
            }
            Expr::Index(mut e) => {
                e.span = new_span;
                Expr::Index(e)
            }
            Expr::Block(mut e) => {
                e.span = new_span;
                Expr::Block(e)
            }
            Expr::If(mut e) => {
                e.span = new_span;
                Expr::If(e)
            }
            Expr::Match(mut e) => {
                e.span = new_span;
                Expr::Match(e)
            }
            Expr::Matches(mut e) => {
                e.span = new_span;
                Expr::Matches(e)
            }
            Expr::Closure(mut e) => {
                e.span = new_span;
                Expr::Closure(e)
            }
            Expr::TemplateString(mut e) => {
                e.span = new_span;
                Expr::TemplateString(e)
            }
            Expr::TaggedTemplate(mut e) => {
                e.span = new_span;
                Expr::TaggedTemplate(e)
            }
            Expr::Cast(mut e) => {
                e.span = new_span;
                Expr::Cast(e)
            }
            Expr::StructLiteral(mut e) => {
                e.span = new_span;
                Expr::StructLiteral(e)
            }
            Expr::TupleLiteral(mut e) => {
                e.span = new_span;
                Expr::TupleLiteral(e)
            }
            Expr::TupleComprehension(mut e) => {
                e.span = new_span;
                Expr::TupleComprehension(e)
            }
            Expr::LabeledBlock(mut e) => {
                e.span = new_span;
                Expr::LabeledBlock(e)
            }
            Expr::TryOp(mut e) => {
                e.span = new_span;
                Expr::TryOp(e)
            }
            Expr::Spread(inner, _) => Expr::Spread(inner, new_span),
            Expr::Range(mut e) => {
                e.span = new_span;
                Expr::Range(e)
            }
            Expr::WithHandler(mut e) => {
                e.span = new_span;
                Expr::WithHandler(e)
            }
            Expr::Error(mut e) => {
                e.span = new_span;
                Expr::Error(e)
            }
        }
    }
}

/// Type cast expression: `expr as Type`
#[derive(Debug, Clone)]
pub struct CastExpr {
    pub id: AstId,
    pub expr: Expr,
    pub target_type: Type,
    pub span: Span,
}

/// Struct literal expression: `Point { x: 10, y: 20 }` or implicit `{ x: 10, y: 20 }`
#[derive(Debug, Clone)]
pub struct StructLiteralExpr {
    pub id: AstId,
    /// The struct type written. None for implicit struct literals like `{ x: 1, y: 2 }`
    /// which require type context (e.g., `let p: Point = { x: 1, y: 2 }`).
    pub path: Option<TypePath>,
    /// Turbofish arguments pinning a generic struct's parameters,
    /// `Box::<i32> { value: 1 }`. Empty where the literal writes none.
    pub type_args: Vec<Type>,
    pub fields: Vec<StructLiteralField>,
    /// Spread bases (`{ ..a, field: v, ..b }`) in source order, each supplying
    /// the fields the literal does not list explicitly. See WEP: Literal Spread.
    pub spreads: Vec<StructLiteralSpread>,
    /// Whether the original source had a trailing comma (for formatting purposes).
    /// Multiline formatting is used when this is true.
    pub has_trailing_comma: bool,
    pub span: Span,
}

/// A `..base` spread element inside a struct/key-value literal.
#[derive(Debug, Clone)]
pub struct StructLiteralSpread {
    pub expr: Box<Expr>,
    /// Explicit fields appearing before this spread in source order.
    pub field_pos: usize,
    pub span: Span,
}

/// A struct/key-value literal member in source order, with its index into the
/// owning `StructLiteralExpr`'s `spreads` / `fields` list.
pub enum LiteralMember<'a> {
    Spread(usize, &'a StructLiteralSpread),
    Field(usize, &'a StructLiteralField),
}

impl LiteralMember<'_> {
    pub fn span(&self) -> Span {
        match self {
            LiteralMember::Spread(_, sp) => sp.span,
            LiteralMember::Field(_, f) => f.span,
        }
    }

    /// `AstId` of the member's value expression — the node a same-line trailing
    /// comment attaches to, since it is the member's last-ending node.
    pub fn value_id(&self) -> AstId {
        match self {
            LiteralMember::Spread(_, sp) => sp.expr.id(),
            LiteralMember::Field(_, f) => f.value.id(),
        }
    }
}

impl StructLiteralExpr {
    /// Members in source order (spreads interleaved with fields via `field_pos`).
    /// Every pass that walks members shares this order so last-wins / insert
    /// order stay in lockstep.
    pub fn members(&self) -> Vec<LiteralMember<'_>> {
        let mut out = Vec::with_capacity(self.fields.len() + self.spreads.len());
        let mut si = 0;
        for pos in 0..=self.fields.len() {
            while si < self.spreads.len() && self.spreads[si].field_pos == pos {
                out.push(LiteralMember::Spread(si, &self.spreads[si]));
                si += 1;
            }
            if pos < self.fields.len() {
                out.push(LiteralMember::Field(pos, &self.fields[pos]));
            }
        }
        out
    }
}

/// A field in a struct literal: `x: 10` or `x` (shorthand)
#[derive(Debug, Clone)]
pub struct StructLiteralField {
    pub name: String,
    /// The string literal that spelled `name`, where one did.
    pub quoted: Option<StrLit>,
    /// `AstId` of the field name, for cursor-based navigation (jump-to-def).
    pub name_id: AstId,
    /// Span of just the field name token.
    pub name_span: Span,
    pub value: Expr,
    /// Whether this field uses shorthand syntax `{ x }` instead of `{ x: x }`
    pub is_shorthand: bool,
    pub span: Span,
}

/// Tuple literal expression: `[1, 2, 3]` or `[1, "hello", true]`
/// This uses bracket syntax following TypeScript conventions.
/// Can be coerced to `List<T>` when all elements have the same type.
#[derive(Debug, Clone)]
pub struct TupleLiteralExpr {
    pub id: AstId,
    pub elements: Vec<Expr>,
    pub span: Span,
}

/// Tuple comprehension: `[for let v of tuple { expr }]`.
///
/// The source tuple is walked at compile time and `body` evaluated once per
/// element, so the result is a tuple of the same arity. `[for let [i, v] of
/// tuple.enumerate() { expr }]` binds the element index alongside the value.
#[derive(Debug, Clone)]
pub struct TupleComprehensionExpr {
    pub id: AstId,
    /// Element binding: an ident, or `[i, v]` under `.enumerate()`.
    pub binding: Pattern,
    /// The source tuple, as written — `t.enumerate()` included, so the form is
    /// recognised where the statement for-of recognises it.
    pub iterable: Expr,
    /// The per-element expression, written inside braces.
    pub body: Expr,
    pub span: Span,
}

/// Assignment expression: `x = value`, `x.field = value`, or a destructuring
/// assignment `[a, b] = value`.
#[derive(Debug, Clone)]
pub struct AssignExpr {
    pub id: AstId,
    pub target: AssignTarget,
    pub value: Expr,
    pub span: Span,
}

/// What an assignment writes.
#[derive(Debug, Clone)]
pub enum AssignTarget {
    /// `place = value`.
    Place(Expr),
    /// `[p0, p1, …] = value`: each element of `value` to its own place.
    Destructuring { places: Vec<Expr>, span: Span },
}

impl AssignExpr {
    /// The places this assignment writes, in the order it writes them.
    pub fn places(&self) -> &[Expr] {
        match &self.target {
            AssignTarget::Place(place) => std::slice::from_ref(place),
            AssignTarget::Destructuring { places, .. } => places,
        }
    }
}

/// Compound assignment operators
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompoundAssignOp {
    Add,    // +=
    Sub,    // -=
    Mul,    // *=
    Div,    // /=
    Mod,    // %=
    BitAnd, // &=
    BitOr,  // |=
    BitXor, // ^=
    Shl,    // <<=
    Shr,    // >>=
}

/// Compound assignment expression: `x += value`
#[derive(Debug, Clone)]
pub struct CompoundAssignExpr {
    pub id: AstId,
    pub target: Expr,
    pub op: CompoundAssignOp,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct IdentExpr {
    pub id: AstId,
    pub name: String,
    pub span: Span,
    /// When the identifier is a qualified path like `Color::Red`, each segment
    /// carries its own [`AstId`] and span so LSP navigation can pinpoint which
    /// segment the cursor is on. Empty for simple identifiers. For a qualified
    /// path with N segments, this has N entries in left-to-right order; the
    /// last entry's name matches the suffix of `name` after the final `::`.
    pub segments: Vec<Ident>,
    /// Turbofish type arguments attached to this identifier when it appears
    /// as a bare expression (e.g. `identity::<i32>` in `let f = identity::<i32>;`).
    /// Call-site turbofish (`identity::<i32>(x)`) is recorded on `CallExpr.type_args`
    /// instead, so this is empty for identifiers used directly as a call callee.
    pub type_args: Vec<Type>,
    /// Whether `type_args` were written on the path's prefix
    /// (`Maybe::<i32>::Nothing`) rather than after its last segment.
    pub type_args_on_prefix: bool,
}

/// The qualifier of `_::Case`, which leaves the case's type to inference.
pub const INFERRED_QUALIFIER: &str = "_";

impl IdentExpr {
    /// A bare `name`, as a rewrite synthesizes one.
    pub fn bare(id: AstId, name: &str, span: Span) -> Expr {
        Expr::Ident(Self {
            id,
            name: name.to_string(),
            span,
            segments: Vec::new(),
            type_args: Vec::new(),
            type_args_on_prefix: false,
        })
    }

    /// The node spelling what the path names, its last segment or a bare name
    /// itself: where the path's use→def edge is recorded.
    pub fn name_id(&self) -> AstId {
        self.segments.last().map_or(self.id, |segment| segment.id)
    }

    /// The segment naming the path's *owner*: `Color` in `Color::Red` and in
    /// `ns::Color::Red` — the one before the member, so a namespace qualifier
    /// ahead of the owner does not stand in for it. `None` for a bare name,
    /// which qualifies nothing.
    pub fn owner_segment(&self) -> Option<&Ident> {
        self.segments.get(self.owner_index()?)
    }

    /// Where [`Self::owner_segment`] sits, for a caller that also needs what
    /// qualifies it — the `ns` of `ns::Color::Red`.
    pub fn owner_index(&self) -> Option<usize> {
        if self.has_inferred_qualifier() {
            return None;
        }
        self.segments.len().checked_sub(2)
    }

    /// Whether the path is `_::Case`, whose owner is the expected type.
    pub fn has_inferred_qualifier(&self) -> bool {
        matches!(self.segments.as_slice(), [qualifier, _] if qualifier.name == INFERRED_QUALIFIER)
    }

    /// The path's last segment, or the bare name: `Red` in `Color::Red` and in `Red`.
    pub fn case_name(&self) -> &str {
        self.segments.last().map_or(&self.name, |seg| &seg.name)
    }
}

/// One written name that is a node of its own.
#[derive(Debug, Clone)]
pub struct Ident {
    pub id: AstId,
    pub name: String,
    pub span: Span,
}

/// `a::b::c`, as the segments spell it.
#[must_use]
pub fn joined_segments(segments: &[Ident]) -> String {
    let names: Vec<&str> = segments
        .iter()
        .map(|segment| segment.name.as_str())
        .collect();
    names.join("::")
}

/// The type a struct literal or a struct pattern names: `Point`, `geo::Point`.
#[derive(Debug, Clone)]
pub struct TypePath {
    /// The path as written.
    pub name: String,
    /// Never empty; the last one names the type.
    pub segments: Vec<Ident>,
}

impl TypePath {
    #[must_use]
    pub fn new(segments: Vec<Ident>) -> Self {
        assert!(!segments.is_empty(), "a path names something");
        Self {
            name: joined_segments(&segments),
            segments,
        }
    }

    /// The site naming the type, where its resolution is recorded.
    #[must_use]
    pub fn id(&self) -> AstId {
        self.segments[self.segments.len() - 1].id
    }

    /// What is written ahead of the type's own name.
    #[must_use]
    pub fn qualifier(&self) -> &[Ident] {
        &self.segments[..self.segments.len() - 1]
    }
}

#[derive(Debug, Clone)]
pub struct LiteralExpr {
    pub id: AstId,
    pub value: Literal,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Literal {
    /// Numeric literal: raw source text (e.g. `"42"`, `"0xFF"`, `"3.14"`). Its
    /// type comes from its context.
    Number(String),
    /// String literal: its text as written (escape sequences not interpreted),
    /// and how the source quoted it, which says how to read the text.
    String(String, Quote),
    /// Byte-string literal `b"..."`, held as a string literal is. Lowers to a
    /// constant `List<u8>`.
    Bytes(String, Quote),
    /// Byte literal `b'x'`: raw source between quotes. Lowers to a `u8`.
    Byte(String),
    /// Char literal: raw source text between quotes (escape sequences not interpreted).
    Char(String),
    Bool(bool),
    Null,
    Unit,
    /// Compile-time location literal: `#file`
    LocationFile,
    /// Compile-time location literal: `#line`
    LocationLine,
    /// Compile-time location literal: `#function`
    LocationFunction,
    /// Compile-time data section literal: `#data`
    DataSection,
    /// Compile-time file include as string: `#include_str("path")`
    IncludeStr(StrLit),
    /// Compile-time file include as bytes: `#include_bytes("path")`
    IncludeBytes(StrLit),
}

#[derive(Debug, Clone)]
pub struct BinaryExpr {
    pub id: AstId,
    pub left: Expr,
    pub op: BinaryOp,
    pub right: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinaryOp {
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
}

impl BinaryOp {
    /// Whether this is `==`, `!=`, `<`, `<=`, `>` or `>=`.
    #[must_use]
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::NotEq | Self::Lt | Self::LtEq | Self::Gt | Self::GtEq
        )
    }

    /// Whether this is `&&` or `||`, whose right operand may not run.
    #[must_use]
    pub fn is_short_circuit(self) -> bool {
        matches!(self, Self::And | Self::Or)
    }

    /// Whether this answers a number: an arithmetic, bitwise or shift operator.
    #[must_use]
    pub fn is_numeric(self) -> bool {
        match self {
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Mod
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::Shl
            | Self::Shr => true,
            Self::Eq
            | Self::NotEq
            | Self::Lt
            | Self::LtEq
            | Self::Gt
            | Self::GtEq
            | Self::And
            | Self::Or => false,
        }
    }
}

/// A comparison in a chain (e.g., the `< b` part of `a < b < c`)
#[derive(Debug, Clone)]
pub struct ChainedComparison {
    pub id: AstId,
    pub op: BinaryOp,
    pub right: Expr,
    pub op_span: Span,
}

/// Comparison chain expression: `a < b < c` or `0 <= x <= 100`
#[derive(Debug, Clone)]
pub struct ComparisonChainExpr {
    pub id: AstId,
    pub first: Expr,
    pub comparisons: Vec<ChainedComparison>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct UnaryExpr {
    pub id: AstId,
    pub op: UnaryOp,
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
    Ref,
    MutRef,
    /// `vouched call`: the caller vouches for the callee's contract, so only
    /// a build under `-f contract-checks` checks it. A marked subscript is
    /// [`IndexExpr::vouched`] instead.
    Vouched,
    /// `move place`: the value of the place, given away (WEP: Second-Class
    /// References).
    Move,
}

#[derive(Debug, Clone)]
pub struct CallExpr {
    pub id: AstId,
    pub callee: Expr,
    /// Explicit type arguments for generic functions: `foo::<i32>(x)`
    pub type_args: Vec<Type>,
    pub args: Vec<Expr>,
    /// Whether the original source had a trailing comma (for formatting purposes).
    pub has_trailing_comma: bool,
    pub span: Span,
}

impl CallExpr {
    /// Whether this calls `builtin::<intrinsic>`. `builtin::` names
    /// `core:builtin` whatever the module declares, so the spelling identifies
    /// the callee.
    #[must_use]
    pub fn calls_builtin(&self, intrinsic: Intrinsic) -> bool {
        matches!(&self.callee, Expr::Ident(ident)
            if ident.name.strip_prefix("builtin::") == Some(intrinsic.name()))
    }
}

#[derive(Debug, Clone)]
pub struct MethodCallExpr {
    pub id: AstId,
    pub receiver: Expr,
    pub method: String,
    /// `AstId` of the method name token, for cursor-based navigation (jump-to-def).
    pub method_id: AstId,
    /// Span of just the method name token.
    pub method_span: Span,
    /// Explicit type arguments for generic methods: `obj.foo::<i32>(x)`
    pub type_args: Vec<Type>,
    pub args: Vec<Expr>,
    /// Whether the original source had a trailing comma (for formatting purposes).
    pub has_trailing_comma: bool,
    pub span: Span,
}

/// Static method call expression: `List::<i32>::with_capacity(100)` or `Point::origin()`
#[derive(Debug, Clone)]
pub struct StaticMethodCallExpr {
    pub id: AstId,
    /// The target type (e.g., `List<i32>` or `Point`)
    pub target_type: Type,
    /// The type a trait head's turbofish binds `Self` to: `S` in
    /// `Alpha::<Self = S>::go(…)`.
    pub self_type: Option<Type>,
    /// The method name (e.g., `with_capacity` or `origin`)
    pub method: String,
    /// `AstId` of the method name token, for cursor-based navigation (jump-to-def).
    pub method_id: AstId,
    /// Span of just the method name token.
    pub method_span: Span,
    /// Explicit type arguments for generic methods: `Box::<i32>::wrap_other::<String>(x)`
    pub type_args: Vec<Type>,
    /// Arguments to the method
    pub args: Vec<Expr>,
    /// Whether the original source had a trailing comma (for formatting purposes).
    pub has_trailing_comma: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FieldAccessExpr {
    pub id: AstId,
    pub expr: Expr,
    pub field: String,
    /// `AstId` of the field name token, for cursor-based navigation (jump-to-def).
    pub field_id: AstId,
    /// Span of just the field name token.
    pub field_span: Span,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct IndexExpr {
    pub id: AstId,
    pub expr: Expr,
    pub index: Expr,
    pub span: Span,
    /// The span of `vouched c[i]` where the subscript is marked. The mark
    /// sits on the subscript rather than around it, so the marked subscript is
    /// still the place `c[i]` to every rule that reads one.
    pub vouched: Option<Span>,
}

/// An `if`, in expression and in statement position alike.
#[derive(Debug, Clone)]
pub struct IfExpr {
    pub id: AstId,
    pub condition: Condition,
    pub then_block: Block,
    pub else_block: Option<Block>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct MatchExpr {
    pub id: AstId,
    pub expr: Expr,
    pub arms: Vec<MatchArm>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    /// Per-arm [`AstId`]. Allocated at the start of `parse_match_arm`,
    /// so leading comments preceding the arm — which the parser pins to
    /// the first id allocated in that source range — land on the arm
    /// rather than leaking into the pattern's first child id. The
    /// formatter reads `trivia.leading_of(arm.id)` and
    /// `trivia.trailing_of(arm.id)` to render arm-level comments.
    pub id: AstId,
    pub pattern: Pattern,
    /// Optional guard expression (the condition after `&&`)
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

/// Matches expression: `expr matches { pattern && guard }`
/// Returns true if the pattern matches and the optional guard is true.
#[derive(Debug, Clone)]
pub struct MatchesExpr {
    pub id: AstId,
    pub expr: Expr,
    pub pattern: Pattern,
    /// Optional guard expression (the condition after `&&`)
    pub guard: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    /// Plain identifier binding: `x`.
    Ident {
        id: AstId,
        name: String,
        span: Span,
    },
    /// Mutable identifier binding: `mut x`.
    MutIdent {
        id: AstId,
        name: String,
        /// The name's, as [`Self::Ident`]'s is: it leaves out the `mut`.
        span: Span,
    },
    /// Literal pattern: `42`, `"text"`, `null`. `id` keys what a literal that
    /// reaches the scrutinee's type through `From` dispatches to.
    Literal {
        id: AstId,
        value: Literal,
        span: Span,
    },
    Wildcard,
    Tuple(Vec<Pattern>, /* has_rest */ bool),
    /// Variant pattern: `Some(x)` or `None`
    Variant {
        variant_name: String,
        /// Optional qualifier for a qualified case pattern, e.g. `Option` in
        /// `Option::Some(x)`, `shapes::Op` in `shapes::Op::Wildcard`, or
        /// `Result<i32, E>` in `Result<i32, E>::Ok(v)`.
        variant_qualifier: Option<Type>,
        /// The `_` of `_::Case`, which leaves the qualifier to the scrutinee's
        /// type as a call form (`Some(x)`) does.
        inferred_qualifier: Option<Span>,
        /// `AstId` of the variant-name identifier in the pattern. Used to
        /// record use→def references for LSP navigation (cursor on `Some`
        /// inside a match arm jumps to the case's declaration site).
        name_id: AstId,
        /// Span of the variant-name identifier (not the whole pattern).
        name_span: Span,
        bindings: Vec<Pattern>,
        span: Span,
    },
    /// Struct destructuring pattern: `{ x, y }` or `Point { x, y }`
    Struct {
        /// Naming a type in pattern position is naming a declaration, so the
        /// walk answers for it and the consumer compares declarations rather
        /// than spellings.
        path: Option<TypePath>,
        fields: Vec<StructPatternField>,
        has_rest: bool,
        /// Whether the source ends the fields with a comma, which asks the
        /// formatter for one field per line.
        has_trailing_comma: bool,
        span: Span,
    },
    /// Or pattern: `Red | Blue` or `Some(x) | Other(x)`
    Or(Vec<Pattern>),
    /// Range pattern: `0..<10` or `'a'..='z'`
    Range {
        start: Box<Pattern>,
        end: Box<Pattern>,
        kind: RangeKind,
        span: Span,
    },
    /// Equality pattern: `== LIMIT` or `== tok::TK_FOO`. The operand is an
    /// `Ident` or a payload-free `Variant`, naming a constant.
    Equal {
        operand: Box<Pattern>,
        span: Span,
    },
    /// Type pattern: `input: HtmlInputElement`. Matches a value of `ty`, which
    /// `pattern` then binds. A `let` keeps a top-level ascription in `LetStmt::ty`.
    Typed {
        id: AstId,
        pattern: Box<Pattern>,
        ty: Type,
        span: Span,
    },
    /// Placeholder for a pattern that failed to parse, emitted by error
    /// recovery (e.g. a broken element in a tuple pattern or match-arm pattern)
    /// so the surrounding pattern list survives. Inert in every later phase;
    /// the batch path is fail-fast and never sees it.
    Error(Span),
}

/// The one name a pattern binds: `x` or `mut x`.
#[derive(Debug, Clone, Copy)]
pub struct PatternName<'a> {
    pub id: AstId,
    pub name: &'a str,
    pub span: Span,
    pub is_mut: bool,
}

impl Pattern {
    /// The name this pattern binds when it is one name, `x` or `mut x`.
    pub fn as_name(&self) -> Option<PatternName<'_>> {
        match self {
            Pattern::Ident { id, name, span } => Some(PatternName {
                id: *id,
                name,
                span: *span,
                is_mut: false,
            }),
            Pattern::MutIdent { id, name, span } => Some(PatternName {
                id: *id,
                name,
                span: *span,
                is_mut: true,
            }),
            Pattern::Literal { .. }
            | Pattern::Wildcard
            | Pattern::Tuple(..)
            | Pattern::Variant { .. }
            | Pattern::Struct { .. }
            | Pattern::Or(_)
            | Pattern::Range { .. }
            | Pattern::Equal { .. }
            | Pattern::Typed { .. }
            | Pattern::Error(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StructPatternField {
    /// The node's own id, whose [`AstIdSpace`] names the module that wrote it.
    pub id: AstId,
    pub field_name: String,
    /// The string literal that spelled `field_name`, where one did.
    pub quoted: Option<StrLit>,
    pub pattern: Pattern,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ClosureExpr {
    pub id: AstId,
    pub params: Vec<ClosureParam>,
    /// Explicit return type from `|params| -> Type body`, if written.
    pub return_type: Option<Type>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ClosureParam {
    pub id: AstId,
    /// `#[allow(...)]` and anything else written before the parameter.
    pub attrs: Vec<Attribute>,
    pub name: String,
    /// Span of the closure parameter name identifier.
    pub name_span: Span,
    pub ty: Option<Type>,
    pub is_mut: bool,
    pub default: Option<Expr>,
}

/// Template string expression: `Hello, ${name}!`
#[derive(Debug, Clone)]
pub struct TemplateStringExpr {
    pub id: AstId,
    /// Text as written, read as `quote` says.
    pub parts: Vec<TemplatePart>,
    pub quote: Quote,
    pub span: Span,
}

impl TemplateStringExpr {
    /// The hole expressions, in source order.
    pub fn interpolations(&self) -> impl Iterator<Item = &Expr> {
        self.parts.iter().filter_map(|part| match part {
            TemplatePart::Interpolation { expr, .. } => Some(expr.as_ref()),
            TemplatePart::String(_) => None,
        })
    }

    /// The literal segments as written — one more than the holes.
    #[must_use]
    pub fn raw_segments(&self) -> Vec<String> {
        let mut segments = vec![String::new()];
        for part in &self.parts {
            match part {
                TemplatePart::Interpolation { .. } => segments.push(String::new()),
                TemplatePart::String(raw) => segments
                    .last_mut()
                    .expect("starts with one segment")
                    .push_str(raw),
            }
        }
        segments
    }

    pub fn interpolations_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.parts.iter_mut().filter_map(|part| match part {
            TemplatePart::Interpolation { expr, .. } => Some(expr.as_mut()),
            TemplatePart::String(_) => None,
        })
    }
}

/// A tagged template: `` sql`… ${x} …` ``. The tag is the path written
/// directly before the backtick; the parser admits only an [`Expr::Ident`].
#[derive(Debug, Clone)]
pub struct TaggedTemplateExpr {
    pub id: AstId,
    pub tag: Expr,
    pub template: TemplateStringExpr,
    pub span: Span,
}

/// A part of a template string - either a literal string or an interpolation
#[derive(Debug, Clone)]
pub enum TemplatePart {
    /// A literal string part
    String(String),
    /// An interpolated expression with optional format specifier
    Interpolation {
        expr: Box<Expr>,
        format: Option<FormatSpec>,
        /// The `${` that opens the interpolation. Bounds what the formatter
        /// may place inside these braces.
        open: Span,
    },
}

/// Format specifier for template string interpolation
/// Examples: ".2f", "0.3f", "10", "d"
#[derive(Debug, Clone)]
pub struct FormatSpec {
    pub spec: String,
}

#[derive(Debug, Clone)]
pub enum Type {
    Named(NamedType),
    Generic(GenericType),
    /// Namespaced generic type like `ns::Type<T>` or `T::Assoc`. Boxed, as
    /// `Function` is: two names and two spans make `Type` large enough that
    /// every enum holding one draws `large_enum_variant`.
    NamespacedGeneric(Box<NamespacedGenericType>),
    Function(Box<FunctionType>),
    Tuple(Vec<Type>),
    Reference(Box<Type>),
    MutReference(Box<Type>),
    /// Type pack spread inside a tuple: `..T` in `[i32, ..T, bool]`. The name
    /// is a reference site like any other, so the resolver says which
    /// parameter it spreads.
    TypePackSpread(NamedType),
    /// Inference placeholder `_` in a type position. Inside a turbofish it
    /// leaves a type-argument slot for inference (`Result<_, MyErr>`);
    /// elsewhere it resolves to the elaborator's unknown type.
    Infer(Span),
    /// Placeholder for a type that failed to parse, emitted by error recovery
    /// (e.g. a broken element in a type-argument or parameter list) so the
    /// surrounding list survives. Resolves to the elaborator's error type; the
    /// batch path is fail-fast and never sees it.
    Error(Span),
}

/// What a `[..element]` outside a signature is told, by the parser in a body
/// and by type resolution elsewhere.
pub fn repeat_outside_signature(element: &str) -> String {
    format!(
        "`[..{element}]` has a length only a call settles, so it may appear only in a function's parameter or return type"
    )
}

impl Type {
    /// Whether this type mentions one of `names`, at any depth.
    pub fn mentions_any(&self, names: &[impl AsRef<str>]) -> bool {
        let mut mentioned = Vec::new();
        self.mentioned_names(&mut mentioned);
        mentioned
            .iter()
            .any(|m| names.iter().any(|name| name.as_ref() == m))
    }

    /// Every identifier this type mentions, at any depth. A caller matching
    /// them against a declaration's parameter names learns which of those the
    /// type determines — a name that is really a concrete type simply matches
    /// no parameter.
    pub fn mentioned_names(&self, out: &mut Vec<String>) {
        self.for_each(&mut |ty| match ty {
            Type::Named(n) => out.push(n.name.clone()),
            Type::Generic(g) => out.push(g.name.clone()),
            Type::NamespacedGeneric(g) => {
                out.push(g.namespace.clone());
                out.push(g.name.clone());
            }
            Type::TypePackSpread(spread) => out.push(spread.name.clone()),
            Type::Function(_)
            | Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Infer(_)
            | Type::Error(_) => {}
        });
    }

    /// Whether `pred` holds of this type or of any within it, outermost first.
    /// The one recursion a type predicate takes; a hand-spelled walk forgets arms.
    #[must_use]
    pub fn any<'a>(&'a self, pred: &mut impl FnMut(&'a Type) -> bool) -> bool {
        if pred(self) {
            return true;
        }
        match self {
            Type::Generic(g) => g.args.iter().any(|a| a.any(pred)),
            Type::NamespacedGeneric(g) => g.args.iter().any(|a| a.any(pred)),
            Type::Function(f) => f.params.iter().any(|p| p.any(pred)) || f.return_type.any(pred),
            Type::Tuple(elems) => elems.iter().any(|e| e.any(pred)),
            Type::Reference(inner) | Type::MutReference(inner) => inner.any(pred),
            Type::Named(_) | Type::TypePackSpread(..) | Type::Infer(_) | Type::Error(_) => false,
        }
    }

    /// This type with each named type `at` answers for replaced by the answer,
    /// at any depth.
    #[must_use]
    pub fn substituted(&self, at: &dyn Fn(&NamedType) -> Option<Type>) -> Type {
        let each = |types: &[Type]| types.iter().map(|t| t.substituted(at)).collect();
        match self {
            Type::Named(named) => at(named).unwrap_or_else(|| self.clone()),
            Type::Generic(g) => Type::Generic(GenericType {
                args: each(&g.args),
                ..g.clone()
            }),
            Type::NamespacedGeneric(g) => {
                Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                    args: each(&g.args),
                    ..(**g).clone()
                }))
            }
            Type::Function(f) => Type::Function(Box::new(f.substituted(at))),
            Type::Tuple(elems) => Type::Tuple(each(elems)),
            Type::Reference(inner) => Type::Reference(Box::new(inner.substituted(at))),
            Type::MutReference(inner) => Type::MutReference(Box::new(inner.substituted(at))),
            Type::TypePackSpread(..) | Type::Infer(_) | Type::Error(_) => self.clone(),
        }
    }

    /// This type written a second time: every node takes an id from `fresh`,
    /// since a resolution is recorded per id and two sites never share one.
    #[must_use]
    pub fn refreshed(&self, fresh: &mut dyn FnMut() -> AstId) -> Type {
        fn each(types: &[Type], fresh: &mut dyn FnMut() -> AstId) -> Vec<Type> {
            types.iter().map(|t| t.refreshed(fresh)).collect()
        }
        match self {
            Type::Named(named) => Type::Named(NamedType {
                id: fresh(),
                ..named.clone()
            }),
            Type::Generic(g) => Type::Generic(GenericType {
                id: fresh(),
                args: each(&g.args, fresh),
                ..g.clone()
            }),
            Type::NamespacedGeneric(g) => {
                Type::NamespacedGeneric(Box::new(NamespacedGenericType {
                    id: fresh(),
                    qualifier: g
                        .qualifier
                        .iter()
                        .map(|segment| Ident {
                            id: fresh(),
                            ..segment.clone()
                        })
                        .collect(),
                    args: each(&g.args, fresh),
                    ..(**g).clone()
                }))
            }
            Type::Function(f) => Type::Function(Box::new(FunctionType {
                params: each(&f.params, fresh),
                return_type: f.return_type.refreshed(fresh),
                effects: f
                    .effects
                    .iter()
                    .map(|e| EffectName {
                        id: fresh(),
                        ..e.clone()
                    })
                    .collect(),
            })),
            Type::Tuple(elems) => Type::Tuple(each(elems, fresh)),
            Type::Reference(inner) => Type::Reference(Box::new(inner.refreshed(fresh))),
            Type::MutReference(inner) => Type::MutReference(Box::new(inner.refreshed(fresh))),
            Type::TypePackSpread(spread) => Type::TypePackSpread(NamedType {
                id: fresh(),
                ..spread.clone()
            }),
            Type::Infer(_) | Type::Error(_) => self.clone(),
        }
    }

    /// Calls `f` on this type and on every type within it, outermost first.
    pub fn for_each<'a>(&'a self, f: &mut impl FnMut(&'a Type)) {
        let _ = self.any(&mut |ty| {
            f(ty);
            false
        });
    }

    /// Whether `name` is spelled anywhere in this type.
    #[must_use]
    pub fn mentions(&self, name: &str) -> bool {
        self.names(name, Projections::Counted)
    }

    /// Whether `name` is spelled anywhere in this type. Under
    /// [`Projections::Exempt`], `name` as the root of a projection
    /// `name::Assoc` does not count, though the projection's arguments do.
    #[must_use]
    pub fn names(&self, name: &str, projections: Projections) -> bool {
        self.any(&mut |ty| match ty {
            Type::Named(n) => n.name == name,
            Type::Generic(g) => g.name == name,
            Type::NamespacedGeneric(g) => {
                g.name == name || g.namespace == name && matches!(projections, Projections::Counted)
            }
            Type::TypePackSpread(spread) => spread.name == name,
            Type::Function(_)
            | Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Infer(_)
            | Type::Error(_) => false,
        })
    }

    /// Every `..X` this type spells. Exhaustive, as
    /// [`Self::mentioned_names`] is.
    #[must_use]
    pub fn pack_spreads(&self) -> Vec<&NamedType> {
        let mut out = Vec::new();
        self.for_each(&mut |ty| {
            if let Type::TypePackSpread(spread) = ty {
                out.push(spread);
            }
        });
        out
    }

    /// The unit type, written at `span`.
    pub fn unit(id: AstId, span: Span) -> Self {
        Type::Named(NamedType {
            id,
            name: UNIT_TYPE_NAME.to_string(),
            span,
        })
    }

    /// Whether this is the unit type, spelled `()`.
    #[must_use]
    pub fn is_unit(&self) -> bool {
        matches!(self, Type::Named(n) if n.name == UNIT_TYPE_NAME)
    }

    /// Returns the [`AstId`] for types that carry one (named types and
    /// generics). Structural types (tuple, reference, function) aggregate
    /// children that each carry their own ids.
    pub fn id(&self) -> Option<AstId> {
        match self {
            Type::Named(t) => Some(t.id),
            Type::Generic(t) => Some(t.id),
            Type::NamespacedGeneric(t) => Some(t.id),
            Type::TypePackSpread(t) => Some(t.id),
            Type::Function(_)
            | Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Infer(_)
            | Type::Error(_) => None,
        }
    }

    /// Base name of the type's head — the named type it denotes, peeling
    /// references and dropping generic arguments (`&List<T>` → `List`,
    /// `Point` → `Point`). `None` for structural types (tuple, function).
    /// Used to match a symbol-notation receiver against `impl` target types.
    pub fn head_base_name(&self) -> Option<&str> {
        let name = match self {
            Type::Named(t) => t.name.as_str(),
            Type::Generic(t) => t.name.as_str(),
            Type::Reference(inner) | Type::MutReference(inner) => return inner.head_base_name(),
            _ => return None,
        };
        Some(name.split('<').next().unwrap_or(name))
    }

    /// What one outer `&` / `&mut` refers to; the type itself where none.
    #[must_use]
    pub fn referent(&self) -> &Type {
        match self {
            Type::Reference(inner) | Type::MutReference(inner) => inner,
            other => other,
        }
    }

    /// Returns the source [`Span`] covering this type expression.
    ///
    /// `Function` and empty `Tuple` types have no top-level span field;
    /// they fall back to the span of their first child (or a default
    /// span for empty tuples). Callers that need precise spans for these
    /// shapes should walk the children themselves.
    pub fn span(&self) -> Span {
        match self {
            Type::Named(t) => t.span,
            Type::Generic(t) => t.span,
            Type::NamespacedGeneric(t) => t.span,
            Type::Function(t) => t
                .params
                .first()
                .map_or_else(|| t.return_type.span(), Type::span),
            Type::Tuple(elems) => elems.first().map(Type::span).unwrap_or_default(),
            Type::Reference(inner) | Type::MutReference(inner) => inner.span(),
            Type::TypePackSpread(t) => t.span,
            Type::Infer(span) => *span,
            Type::Error(span) => *span,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NamedType {
    pub id: AstId,
    pub name: String,
    pub span: Span,
}

impl NamedType {
    /// A name reference. Which declaration it means is answered once by
    /// `crate::resolve::Resolutions`, keyed by [`Self::id`] — not stored here
    /// as a spelling.
    pub fn new(id: AstId, name: String, span: Span) -> Self {
        Self { id, name, span }
    }
}

#[derive(Debug, Clone)]
pub struct GenericType {
    pub id: AstId,
    pub name: String,
    /// Span of just the name token. `span` covers the whole `Name<T>`.
    pub name_span: Span,
    pub args: Vec<Type>,
    pub span: Span,
}

/// Namespaced generic type like `ns::Type<T>` or `T::Assoc`
#[derive(Debug, Clone)]
pub struct NamespacedGenericType {
    pub id: AstId,
    /// Namespace (e.g., "json" for `json::Value`, or a type parameter `T`)
    pub namespace: String,
    /// The segments `namespace` joins. Never empty.
    pub qualifier: Vec<Ident>,
    /// Type name (e.g., "Value")
    pub name: String,
    /// Span of just the type name token. `span` covers the whole `ns::Value<T>`,
    /// so only this locates the second segment.
    pub name_span: Span,
    /// Generic arguments
    pub args: Vec<Type>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FunctionType {
    pub params: Vec<Type>,
    pub return_type: Type,
    pub effects: Vec<EffectName>,
}

impl FunctionType {
    /// [`Type::substituted`] over the parameters and the return.
    #[must_use]
    pub fn substituted(&self, at: &dyn Fn(&NamedType) -> Option<Type>) -> Self {
        Self {
            params: self.params.iter().map(|t| t.substituted(at)).collect(),
            return_type: self.return_type.substituted(at),
            ..self.clone()
        }
    }
}

/// One effect name in a `with` clause, at the site that writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectName {
    pub name: String,
    pub id: AstId,
    pub span: Span,
}

impl AsRef<str> for EffectName {
    fn as_ref(&self) -> &str {
        &self.name
    }
}

/// An effect declaration: an interface whose operations handlers implement.
///
/// An interface is a trait with a different dispatch story, so its members are
/// [`Function`]s parsed exactly as a trait's are. A method with a body declares
/// the default implementation — what the operation does when no handler is
/// installed; without one, dispatching it with no handler traps.
#[derive(Debug, Clone)]
pub struct InterfaceDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the interface name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    pub attrs: Vec<Attribute>,
    pub methods: Vec<Function>,
    pub doc: Option<String>,
    pub span: Span,
}

impl InterfaceDecl {
    /// Whether the package declares the effect itself rather than binding a
    /// Component Model interface with `#[cm]`. A library imports such an
    /// effect, under names its own, where it leaves the effect unhandled.
    #[must_use]
    pub fn is_guest_effect(&self) -> bool {
        !self
            .methods
            .iter()
            .any(|m| cm_import_of(&m.attrs).is_some())
    }
}

/// An associated type binding inside a trait bound, e.g., `Output = T` in `Builder<Output = T>`.
#[derive(Debug, Clone)]
pub struct AssocTypeBound {
    /// This reference's own id — the key its resolution is recorded under.
    pub id: AstId,
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

impl AssocTypeBound {
    /// Whether the right side is a tuple a pack is spread in
    /// (`Items = [..F]`), which takes the elements of a tuple alone.
    pub fn spreads_pack(&self) -> bool {
        matches!(&self.ty, Type::Tuple(elements)
            if elements.iter().any(|e| matches!(e, Type::TypePackSpread(_))))
    }
}

/// Bounds on an associated type inside a trait bound, e.g. `Item: Ord + Eq` in
/// `Holder<Item: Ord + Eq>`.
#[derive(Debug, Clone)]
pub struct AssocTraitBounds {
    /// This reference's own id, as [`AssocTypeBound::id`] is.
    pub id: AstId,
    pub name: String,
    pub bounds: Vec<TraitBound>,
    pub span: Span,
}

/// An associated type as a trait bound names it: `Item` in `Holder<Item = T>`
/// and in `Holder<Item: Ord>`.
pub struct AssocName<'a> {
    pub id: AstId,
    pub name: &'a str,
    pub span: Span,
}

/// A single trait bound on a generic parameter.
/// Simple: `Ord`; with the trait's own arguments: `Add<String>`; with
/// associated type bindings: `Builder<Output = T>`.
/// A closure-type bound, `<F: fn(i32) -> i32>`, records its signature in
/// `fn_signature` and is named `"Fn"`.
#[derive(Debug, Clone)]
pub struct TraitBound {
    /// This reference's own id — the key its resolution is recorded under.
    /// Distinct from the referenced trait's declaration id: one bound is one
    /// reference site, and two modules' `T: Greet` are two of them.
    pub id: AstId,
    /// The namespace import the trait is named through: `geo` in `geo::Show`.
    pub namespace: Option<Ident>,
    pub name: String,
    /// Where `name` is written; `span` covers the namespace too.
    pub name_span: Span,
    /// The trait's own arguments, positionally (`String` in `Add<String>`). A
    /// position the bound leaves out takes the trait's declared default.
    pub type_args: Vec<Type>,
    /// What each associated type must be (`Output = T`).
    pub assoc_types: Vec<AssocTypeBound>,
    /// What each associated type must implement (`Output: Ord`).
    pub assoc_bounds: Vec<AssocTraitBounds>,
    pub span: Span,
    /// Set when the bound was written as `fn(...)` in source.
    /// Carries the parsed closure signature so the elaborator can constrain the
    /// generic parameter to that exact function type at use sites.
    pub fn_signature: Option<Box<FunctionType>>,
    /// The declaration this bound names, when it was synthesised rather than
    /// written. A bound the parser produced leaves this `None` and is answered
    /// at its own site by the resolve pass; a bound the compiler rebuilds
    /// already knows its referent, and recording it here is what keeps that
    /// referent from being re-derived out of `name`.
    pub resolved: Option<DefId>,
}

impl TraitBound {
    /// Whether the bound names a trait to check against. An `fn(…)` bound names
    /// none: it is already realised in the bounded parameter's own type.
    pub fn names_a_trait(&self) -> bool {
        self.fn_signature.is_none()
    }

    /// The trait's name as written, with the namespace it is named through.
    pub fn written_name(&self) -> String {
        match &self.namespace {
            Some(namespace) => namespaced_name(&namespace.name, &self.name),
            None => self.name.clone(),
        }
    }

    /// Whether any type the bound writes is rooted at `Self`, so reading it
    /// needs the frame that wrote it. Every position a bound writes a type in,
    /// an `fn` bound's own signature included.
    pub fn writes_self(&self) -> bool {
        self.names_self(Projections::Counted)
    }

    /// Whether any type the bound writes names `Self`, as [`Type::names`]
    /// finds it under `projections`.
    pub fn names_self(&self, projections: Projections) -> bool {
        let names = |ty: &Type| ty.names("Self", projections);
        let in_signature = self
            .fn_signature
            .as_ref()
            .is_some_and(|sig| names(&sig.return_type) || sig.params.iter().any(names));
        in_signature
            || self.type_args.iter().any(names)
            || self.assoc_types.iter().any(|c| names(&c.ty))
            || self
                .nested_bounds()
                .any(|bound| bound.names_self(projections))
    }

    /// Each associated type of its trait the bound names, to pin or to bound.
    pub fn assoc_names(&self) -> impl Iterator<Item = AssocName<'_>> {
        let pinned = self.assoc_types.iter().map(|assoc| AssocName {
            id: assoc.id,
            name: &assoc.name,
            span: assoc.span,
        });
        let bounded = self.assoc_bounds.iter().map(|assoc| AssocName {
            id: assoc.id,
            name: &assoc.name,
            span: assoc.span,
        });
        pinned.chain(bounded)
    }

    /// The bounds it puts on its trait's associated types.
    pub fn nested_bounds(&self) -> impl Iterator<Item = &Self> {
        self.assoc_bounds.iter().flat_map(|assoc| &assoc.bounds)
    }

    /// Every pin the bound writes, those of its [`Self::nested_bounds`]
    /// included.
    pub fn pins(&self) -> Vec<&AssocTypeBound> {
        self.assoc_types
            .iter()
            .chain(self.nested_bounds().flat_map(Self::pins))
            .collect()
    }

    /// [`Type::substituted`] applied to every type the bound writes.
    fn substitute(&mut self, at: &dyn Fn(&NamedType) -> Option<Type>) {
        for arg in &mut self.type_args {
            *arg = arg.substituted(at);
        }
        for assoc in &mut self.assoc_types {
            assoc.ty = assoc.ty.substituted(at);
        }
        for assoc in &mut self.assoc_bounds {
            for bound in &mut assoc.bounds {
                bound.substitute(at);
            }
        }
        if let Some(signature) = &mut self.fn_signature {
            **signature = signature.substituted(at);
        }
    }

    /// Whether [`Type::any`] holds of a type the bound writes.
    fn any_type<'a>(&'a self, pred: &mut impl FnMut(&'a Type) -> bool) -> bool {
        self.type_args.iter().any(|arg| arg.any(pred))
            || self.assoc_types.iter().any(|assoc| assoc.ty.any(pred))
            || self.nested_bounds().any(|bound| bound.any_type(pred))
            || self.fn_signature.as_ref().is_some_and(|signature| {
                signature.params.iter().any(|p| p.any(pred)) || signature.return_type.any(pred)
            })
    }
}

/// Whether a projection `T::Assoc` counts as naming its root `T`.
#[derive(Clone, Copy)]
pub enum Projections {
    Counted,
    Exempt,
}

/// The most type parameters one list declares, a signature's repeat packs
/// included.
pub const MAX_GENERIC_PARAMS: usize = 256;

/// Generic type parameter declaration: `<T>`, `<T, U>`, `<T: Ord>`, `<T: Builder<Output = T>>`
/// Effect parameter declaration: `<effect E>` — represents a set of effects
#[derive(Debug, Clone)]
pub struct GenericParam {
    pub id: AstId,
    /// `#[allow(...)]` and anything else written before the parameter.
    pub attrs: Vec<Attribute>,
    pub name: String,
    /// Span of the type parameter name identifier.
    pub name_span: Span,
    /// Whether this is an effect parameter (`effect E`)
    pub is_effect: bool,
    /// Whether this parameter admits an affine argument (`affine T`)
    pub is_affine: bool,
    /// Whether this is a type pack parameter (`..T`)
    pub is_pack: bool,
    /// Trait bounds (e.g., `Ord`, `Builder<Output = T>`)
    pub bounds: Vec<TraitBound>,
    /// Default type (e.g., `T = []` or `Effects = []`)
    pub default: Option<Type>,
    /// Span of the name with what marks it, `..T` or `effect E`.
    pub span: Span,
}

impl GenericParam {
    /// This parameter with [`Type::substituted`] applied to every type its
    /// bounds and its default write.
    #[must_use]
    pub fn substituted(&self, at: &dyn Fn(&NamedType) -> Option<Type>) -> Self {
        let mut param = self.clone();
        for bound in &mut param.bounds {
            bound.substitute(at);
        }
        param.default = param.default.map(|ty| ty.substituted(at));
        param
    }

    /// Whether [`Type::any`] holds of a type its bounds or its default write.
    #[must_use]
    pub fn any_type<'a>(&'a self, pred: &mut impl FnMut(&'a Type) -> bool) -> bool {
        self.bounds.iter().any(|bound| bound.any_type(pred))
            || self.default.as_ref().is_some_and(|ty| ty.any(pred))
    }

    /// The trait bounds this param declares. An `fn`-signature bound is
    /// excluded: it is already realised in the parameter's own type, so there
    /// is no trait to check a type argument against.
    pub fn real_bounds(&self) -> Vec<TraitBound> {
        self.bounds
            .iter()
            .filter(|b| b.names_a_trait())
            .cloned()
            .collect()
    }

    /// Whether the source spells this param. The effect parameter `with _`
    /// mints reads as `_` at its use sites and appears in no list, and so does
    /// the pack a `[..X]` repeating a non-pack `X` mints.
    pub fn is_written(&self) -> bool {
        !(self.is_effect && self.name == EFFECT_HOLE) && repeated_element(&self.name).is_none()
    }

    /// The closure type bounding this param (`<F: fn(...)>`), the upper bound
    /// its argument's own function type fits under. A pack takes none.
    pub fn fn_bound(&self) -> Option<&FunctionType> {
        if self.is_pack {
            return None;
        }
        self.bounds.iter().find_map(|b| b.fn_signature.as_deref())
    }

    /// Whether this param occupies a dense, positional slot — the "real" type
    /// params monomorphization substitutes by index. Excludes effect params
    /// (`effect E`), which are no type. Single source for the projection rule
    /// shared by the annotate walk and reify.
    pub fn is_real_type_param(&self) -> bool {
        !self.is_effect
    }
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the struct name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    /// `affine struct`: the type is move-only.
    pub is_affine: bool,
    /// Generic type parameters: `struct Pair<T, U> { ... }`
    pub type_params: Vec<GenericParam>,
    pub fields: Vec<StructField>,
    /// Attributes like `#[cm("...")]`
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

impl StructDecl {
    /// The first field a WIT record could not show: WIT has no private field.
    #[must_use]
    pub fn first_private_field(&self) -> Option<&StructField> {
        self.fields.iter().find(|f| !f.visibility.is_public())
    }
}

#[derive(Debug, Clone)]
pub struct StructField {
    pub id: AstId,
    pub name: String,
    /// Span of the field name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    pub ty: Type,
    /// Attributes like `#[cm("...")]` for CM name override
    pub attrs: Vec<Attribute>,
    /// Optional default value expression: `struct S { x: i32 = 0 }`.
    /// Must be a pure expression (no effects).
    pub default: Option<Expr>,
    pub doc: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the enum name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    /// Generic type parameters: `enum Option<T> { Some(T), None }`
    pub type_params: Vec<GenericParam>,
    pub cases: Vec<EnumCase>,
    /// Attributes like #[cm("...")]
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// A case in an enum declaration.
/// Unlike `VariantCase`, enum cases have no payload.
#[derive(Debug, Clone)]
pub struct EnumCase {
    pub id: AstId,
    pub name: String,
    /// Span of the case name identifier.
    pub name_span: Span,
    /// Attributes like `#[cm("wit-kebab-name")]` for CM name override
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Flags declaration (bitflags type from WASI)
/// ```wado
/// flags DescriptorFlags {
///     Read,
///     Write,
///     FileIntegritySync,
/// }
/// ```
#[derive(Debug, Clone)]
pub struct FlagsDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the flags name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    pub attributes: Option<Vec<Attribute>>,
    pub flags: Vec<FlagsVariant>,
    pub doc: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FlagsVariant {
    pub id: AstId,
    pub name: String,
    /// Span of the flag member name identifier.
    pub name_span: Span,
    /// Attributes like `#[cm("wit-kebab-name")]` for CM name override
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Variant declaration (tagged union with payloads)
/// ```wado
/// variant Option<T> {
///     Some(T),
///     None,
/// }
/// ```
#[derive(Debug, Clone)]
pub struct VariantDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the variant name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    /// `affine variant`: the type is move-only.
    pub is_affine: bool,
    /// Generic type parameters: `variant Option<T> { Some(T), None }`
    pub type_params: Vec<GenericParam>,
    pub cases: Vec<VariantCase>,
    /// Attributes like `#[cm("...")]`
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// A case in a variant declaration: `Some(T)` or `None`
///
/// Each variant case has exactly one payload type:
/// - Unit variants: `None` → payload is `None` (parser level), becomes `()` in TIR
/// - Scalar payloads: `Some(T)` → payload is `Some(T)`
/// - Tuple payloads: `Rectangle([f64, f64])` → payload is `Some([f64, f64])`
#[derive(Debug, Clone)]
pub struct VariantCase {
    pub id: AstId,
    pub name: String,
    /// Span of the case name identifier.
    pub name_span: Span,
    /// Payload type for this case. None for unit variants like `None`.
    /// At TIR level, unit variants are normalized to have `()` payload.
    pub payload: Option<Type>,
    /// Attributes like `#[cm("wit-kebab-name")]` for CM name override
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Newtype {
    pub id: AstId,
    pub name: String,
    /// Span of the newtype name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `export`: the package's Component Model interface publishes it.
    pub is_export: bool,
    pub type_params: Vec<GenericParam>,
    pub ty: Type,
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Tuple type family declaration: `pub type [..T];`
///
/// Declares the current module as the owner of the tuple type family.
/// This is a type-system anchor that generates no code.
#[derive(Debug, Clone)]
pub struct TupleTypeDecl {
    pub id: AstId,
    pub visibility: Visibility,
    pub attrs: Vec<Attribute>,
    /// The declared head, `[..T]`. Kept so a walk reaches the `T` it binds,
    /// and so the formatter prints the name that was written.
    pub head: Type,
    pub span: Span,
}

/// Named, definition-less type declaration: `pub type Array<T>;`
///
/// Anchors a compiler builtin type (carrying its `#[compiler_item("...")]`)
/// to its owning module, giving it a declaration site and a name that
/// `impl` / trait-impl blocks can attach to. Generates no code; its
/// resolution to a builtin `ResolvedType` is wired in the elaborator.
#[derive(Debug, Clone)]
pub struct BuiltinTypeDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the type name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    pub type_params: Vec<GenericParam>,
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Associated type declaration in a trait: `type Output;` or `type Output: Trait1 + Trait2;`
#[derive(Debug, Clone)]
pub struct AssociatedTypeDecl {
    pub id: AstId,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub name_span: Span,
    /// `affine type Item;`: an impl may bind an affine type.
    pub is_affine: bool,
    /// The associated type's own parameters (`E` in `type Buf<E>;`), which a
    /// projection supplies.
    pub type_params: Vec<GenericParam>,
    /// Trait bounds on this associated type (e.g., `SerializeSeq` in `type SeqSerializer: SerializeSeq;`
    /// or `Iterator<Item = Self::Item>` in `type Iter: Iterator<Item = Self::Item>;`)
    pub bounds: Vec<TraitBound>,
    pub doc: Option<String>,
    pub span: Span,
}

/// Associated type binding in an impl block: `type Output = T;`
#[derive(Debug, Clone)]
pub struct AssociatedTypeBinding {
    pub id: AstId,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub name_span: Span,
    /// The parameters the trait declares the associated type with, in scope in `ty`.
    pub type_params: Vec<GenericParam>,
    pub ty: Type,
    pub span: Span,
}

/// Associated constant in an impl block: `pub const PI: f64 = 3.14159;`
/// These are compile-time constants that are inlined at every use site.
#[derive(Debug, Clone)]
pub struct AssociatedConst {
    pub id: AstId,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub name_span: Span,
    pub visibility: Visibility,
    pub ty: Type,
    pub value: Expr,
    pub doc: Option<String>,
    pub span: Span,
}

/// What a trait's head says about the effects its impls may declare. A method
/// that writes its own `with` clause overrides it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraitHead {
    /// No clause: reads as [`TraitHead::Open`], and reports as undecided.
    Undecided,
    /// `with ()`: every impl is pure.
    Pure { span: Span },
    /// `with A` / `with (A, B)`: every impl gets exactly these.
    Fixed {
        effects: Vec<EffectName>,
        span: Span,
    },
    /// `with _`: the impl brings its own effects.
    Open { span: Span },
}

impl TraitHead {
    /// Whether an impl of this trait chooses its own effects.
    pub fn is_open(&self) -> bool {
        matches!(self, TraitHead::Open { .. } | TraitHead::Undecided)
    }

    /// The effects a method inherits when it declares none of its own, each
    /// where the head writes it. `unwritten` stands in for a head left out.
    pub fn inherited_effects(&self, unwritten: Span) -> Vec<(String, Span)> {
        match self {
            TraitHead::Pure { .. } => Vec::new(),
            TraitHead::Fixed { effects, .. } => effects
                .iter()
                .map(|effect| (effect.name.clone(), effect.span))
                .collect(),
            TraitHead::Open { span } => vec![(EFFECT_HOLE.to_string(), *span)],
            TraitHead::Undecided => vec![(EFFECT_HOLE.to_string(), unwritten)],
        }
    }

    /// Where the clause is written. `None` when the source wrote none.
    pub fn span(&self) -> Option<Span> {
        match self {
            TraitHead::Undecided => None,
            TraitHead::Pure { span } | TraitHead::Open { span } | TraitHead::Fixed { span, .. } => {
                Some(*span)
            }
        }
    }
}

/// The name `with _` carries, both as an effect reference and as the name of
/// the effect parameter it mints.
pub const EFFECT_HOLE: &str = WILDCARD;

/// The params the source spells, skipping the one `with _` mints.
pub fn written_params(params: &[GenericParam]) -> impl Iterator<Item = &GenericParam> {
    params.iter().filter(|p| p.is_written())
}

/// Whether `count` arguments, written flat, are a whole argument list for
/// `params`: one per parameter, a pack taking any run of them.
#[must_use]
pub fn takes_written_args(params: &[GenericParam], count: usize) -> bool {
    let written: Vec<&GenericParam> = written_params(params).collect();
    if written.iter().any(|p| p.is_pack) {
        count + 1 >= written.len()
    } else {
        count == written.len()
    }
}

/// Trait declaration: `trait Foo { type Output; fn method(&self) -> Self::Output; }`
#[derive(Debug, Clone)]
pub struct TraitDecl {
    pub id: AstId,
    pub name: String,
    /// Span of the trait name identifier.
    pub name_span: Span,
    pub visibility: Visibility,
    /// `affine trait`: an affine type may implement it, and its default
    /// bodies are checked with `Self` affine.
    pub is_affine: bool,
    /// The `with` clause on the head: what every impl of this trait may do.
    pub head: TraitHead,
    pub type_params: Vec<GenericParam>,
    /// Supertraits: the `Eq + Display` of `trait Ord: Eq + Display`. Every
    /// implementor of this trait must also implement each of them.
    pub supertraits: Vec<TraitBound>,
    /// Associated type declarations: `type Output;`
    pub associated_types: Vec<AssociatedTypeDecl>,
    /// Trait methods. Body is None for required methods. A method with
    /// `contract` clauses is followed by the hidden default method holding
    /// them (see [`Function::is_contract_holder`]).
    pub methods: Vec<Function>,
    pub attrs: Vec<Attribute>,
    pub doc: Option<String>,
    pub span: Span,
}

impl TraitDecl {
    /// The hidden default method holding the `contract` clauses of the method
    /// named `method`, which is how an impl's method names the one it answers.
    pub fn contract_holder(&self, method: &str) -> Option<&Function> {
        let held = self.methods.iter().find(|m| m.name == method)?;
        self.methods
            .iter()
            .find(|m| m.holds_contracts_of == Some(held.id))
    }

    /// The `contract` clauses of the method named `method`, which its hidden
    /// holder keeps rather than the method itself.
    pub fn method_contracts(&self, method: &str) -> impl Iterator<Item = &AssertStmt> {
        self.contract_holder(method)
            .into_iter()
            .flat_map(Function::contracts)
    }
}

/// What an effect handler does with an operation it does not implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestClause {
    /// `..trap` — dispatching the operation traps.
    Trap,
    /// `..forward` — dispatching the operation reaches the outer handler.
    Forward,
}

/// A rest clause as written, positioned so the highlighter can reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestClauseDecl {
    pub kind: RestClause,
    /// The `trap` / `forward` word, not the leading `..`.
    pub keyword_span: Span,
}

#[derive(Debug, Clone)]
pub struct ImplBlock {
    pub id: AstId,
    pub attrs: Vec<Attribute>,
    /// Generic type parameters: `impl<T> Box<T> { ... }`
    pub type_params: Vec<GenericParam>,
    /// The trait being implemented, if any: `impl Trait for Type`
    /// None for inherent impl blocks: `impl Type`
    pub trait_type: Option<Type>,
    pub ty: Type,
    /// Associated type bindings: `type Output = T;`
    pub associated_types: Vec<AssociatedTypeBinding>,
    /// Associated constants: `pub const PI: f64 = 3.14159;`
    pub constants: Vec<AssociatedConst>,
    pub methods: Vec<Function>,
    /// `impl Trait for Type;` — synthesis request (compiler generates the body)
    pub is_synthesize_request: bool,
    /// A marker written out as the impl it stands for, whose methods the
    /// compiler wrote: a sealed trait admits it.
    pub written_out: bool,
    /// Rest clause at the end of an effect handler `impl` block, deciding
    /// what an operation absent from `methods` does when dispatched. Only
    /// meaningful for effect handler impls; ignored for ordinary trait impls.
    pub rest: Option<RestClauseDecl>,
    pub span: Span,
}

impl ImplBlock {
    fn names_pack(&self, named: &NamedType) -> bool {
        (self.type_params.iter()).any(|param| param.is_pack && param.name == named.name)
    }

    /// Whether [`Self::spell_out_bare_packs`] has anything to write.
    fn has_bare_pack(&self) -> bool {
        self.type_params.iter().any(|param| param.is_pack)
            && (std::iter::once(&self.ty).chain(&self.trait_type))
                .any(|ty| ty.any(&mut |ty| matches!(ty, Type::Named(n) if self.names_pack(n))))
    }

    /// Write each bare pack of the header as the tuple it names, `Box<T>`
    /// under `impl<..T>` as `Box<[..T]>`, so no reader of the header takes the
    /// name for a scalar parameter's.
    fn spell_out_bare_packs(&mut self) {
        let whole_list = |named: &NamedType| {
            (self.names_pack(named)).then(|| Type::Tuple(vec![Type::TypePackSpread(named.clone())]))
        };
        let target = self.ty.substituted(&whole_list);
        let trait_type = (self.trait_type.as_ref()).map(|ty| ty.substituted(&whole_list));
        self.ty = target;
        self.trait_type = trait_type;
    }
}

#[cfg(test)]
mod ast_id_tests {
    use super::*;
    use crate::ast_index::AstIndex;
    use crate::hashmap::IndexSet;
    use crate::lexer::lex;
    use crate::parser::Parser;

    fn parse(source: &str) -> Module {
        let r = lex(source);
        assert!(r.errors.is_empty(), "lex error: {:?}", r.errors);
        let mut parser = Parser::new(r.tokens);
        parser.parse_strict().expect("parse")
    }

    /// A cached parse is cloned into every compile, so a compile's edit of its
    /// items must stay its own.
    #[test]
    fn a_write_through_a_clone_leaves_the_parse_alone() {
        let parsed = parse("fn a() {}\n");
        let mut clone = parsed.clone();
        clone.items.clear();
        assert_eq!(parsed.items.len(), 1);
    }

    /// Each bound is its own reference site, so two `T: Ord`s are two ids —
    /// what lets `Ord` mean a different declaration in each, and what a bound
    /// keyed by its spelling cannot express.
    #[test]
    fn each_trait_bound_is_its_own_reference_site() {
        let m = parse("fn f<T: Ord, U: Ord>(a: T, b: U) {}\n");
        let bounds: Vec<AstId> = m
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Function(f) => Some(f),
                _ => None,
            })
            .flat_map(|f| f.type_params.iter())
            .flat_map(|p| p.bounds.iter())
            .map(|b| b.id)
            .collect();
        assert_eq!(bounds.len(), 2);
        assert_ne!(bounds[0], bounds[1]);

        // And the walk reaches them, so an id-collecting pass sees every site.
        let walked: IndexSet<AstId> = collect_ids(&m.items)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        for id in bounds {
            assert!(
                walked.contains(&id),
                "bound id {id:?} not reached by the walk"
            );
        }
    }

    #[test]
    fn ast_id_spaces_are_unique_per_parse() {
        // Each top-level parse mints a fresh `AstIdSpace`, so the same dense
        // local index in two modules yields globally distinct `AstId`s — the
        // invariant that makes per-node fact maps collision-proof (issue #1342).
        let a = parse("fn f() { let x = 1; }\n");
        let b = parse("fn f() { let x = 1; }\n");
        assert_ne!(a.ast_id_space(), b.ast_id_space());
        let a0 = AstId::new(a.ast_id_space(), 0);
        let b0 = AstId::new(b.ast_id_space(), 0);
        assert_eq!(
            a0.local(),
            b0.local(),
            "locals still restart at 0 per module"
        );
        assert_ne!(a0, b0, "same local in different modules must not collide");
    }

    #[test]
    fn template_interpolations_share_one_module_space() {
        // Interpolations historically restarted ids at 0 and collided on
        // `AstId(0)`; sub-parsers now continue the parent's space + counter,
        // so every id in one module tree shares one space and a unique local.
        let m = parse("fn f(a: i32, b: i32) -> i32 { return `${a}${b}`.len(); }\n");
        let ids = collect_ids(&m.items);
        let space = m.ast_id_space();
        let mut seen: IndexSet<AstId> = IndexSet::default();
        for (id, _) in &ids {
            assert_eq!(id.space(), space, "id {id:?} not in the module's space");
            assert!(
                seen.insert(*id),
                "duplicate id {id:?} (interpolation collision)"
            );
        }
    }

    fn collect_ids(items: &[Item]) -> Vec<(AstId, Span)> {
        struct Collector(Vec<(AstId, Span)>);
        impl AstVisitor<'_> for Collector {
            fn visit_id(&mut self, id: AstId, span: Span) {
                self.0.push((id, span));
            }
        }
        let mut c = Collector(Vec::new());
        for item in items {
            c.visit_item(item);
        }
        c.0
    }

    const SAMPLE: &str = r#"
use { println } from "core:cli";

global COUNT: i32 = 0;

struct Point {
    x: i32,
    y: i32,
}

enum Color { Red, Green, Blue }

variant Shape {
    Circle(f64),
    Square,
}

flags Perms { Read, Write }

trait Greet {
    fn hello(&self) -> String;
}

impl Point {
    fn origin() -> Point {
        return Point { x: 0, y: 0 };
    }
}

fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

export(Command::run) fn main() {}

test "addition" {
    assert add(1, 2) == 3;
}
"#;

    #[test]
    fn parse_assigns_stable_locals_and_fresh_spaces() {
        let m1 = parse(SAMPLE);
        let m2 = parse(SAMPLE);
        assert_eq!(m1.ast_id_count(), m2.ast_id_count());
        assert!(m1.ast_id_count() > 0);

        // The surviving parse-stability contract: re-parsing the same source
        // assigns the same dense *local* sequence...
        let locals_1: Vec<u32> = collect_ids(&m1.items)
            .into_iter()
            .map(|(id, _)| id.local())
            .collect();
        let locals_2: Vec<u32> = collect_ids(&m2.items)
            .into_iter()
            .map(|(id, _)| id.local())
            .collect();
        assert_eq!(locals_1, locals_2);

        // ...while each parse mints its own `AstIdSpace`, so the full ids of
        // two parses never collide (cross-module/global uniqueness).
        assert_ne!(m1.ast_id_space(), m2.ast_id_space());
    }

    #[test]
    fn ids_are_dense_and_unique() {
        let m = parse(SAMPLE);
        let ids: Vec<AstId> = collect_ids(&m.items)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(!ids.is_empty(), "SAMPLE parses to no nodes");

        let mut seen: IndexSet<AstId> = IndexSet::default();
        for id in &ids {
            assert!(seen.insert(*id), "duplicate id: {id:?}");
            assert_eq!(id.space(), m.ast_id_space(), "foreign space: {id:?}");
            assert!(
                id.local() < m.ast_id_count(),
                "id {} out of range (count={})",
                id.local(),
                m.ast_id_count()
            );
        }
        for i in 0..m.ast_id_count() {
            assert!(
                seen.contains(&AstId::new(m.ast_id_space(), i)),
                "missing id {i} in dense range"
            );
        }
    }

    #[test]
    fn ast_id_at_returns_innermost_node() {
        let src = "struct Point {\n    x: i32,\n    y: i32,\n}\n";
        let m = parse(src);
        let struct_id = m.items.iter().find_map(|it| match it {
            Item::Struct(s) => Some(s.id),
            _ => None,
        });
        let field_ids: Vec<AstId> = m
            .items
            .iter()
            .flat_map(|it| match it {
                Item::Struct(s) => s.fields.iter().map(|f| f.id).collect::<Vec<_>>(),
                _ => vec![],
            })
            .collect();
        assert_eq!(field_ids.len(), 2);

        // Position inside the `x: i32` field span returns the field id, not the struct.
        let index = AstIndex::build(&m);
        let at_field = index.ast_id_at(2, 5);
        assert_eq!(at_field, Some(field_ids[0]));

        // Position inside the struct but outside any field (e.g. the struct name).
        let at_struct_name = index.ast_id_at(1, 9);
        assert_eq!(at_struct_name, struct_id);
    }

    #[test]
    fn ast_id_at_outside_returns_none() {
        let m = parse("fn add(a: i32, b: i32) -> i32 { return a + b; }\n");
        assert_eq!(AstIndex::build(&m).ast_id_at(42, 1), None);
    }

    const SAMPLE_WITH_BODIES: &str = r"
fn add(a: i32, b: i32) -> i32 {
    let c = a + b;
    let mut d: i32 = c;
    if let Some(v) = Option::<i32>::Some(d) {
        return v;
    }
    for let i of 0..<c {
        d = d + i;
    }
    let { x, y } = Point { x: 1, y: 2 };
    return match d {
        0 => x,
        n => n + y,
    };
}

struct Point { x: i32, y: i32 }
";

    #[test]
    fn ids_dense_with_function_bodies_and_patterns() {
        let m = parse(SAMPLE_WITH_BODIES);
        let ids: Vec<(AstId, Span)> = collect_ids(&m.items);
        assert!(
            ids.len() > 20,
            "expected rich id coverage, got {}",
            ids.len()
        );

        let mut seen: IndexSet<AstId> = IndexSet::default();
        for (id, sp) in &ids {
            assert!(seen.insert(*id), "duplicate id: {id:?} at span {sp:?}");
            assert_eq!(id.space(), m.ast_id_space(), "foreign space: {id:?}");
            assert!(
                id.local() < m.ast_id_count(),
                "id {} out of range (count={})",
                id.local(),
                m.ast_id_count()
            );
        }
        for i in 0..m.ast_id_count() {
            assert!(
                seen.contains(&AstId::new(m.ast_id_space(), i)),
                "missing id {i} in dense range"
            );
        }
    }

    #[test]
    fn pattern_leaf_ids_resolve_at_position() {
        let src = "fn f() -> i32 {\n    let x: i32 = 1;\n    return x;\n}\n";
        let m = parse(src);
        let pat_id = m
            .items
            .iter()
            .find_map(|it| match it {
                Item::Function(f) => f.body.as_ref().and_then(|b| {
                    b.stmts.iter().find_map(|s| match s {
                        Stmt::Let(l) => match &l.pattern {
                            Pattern::Ident { id, .. } => Some(*id),
                            _ => None,
                        },
                        _ => None,
                    })
                }),
                _ => None,
            })
            .expect("let x pattern id");
        let at_pat = AstIndex::build(&m).ast_id_at(2, 9);
        assert_eq!(at_pat, Some(pat_id));
    }
}
