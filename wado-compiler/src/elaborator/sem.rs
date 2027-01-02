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

use super::item_reads::ReadCache;
use crate::ast::{AstId, GlobalDecl, Item, ItemBodies, Module, TestDecl};
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::RefKind;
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
    /// The bodies reify skips: each holds an error its walk logged, an
    /// expression it typed with the error type, a syntax error or a misplaced
    /// `vouched`, or is a trait default body of a module reify leaves out.
    /// The `vouched` check skips those whose walk or parse faulted them,
    /// whose facts are partial. A fault outside every body keeps the whole
    /// module from reify.
    pub(crate) faulted_bodies: IndexSet<BodyKey>,
    pub(crate) reads: ReadCache,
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
            // From the initializer to the declaration's `;`, which an
            // expression's own span may fall short of.
            ItemBodies::Global(global) => holds(&global.initializer.span().merge(&global.span))
                .then_some(BodyKey::Own(global.id)),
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
    pub(crate) reads: ReadCache,
}

/// A fact kind [`crate::semantics::Semantics`] answers by `AstId`, by where it
/// lives: a binding is recorded once per module, a body fact once per walk
/// that reached the node — the module's own and one per tuple `for-of` element
/// ([`types::TypeAnnotations::all`]).
pub(crate) enum Fact<V: 'static> {
    Bindings(fn(&ModuleBindings) -> &IndexMap<AstId, V>),
    Body(fn(&types::BodyFacts) -> &IndexMap<AstId, V>),
}

// Hand-written so the copy does not demand `V: Copy`: a `Fact` is a function
// pointer whatever it maps to.
impl<V> Clone for Fact<V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<V> Copy for Fact<V> {}

impl<V> Fact<V> {
    /// Every `(site, value)` this module's walks recorded, a site repeated once
    /// per walk that reached it.
    pub(crate) fn entries(self, sem: &ModuleSemantics) -> impl Iterator<Item = (AstId, &V)> {
        let bindings = match self {
            Self::Bindings(map) => Some(map(&sem.bindings).iter()),
            Self::Body(_) => None,
        };
        let body = match self {
            Self::Bindings(_) => None,
            Self::Body(map) => Some(sem.types.walks().flat_map(move |facts| map(facts).iter())),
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
        let binding = match self {
            Self::Bindings(map) => map(&sem.bindings).get(&id),
            Self::Body(_) => None,
        };
        let body = match self {
            Self::Bindings(_) => None,
            Self::Body(map) => Some(sem.types.all(map, id)),
        };
        binding.into_iter().chain(body.into_iter().flatten())
    }

    fn sites(self, sem: &ModuleSemantics) -> impl Iterator<Item = AstId> + '_ {
        self.entries(sem).map(|(id, _)| id)
    }
}

impl ModuleSemantics {
    pub(crate) const REFERENCES: Fact<AstId> = Fact::Bindings(|b| &b.references);
    pub(crate) const LOCAL_SYMBOLS: Fact<Symbol> = Fact::Bindings(|b| &b.local_symbols);
    pub(crate) const LOCAL_TYPES: Fact<TypeId> = Fact::Body(|t| &t.local_types);
    pub(crate) const EXPRESSION_TYPES: Fact<TypeId> = Fact::Body(|t| &t.expression_types);
    pub(crate) const LENT_NAMES: Fact<RefKind> = Fact::Body(|t| &t.lent_names);
    pub(crate) const METHOD_DISPATCH: Fact<types::MethodDispatch> =
        Fact::Body(|t| &t.method_dispatch);
    pub(crate) const STATIC_METHOD_DISPATCH: Fact<types::StaticMethodDispatch> =
        Fact::Body(|t| &t.static_method_dispatch);
    pub(crate) const DEFAULT_SITES: Fact<types::DefaultSite> = Fact::Body(|t| &t.default_sites);
    pub(crate) const CALL_PARAM_TYPES: Fact<Vec<TypeId>> = Fact::Body(|t| &t.call_param_types);
    pub(crate) const GENERIC_INSTANTIATIONS: Fact<types::GenericInstantiation> =
        Fact::Body(|t| &t.generic_instantiations);
    pub(crate) const COERCIONS: Fact<types::CoercionChoice> = Fact::Body(|t| &t.coercions);
    pub(crate) const DESUGARS: Fact<types::DesugarKind> = Fact::Body(|t| &t.desugars);
    pub(crate) const FOR_OF_INDEX_WALKS: Fact<types::ForOfIndexWalk> =
        Fact::Body(|t| &t.for_of_index_walks);
    pub(crate) const FOR_OF_ITERATORS: Fact<types::ForOfIteratorInfo> =
        Fact::Body(|t| &t.for_of_iterator);
    pub(crate) const INDEX_ASSIGN_DISPATCH: Fact<types::OperatorDispatch> =
        Fact::Body(|t| &t.index_assign_dispatch);

    /// The node of every fact this module's walk recorded that `Semantics`
    /// answers from — the list its routing is built over.
    pub(crate) fn fact_sites(&self) -> impl Iterator<Item = AstId> + '_ {
        Self::REFERENCES
            .sites(self)
            .chain(Self::LOCAL_SYMBOLS.sites(self))
            .chain(Self::LOCAL_TYPES.sites(self))
            .chain(Self::EXPRESSION_TYPES.sites(self))
            .chain(Self::LENT_NAMES.sites(self))
            .chain(Self::METHOD_DISPATCH.sites(self))
            .chain(Self::STATIC_METHOD_DISPATCH.sites(self))
            .chain(Self::CALL_PARAM_TYPES.sites(self))
            .chain(Self::GENERIC_INSTANTIATIONS.sites(self))
            .chain(Self::COERCIONS.sites(self))
            .chain(Self::DESUGARS.sites(self))
            .chain(Self::FOR_OF_INDEX_WALKS.sites(self))
            .chain(Self::FOR_OF_ITERATORS.sites(self))
            .chain(Self::INDEX_ASSIGN_DISPATCH.sites(self))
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
