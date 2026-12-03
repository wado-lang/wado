//! [`ModuleSemantics`] — per-module semantic facts (WEP 2026-05-26), one
//! instance per loaded module. A module a compile walks owns its instance, which
//! the per-module [`super::Elaborator`] takes for the length of one pass; a
//! stdlib module served from the snapshot shares the snapshot's, which no pass
//! takes. Every other phase borrows. Membership
//! splits across four sub-structs, each in its own file so the "does this fit?"
//! question that gates a new field stays reviewable.

pub(crate) mod bindings;
pub(crate) mod decls;
pub(crate) mod imports;
pub(crate) mod types;

pub(crate) use bindings::ModuleBindings;
pub(crate) use decls::ModuleDecls;
pub(crate) use imports::ModuleImports;
pub(crate) use types::TypeAnnotations;

use crate::ast::{AstId, AstIdSpace, GlobalDecl, Item, ItemBodies, Module, TestDecl};
use crate::hashmap::{IndexMap, IndexSet};
use crate::symbol::Symbol;
use crate::tir::TypeId;
use crate::token::Span;

/// Per-module semantic facts. See the module-level documentation for the
/// membership rules and ownership story.
#[derive(Default, Clone)]
pub(crate) struct ModuleSemantics {
    pub(crate) bindings: ModuleBindings,
    pub(crate) imports: ModuleImports,
    pub(crate) types: TypeAnnotations,
    pub(crate) decls: ModuleDecls,
    /// Per-impl trait default-method facts, keyed by
    /// `(impl_block.id, trait_default_method.ast_id)`. The same trait body is
    /// synthesised once per impl, so one trait node legitimately carries a fact
    /// set per impl, which a flat map could not hold.
    pub(crate) default_method_facts: IndexMap<(AstId, AstId), DefaultMethodFacts>,
    /// The bodies reify skips: each holds an error its walk logged, a syntax
    /// error or a misplaced `unchecked`, or copies a default from a module
    /// reify leaves out. The `unchecked` check skips those whose walk or parse
    /// faulted them, whose facts are partial. A fault outside every body keeps
    /// the whole module from reify.
    pub(crate) faulted_bodies: IndexSet<BodyKey>,
    /// The modules, by the space their ids live in, each body's walk copied a
    /// parameter or field default from; under `None`, the walks of this
    /// module's declarations, whose defaults carry the copy on.
    pub(crate) copied_defaults: IndexMap<Option<BodyKey>, IndexSet<AstIdSpace>>,
}

/// A body reify emits a function from: a function, method, operation default,
/// test or global initializer of its own, or a trait default method one impl
/// inherits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum BodyKey {
    Own(AstId),
    Inherited { block: AstId, method: AstId },
}

impl BodyKey {
    /// The body `item` holds as an item, a test's or a global initializer's.
    /// A function's body is walked, and keyed, as a function.
    pub(crate) fn of_item(item: &Item) -> Option<BodyKey> {
        match item.bodies() {
            ItemBodies::Test(TestDecl { id, .. }) | ItemBodies::Global(GlobalDecl { id, .. }) => {
                Some(BodyKey::Own(*id))
            }
            ItemBodies::Functions(_) | ItemBodies::None => None,
        }
    }

    /// The default bodies `module`'s traits declare, which each impl of the
    /// trait inherits.
    pub(crate) fn trait_defaults(module: &Module) -> impl Iterator<Item = BodyKey> {
        (module.items.iter())
            .filter_map(Item::as_trait)
            .flat_map(|decl| &decl.methods)
            .filter(|method| method.body.is_some())
            .map(|method| BodyKey::Own(method.id))
    }

    /// The body of `module` that `span` falls in, or `None` outside every
    /// body. A function declared inside a body is part of it.
    pub(crate) fn enclosing(module: &Module, span: &Span) -> Option<BodyKey> {
        let holds = |body: &Span| body.encloses(span);
        module.items.iter().find_map(|item| match item.bodies() {
            ItemBodies::Functions(functions) => (functions.iter())
                .find(|func| func.body.as_ref().is_some_and(|body| holds(&body.span)))
                .map(|func| BodyKey::Own(func.id)),
            ItemBodies::Test(test) => holds(&test.body.span).then_some(BodyKey::Own(test.id)),
            ItemBodies::Global(global) => {
                holds(&global.initializer.span()).then_some(BodyKey::Own(global.id))
            }
            ItemBodies::None => None,
        })
    }
}

/// What one walk of a trait default body records for one impl. Its
/// declarations and imports are the impl module's, so it holds none.
#[derive(Clone)]
pub(crate) struct DefaultMethodFacts {
    pub(crate) bindings: ModuleBindings,
    pub(crate) types: TypeAnnotations,
}

/// The fact kinds [`crate::semantics::Semantics`] answers by `AstId`, and so
/// routes to a module by.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum FactKind {
    Reference,
    LocalSymbol,
    LocalType,
    ExpressionType,
    DestructuredType,
    MethodDispatch,
    StaticMethodDispatch,
    CallParamTypes,
    Coercion,
    Desugar,
    ForOfIndexWalk,
    ForOfIterator,
}

/// Where a routed fact lives: a binding is recorded once per module, a body
/// fact once per walk that reached the node — the module's own and one per
/// tuple `for-of` element ([`types::TypeAnnotations::all`]).
pub(crate) enum FactMap<V: 'static> {
    Bindings(fn(&ModuleBindings) -> &IndexMap<AstId, V>),
    Body(fn(&types::BodyFacts) -> &IndexMap<AstId, V>),
}

/// A routed fact kind and the map it lives in, paired once: a query names a
/// [`Fact`], so it cannot route by one kind and read another.
pub(crate) struct Fact<V: 'static> {
    pub(crate) kind: FactKind,
    map: FactMap<V>,
}

// Hand-written so the copy does not demand `V: Copy`: a `Fact` is a kind and
// a function pointer whatever it maps to.
impl<V> Clone for FactMap<V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<V> Copy for FactMap<V> {}
impl<V> Clone for Fact<V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<V> Copy for Fact<V> {}

impl<V> Fact<V> {
    const fn new(kind: FactKind, map: FactMap<V>) -> Self {
        Self { kind, map }
    }

    /// Every `(site, value)` this module's walks recorded, a site repeated once
    /// per walk that reached it.
    pub(crate) fn entries(self, sem: &ModuleSemantics) -> impl Iterator<Item = (AstId, &V)> {
        let bindings = match self.map {
            FactMap::Bindings(map) => Some(map(&sem.bindings).iter()),
            FactMap::Body(_) => None,
        };
        let body = match self.map {
            FactMap::Bindings(_) => None,
            FactMap::Body(map) => Some(sem.types.walks().flat_map(move |facts| map(facts).iter())),
        };
        bindings
            .into_iter()
            .flatten()
            .chain(body.into_iter().flatten())
            .map(|(id, value)| (*id, value))
    }

    /// Every value recorded for `id`: at most one for a binding, and for a body
    /// fact the module's own walk's first, then one per tuple `for-of` element.
    pub(crate) fn all(self, sem: &ModuleSemantics, id: AstId) -> impl Iterator<Item = &V> {
        let binding = match self.map {
            FactMap::Bindings(map) => map(&sem.bindings).get(&id),
            FactMap::Body(_) => None,
        };
        let body = match self.map {
            FactMap::Bindings(_) => None,
            FactMap::Body(map) => Some(sem.types.all(map, id)),
        };
        binding.into_iter().chain(body.into_iter().flatten())
    }

    fn keys(self, sem: &ModuleSemantics) -> impl Iterator<Item = (AstId, FactKind)> + '_ {
        self.entries(sem).map(move |(id, _)| (id, self.kind))
    }
}

impl ModuleSemantics {
    pub(crate) const REFERENCES: Fact<AstId> =
        Fact::new(FactKind::Reference, FactMap::Bindings(|b| &b.references));
    pub(crate) const LOCAL_SYMBOLS: Fact<Symbol> = Fact::new(
        FactKind::LocalSymbol,
        FactMap::Bindings(|b| &b.local_symbols),
    );
    pub(crate) const LOCAL_TYPES: Fact<TypeId> =
        Fact::new(FactKind::LocalType, FactMap::Body(|t| &t.local_types));
    pub(crate) const EXPRESSION_TYPES: Fact<TypeId> = Fact::new(
        FactKind::ExpressionType,
        FactMap::Body(|t| &t.expression_types),
    );
    pub(crate) const DESTRUCTURED_TYPES: Fact<TypeId> = Fact::new(
        FactKind::DestructuredType,
        FactMap::Body(|t| &t.destructured_types),
    );
    pub(crate) const METHOD_DISPATCH: Fact<types::MethodDispatch> = Fact::new(
        FactKind::MethodDispatch,
        FactMap::Body(|t| &t.method_dispatch),
    );
    pub(crate) const STATIC_METHOD_DISPATCH: Fact<types::StaticMethodDispatch> = Fact::new(
        FactKind::StaticMethodDispatch,
        FactMap::Body(|t| &t.static_method_dispatch),
    );
    pub(crate) const CALL_PARAM_TYPES: Fact<Vec<TypeId>> = Fact::new(
        FactKind::CallParamTypes,
        FactMap::Body(|t| &t.call_param_types),
    );
    pub(crate) const COERCIONS: Fact<types::CoercionChoice> =
        Fact::new(FactKind::Coercion, FactMap::Body(|t| &t.coercions));
    pub(crate) const DESUGARS: Fact<types::DesugarKind> =
        Fact::new(FactKind::Desugar, FactMap::Body(|t| &t.desugars));
    pub(crate) const FOR_OF_INDEX_WALKS: Fact<types::ForOfIndexWalk> = Fact::new(
        FactKind::ForOfIndexWalk,
        FactMap::Body(|t| &t.for_of_index_walks),
    );
    pub(crate) const FOR_OF_ITERATORS: Fact<types::ForOfIteratorInfo> = Fact::new(
        FactKind::ForOfIterator,
        FactMap::Body(|t| &t.for_of_iterator),
    );

    /// Every fact this module's walk recorded that `Semantics` answers from —
    /// the list its routing is built over.
    pub(crate) fn routed_facts(&self) -> impl Iterator<Item = (AstId, FactKind)> + '_ {
        Self::REFERENCES
            .keys(self)
            .chain(Self::LOCAL_SYMBOLS.keys(self))
            .chain(Self::LOCAL_TYPES.keys(self))
            .chain(Self::EXPRESSION_TYPES.keys(self))
            .chain(Self::DESTRUCTURED_TYPES.keys(self))
            .chain(Self::METHOD_DISPATCH.keys(self))
            .chain(Self::STATIC_METHOD_DISPATCH.keys(self))
            .chain(Self::CALL_PARAM_TYPES.keys(self))
            .chain(Self::COERCIONS.keys(self))
            .chain(Self::DESUGARS.keys(self))
            .chain(Self::FOR_OF_INDEX_WALKS.keys(self))
            .chain(Self::FOR_OF_ITERATORS.keys(self))
    }
}

#[cfg(debug_assertions)]
impl ModuleSemantics {
    /// How many facts have been recorded, for the guard that a *query* left no
    /// trace (`Elaborator::synthesize_arg_class`). A count suffices: every
    /// recording grows one of these maps.
    pub(crate) fn fact_count(&self) -> usize {
        self.bindings.references.len() + self.bindings.local_symbols.len() + self.types.fact_count()
    }
}
