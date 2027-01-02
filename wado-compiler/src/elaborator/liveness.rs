//! Source-level liveness / dead-code analysis (WEP 2026-05-16, 2026-05-26):
//! between `annotate_bodies` and `reify`, reachability from the
//! package-external boundary over the two edges annotate records — the use→def
//! edge of every name the source spells, and the dispatch decision at every
//! site that spells none.
//!
//! Only free functions and globals are classified for diagnostics; a method
//! counts as used so a function only it calls is not reported dead, but is
//! emitted only when a call reaches it.

use std::rc::Rc;

use super::held_types::{Head, HeldTypes, ImplsByHead, TraitImpl};
use super::item_reads::{Body, ItemReads};
use super::orchestration::AnnotateState;
use super::sem::DefaultMethodFacts;
use super::trait_env::{ImplMethodHeader, ImplTargetKey};
use super::tysys::TypeSystem;
use crate::ast::{
    self, AstId, Expr, Function, ImplBlock, Item, ItemBodies, Module, StructDecl, UseItem,
    Visibility, type_head_name,
};
use crate::defs::{DefId, DefTable};
use crate::hashmap::{IndexMap, IndexSet};
use crate::layered::{LayeredMap, LayeredSet};
use crate::module_source::ModuleSource;

/// Result of the source-level liveness analysis. Two root sets run over one call
/// graph: `E` reachable from production roots, `T` from `test` blocks. A
/// user-authored free function or global is live in `E`, test-only in `T \ E`,
/// dead in neither. The `E`/`T` split only picks which diagnostic is raised.
#[derive(Default, Clone)]
pub(crate) struct Liveness {
    /// Reachable from the roots that survive into the emitted program ∪ tests,
    /// which the reified TIR is pruned to. Narrower than `E ∪ T`: a method is a root
    /// of `E` so that a free function only it calls is not reported dead, but
    /// enters this set only when a call reaches it.
    pub(crate) emit_live: IndexSet<AstId>,
    /// The types `emit_live` holds: an impl derived for any other has no call
    /// to answer.
    pub(crate) held_types: IndexSet<Head>,
    /// Candidates reachable from neither production nor tests (`∉ E ∧ ∉ T`),
    /// in source order. `DeadFunction` / `DeadGlobal`.
    pub(crate) dead_items: Vec<AstId>,
    /// Candidates reachable from tests but not production (`∈ T \ E`), in
    /// source order. `TestOnlyFunction` / `TestOnlyGlobal`.
    pub(crate) test_only_items: Vec<AstId>,
}

impl Liveness {
    /// The held types alone, the rest dropped.
    pub(crate) fn into_held_types(self) -> IndexSet<Head> {
        self.held_types
    }
}

/// Which modules a liveness run sees, and so which roots it can trust.
pub(crate) enum LivenessScope {
    /// One compilation: the modules its entry reaches. Another module of the
    /// package may use an `internal` item unseen, so one counts as used.
    Compilation,
    /// A compilation for the test world. A test run leaves a module with no test
    /// to a compile that loads it, so this one answers for what it loads of the
    /// package.
    TestRun,
    /// A whole package, loaded together.
    Package(Box<PackageScope>),
}

/// One package's modules, sorted by what they are for.
pub(crate) struct PackageScope {
    /// Every member, in the package's order.
    pub(crate) members: Vec<ModuleSource>,
    /// The worlds the package gives a member, by the member.
    pub(crate) given: IndexMap<ModuleSource, Vec<String>>,
    /// The members given a world or naming their own. Their `pub` items, and
    /// what they re-export, are what the package offers.
    pub(crate) entries: IndexSet<ModuleSource>,
    /// What the entries reach by `use`: production code. A member outside it
    /// is test code.
    pub(crate) production: IndexSet<ModuleSource>,
    /// What the members given a world reach, with the worlds they are given.
    /// Each such member has a compile of its own for each world, which judges
    /// it.
    pub(crate) judged_apart: IndexMap<ModuleSource, IndexSet<String>>,
    /// Each entry no other compile judges, with what it reaches by `use`: this
    /// compile judges it against the worlds it names.
    pub(crate) judged_here: IndexMap<ModuleSource, IndexSet<ModuleSource>>,
}

/// What one module's visibility modifiers mean for liveness, under a scope.
struct ModuleRoots {
    /// Its `pub` items are offered beyond the package, and so are roots.
    offers_pub: bool,
    /// Whether another module uses its `internal` items is unknown here.
    internal_undecided: bool,
    /// It is test code: reaching an item from a test is its purpose.
    test_code: bool,
}

impl ModuleRoots {
    fn offers(&self, visibility: Visibility) -> bool {
        self.offers_pub && visibility.is_public()
    }

    fn undecided(&self, visibility: Visibility) -> bool {
        self.internal_undecided && visibility.is_internal()
    }
}

impl LivenessScope {
    /// Whether every body of `source`, called or not, reaches the checks that
    /// follow monomorphization, in a compile entered at `entry`.
    pub(crate) fn judges_whole(&self, source: &ModuleSource, entry: &ModuleSource) -> bool {
        source == entry
            || match self {
                Self::Compilation => false,
                Self::TestRun => source.is_entry_package(),
                Self::Package(package) => package.judged_here.contains_key(source),
            }
    }

    fn module_roots(&self, source: &ModuleSource) -> ModuleRoots {
        let compilation = ModuleRoots {
            offers_pub: true,
            internal_undecided: true,
            test_code: false,
        };
        match self {
            // Another package's modules keep the compilation rules: only their
            // own package decides their roots.
            Self::Compilation | Self::TestRun => compilation,
            Self::Package(_) if !source.is_entry_package() => compilation,
            Self::Package(package) => ModuleRoots {
                offers_pub: package.entries.contains(source),
                internal_undecided: false,
                test_code: !package.production.contains(source),
            },
        }
    }
}

/// Compute liveness over every loaded module, of which `own` are the ones no
/// snapshot serves, and what they state over `beneath`.
///
/// `world_export_names` holds every export name across all registered worlds; a
/// function whose name matches is a potential world entry point and is seeded
/// as a root, so a misdeclared entry (`fn run()` without `export`) survives
/// the prune after reify and still reaches the world-conformance check.
pub(crate) fn compute(
    modules: &IndexMap<ModuleSource, Module>,
    own: &[(&ModuleSource, &Module)],
    entry: &ModuleSource,
    state: &AnnotateState,
    beneath: Option<&LivenessIndex>,
    world_export_names: &IndexSet<String>,
    compiler_named: &CompilerNamed,
    scope: &LivenessScope,
) -> (Liveness, LivenessIndex) {
    let index = LivenessIndex::over(beneath, own, state);
    let mut graph = Graph::new(state, modules, index);
    for &(source, module) in own {
        let roots = scope.module_roots(source);
        let judged_whole = scope.judges_whole(source, entry);
        // Which candidates a lint reports is the emitter's to decide.
        let candidates = source.is_entry_package();
        // A file-level `#![allow(dead_code)]` waives the lint for every item in
        // the module — the idiom for test-helper files whose functions exist
        // only to back `test` blocks.
        let module_allows_dead =
            ast::inner_attrs_allow(&module.inner_attributes, ast::lint::DEAD_CODE);
        for (at, item) in module.items.iter().enumerate() {
            match item {
                Item::Function(func) => {
                    let key = func.id;
                    graph.hold_function(func, source, at, Member::Itself);
                    // Any module may be compiled as an entry of its own (a
                    // script `wado run` runs), so an `export` is a root
                    // wherever it is written. The last two catch roots with no
                    // visibility modifier (a misdeclared entry point, or a
                    // compiler item).
                    let named = compiler_named.named_function(source, &func.name);
                    if roots.offers(func.visibility)
                        || func.is_export
                        || (roots.offers_pub && world_export_names.contains(&func.name))
                        || named.is_some()
                        || roots.undecided(func.visibility)
                    {
                        graph.seed_export(key);
                    }
                    // What another module offers is emitted where a call
                    // reaches it, like anything else.
                    if judged_whole || func.is_export {
                        graph.seed_emit(key);
                    } else if let Some(&head) = named {
                        graph.index.held_emit_seeds.insert(key, head);
                    }
                    // Bodyless functions are compiler builtins / imports, not
                    // user-authored code that could be "dead". `#[allow(dead_code)]`
                    // (item- or module-level) opts an item out of the lint while
                    // leaving its call-graph edges intact.
                    if candidates
                        && func.body.is_some()
                        && !module_allows_dead
                        && !ast::attrs_allow(&func.attrs, ast::lint::DEAD_CODE)
                    {
                        graph.add_candidate(key, roots.test_code);
                    }
                }
                Item::Global(global) => {
                    // A global the user wrote is emitted, read or not: its
                    // initializer may trap (`global _X = panic(…)`), and one
                    // of the stdlib's does not. Only one visible beyond its
                    // file is a *use*, so an unread private global still
                    // reports dead without masking its callees.
                    let key = global.id;
                    graph.hold(key, source, at, Member::Itself);
                    if judged_whole || source.is_user_authored() {
                        graph.seed_emit(key);
                    }
                    if roots.offers(global.visibility) || roots.undecided(global.visibility) {
                        graph.seed_export(key);
                    }
                    if candidates
                        && !module_allows_dead
                        && !ast::attrs_allow(&global.attributes, ast::lint::DEAD_CODE)
                    {
                        graph.add_candidate(key, roots.test_code);
                    }
                }
                Item::Struct(struct_decl) => {
                    // A field default is materialized by reify wherever the
                    // struct is built with the field omitted (and by the
                    // auto-derived `Default::default`), so any function it
                    // references is used whether or not the struct is, and is
                    // emitted once a value of the struct is held. Structs are
                    // not report candidates, so the extra live entry is
                    // harmless.
                    let key = struct_decl.id;
                    if field_defaults(struct_decl).next().is_some() {
                        graph.hold(key, source, at, Member::Itself);
                        graph.seed_export(key);
                        if judged_whole {
                            graph.seed_emit(key);
                        }
                    }
                }
                Item::Impl(impl_block) => {
                    // A method rides the graph on the call that reaches it. It
                    // is a root only where that call is minted after this pass:
                    // by synthesis dispatching the trait, or by the compiler
                    // naming an inherent method itself, either on a value of
                    // the type.
                    let minted_for =
                        (compiler_named.synthesis_dispatched_impls).get(&impl_block.id);
                    let self_name = type_head_name(&impl_block.ty);
                    for (nth, method) in impl_block.methods.iter().enumerate() {
                        let key = method.id;
                        graph.hold_function(method, source, at, Member::Method(nth));
                        graph.seed_export(key);
                        if judged_whole {
                            graph.seed_emit(key);
                        } else if compiler_named.names_method(self_name, &method.name) {
                            let head = Head::of_impl(state, impl_block.id);
                            graph.index.held_emit_seeds.insert(key, head);
                        } else if let Some(&head) = minted_for {
                            graph.index.held_emit_seeds.insert(key, head);
                        }
                    }
                    // A constant's body is materialized at every read, so what
                    // it calls is emitted with a body reading it.
                    for (nth, constant) in impl_block.constants.iter().enumerate() {
                        let key = constant.id;
                        graph.hold(key, source, at, Member::Constant(nth));
                        graph.seed_export(key);
                        if judged_whole {
                            graph.seed_emit(key);
                        }
                    }
                }
                Item::Trait(trait_decl) => {
                    seed_operations(&mut graph, &trait_decl.methods, source, at, Dispatch::Fact);
                    let visibility = trait_decl.visibility;
                    if roots.offers(visibility) || roots.undecided(visibility) {
                        graph.seed_offered(trait_decl.id);
                    }
                }
                Item::Interface(interface_decl) => {
                    seed_operations(
                        &mut graph,
                        &interface_decl.methods,
                        source,
                        at,
                        Dispatch::MintedLater,
                    );
                }
                Item::Resource(resource_decl) => {
                    seed_operations(
                        &mut graph,
                        &resource_decl.methods,
                        source,
                        at,
                        Dispatch::MintedLater,
                    );
                }
                Item::Test(test) => {
                    // Test blocks are roots of the `T` (test-reachable) closure
                    // only — never the production `E` closure. A function reached
                    // solely from a test is therefore classified `test-only`
                    // rather than live, so genuinely dead production code is not
                    // masked by a lingering test reference.
                    let key = test.id;
                    graph.hold(key, source, at, Member::Itself);
                    graph.seed_test(key);
                }
                // What an offering module re-exports is offered too. Elsewhere
                // a `pub` item is a root of its own, so only this case needs it.
                Item::Use(use_decl) if roots.offers_pub && use_decl.visibility.is_public() => {
                    let sites = use_decl.items.iter().flat_map(|item| match item {
                        UseItem::Simple { id, .. } => vec![*id],
                        UseItem::InterfaceFunctions { id, functions, .. } => std::iter::once(*id)
                            .chain(functions.iter().map(|f| f.id))
                            .collect(),
                        UseItem::Wildcard | UseItem::Namespace(_) => Vec::new(),
                    });
                    for site in sites {
                        let bindings = &state.module_semantics[source].bindings;
                        if let Some(def) = bindings.references.get(&site) {
                            graph.seed_offered(*def);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    graph.finish()
}

/// Where a declared method's only call comes from.
#[derive(PartialEq)]
enum Dispatch {
    /// A trait method: the call site records the fact that reaches the body.
    Fact,
    /// An `interface` or `resource` operation, whose wrapper
    /// `synthesis::effect_dispatch` mints after this pass.
    MintedLater,
}

/// Add the edges of every declared method carrying a body or a parameter
/// default, and root the two kinds no dispatch fact names: an operation, and
/// one with a parameter default that reify materializes at the call.
fn seed_operations(
    graph: &mut Graph<'_>,
    methods: &[Function],
    source: &ModuleSource,
    item: usize,
    dispatch: Dispatch,
) {
    for (nth, method) in methods.iter().enumerate() {
        let has_param_default = method.params.iter().any(|p| p.default.is_some());
        if method.body.is_none() && !has_param_default {
            continue;
        }
        let key = method.id;
        graph.hold_function(method, source, item, Member::Method(nth));
        if dispatch == Dispatch::MintedLater || has_param_default {
            graph.seed_world(key);
        }
    }
}

/// Where what an item holds is written.
struct Held {
    source: ModuleSource,
    /// Its position among the module's items.
    item: usize,
    member: Member,
    /// Whether the item is outside the stdlib, and so may name a candidate. A
    /// file of another package may, by importing back into the entry's.
    user_authored: bool,
}

/// Which bodies of an item one declaration holds, a member by its position
/// among its kind.
#[derive(Clone, Copy)]
enum Member {
    Itself,
    Method(usize),
    Constant(usize),
}

impl Held {
    /// The bodies themselves.
    fn bodies<'m>(&self, modules: &'m IndexMap<ModuleSource, Module>) -> Vec<Body<'m>> {
        let item = &modules[&self.source].items[self.item];
        match (item, self.member) {
            (Item::Function(func), Member::Itself) => function_bodies(func).collect(),
            (Item::Global(global), Member::Itself) => vec![Body::Expr(&global.initializer)],
            (Item::Struct(decl), Member::Itself) => field_defaults(decl).map(Body::Expr).collect(),
            (Item::Test(test), Member::Itself) => vec![Body::Block(&test.body)],
            (Item::Impl(ImplBlock { constants, .. }), Member::Constant(nth)) => {
                vec![Body::Expr(&constants[nth].value)]
            }
            (_, Member::Method(nth)) => match item.bodies() {
                ItemBodies::Functions(methods) => function_bodies(&methods[nth]).collect(),
                ItemBodies::Test(_) | ItemBodies::Global(_) | ItemBodies::None => {
                    unreachable!("an item with methods holds functions")
                }
            },
            (_, Member::Itself | Member::Constant(_)) => {
                unreachable!("a body is held where the walk of its item found it")
            }
        }
    }
}

/// The bodies `func` holds. A parameter default is materialized by reify at
/// every call site that omits the argument, so anything it references is
/// reachable whenever the function itself is. Holding it in the function (not a
/// seed) keeps that precise: a dead function's defaults stay dead too.
fn function_bodies(func: &Function) -> impl Iterator<Item = Body<'_>> {
    let defaults = (func.params.iter()).filter_map(|p| p.default.as_ref().map(Body::Expr));
    (func.body.as_ref().map(Body::Block).into_iter()).chain(defaults)
}

fn field_defaults(decl: &StructDecl) -> impl Iterator<Item = &Expr> {
    decl.fields
        .iter()
        .filter_map(|field| field.default.as_ref())
}

/// What the loaded modules state of the call graph, layered as the modules
/// are. What is reached is each compile's own to work out.
#[derive(Default)]
pub(crate) struct LivenessIndex {
    /// The bodies, by the item holding them.
    held: LayeredMap<AstId, Held>,
    /// The walks of each trait default method: the module whose walk it is, and
    /// the impl block inheriting it.
    inherited: LayeredMap<AstId, Vec<(ModuleSource, AstId)>>,
    /// The impls of each trait.
    impls: LayeredMap<DefId, Vec<DefId>>,
    impls_by_head: ImplsByHead,
    /// The impl methods a method stands for, each with the head whose values
    /// its block serves: monomorphization picks the block, and picks one only
    /// for a type the program holds. `None` where any type may take the block.
    /// See the WEP's Liveness section.
    stands_for: LayeredMap<AstId, Vec<(AstId, Option<Head>)>>,
    /// `owner -> called items`, for the calls no body spells.
    edges: LayeredMap<AstId, Vec<AstId>>,
    /// The methods of each trait that have a default body.
    default_bodies: LayeredMap<AstId, Vec<AstId>>,
    /// `test` block roots — seeds of the `T` closure.
    test_seeds: LayeredSet<AstId>,
    /// Roots that survive into the emitted program — seeds of the set the
    /// reified TIR is pruned to. Neither a subset nor a superset of
    /// [`Graph::export_seeds`]: a method enters only when called, an unread
    /// private global enters anyway.
    emit_seeds: LayeredSet<AstId>,
    /// What the compiler calls after this pass: emitted once the head beside
    /// each is held.
    held_emit_seeds: LayeredMap<AstId, Option<Head>>,
}

impl LivenessIndex {
    /// What `own` state of traits and their impls, over `beneath`, which holds
    /// the rest of the program.
    fn over(
        beneath: Option<&Self>,
        own: &[(&ModuleSource, &Module)],
        state: &AnnotateState,
    ) -> Self {
        let bottom = Self::default();
        let beneath = beneath.unwrap_or(&bottom);
        let mut index = Self {
            held: LayeredMap::over(&beneath.held),
            inherited: LayeredMap::over(&beneath.inherited),
            impls: LayeredMap::over(&beneath.impls),
            impls_by_head: LayeredMap::over(&beneath.impls_by_head),
            stands_for: LayeredMap::over(&beneath.stands_for),
            edges: LayeredMap::over(&beneath.edges),
            default_bodies: LayeredMap::over(&beneath.default_bodies),
            test_seeds: LayeredMap::over(&beneath.test_seeds),
            emit_seeds: LayeredMap::over(&beneath.emit_seeds),
            held_emit_seeds: LayeredMap::over(&beneath.held_emit_seeds),
        };
        for &(source, module) in own {
            for &(block, method) in state.module_semantics[source].default_method_facts.keys() {
                index.inherited.gather(method, (source.clone(), block));
            }
            for item in &module.items {
                let Item::Trait(trait_decl) = item else {
                    continue;
                };
                let methods = trait_decl.methods.iter();
                let with_body = methods.filter(|m| m.body.is_some()).map(|m| m.id);
                (index.default_bodies).insert(trait_decl.id, with_body.collect());
                for holder in &trait_decl.methods {
                    if let Some(held) = holder.holds_contracts_of {
                        index.edges.gather(held, holder.id);
                    }
                }
            }
        }
        index.enter_impls(&state.tysys);
        index
    }

    /// Enter which impl methods one method stands for, where only
    /// monomorphization can say which block a call reaches.
    fn enter_impls(&mut self, tysys: &TypeSystem) {
        let defs = tysys.resolutions.defs();
        let headers = &tysys.trait_env.impl_headers;
        for (&block, header) in headers.own() {
            let Some(trait_) = header.trait_def() else {
                continue;
            };
            self.impls.gather(trait_, block);
            let head = Head::of_target(&header.target);
            (self.impls_by_head).gather(head, TraitImpl { block, trait_ });
            for method in &header.methods {
                let Some(declared) = method.answers.map(|declared| defs.ast_id(declared)) else {
                    continue;
                };
                // A call through a generic bound has its block picked by
                // monomorphization, so the trait's method stands for every
                // impl's.
                let answering = defs.ast_id(method.def);
                self.stands_for.gather(declared, (answering, head));
                // Every impl of a method its trait binds by a `contract` opens
                // with a call to the clauses' holder, which reify mints after
                // this pass.
                let holders: Vec<AstId> = self.edges.gathered(&declared).copied().collect();
                if !holders.is_empty() {
                    self.edges.gather_all(answering, holders);
                }
            }
        }
        // Coherence Rule 1: a generic block and one written for a single
        // instantiation of the same head mangle to one name, and the specific
        // block wins. A blanket over a bare type parameter covers every head,
        // so it yields to every other block of its trait. The source spells
        // only the call through the generic block, so its method must reach the
        // specific one or monomorphization never sees the block it has to yield
        // to.
        for trait_ in self.impls.own().keys() {
            let blocks: Vec<DefId> = self.impls.gathered(trait_).copied().collect();
            for &generic_block in &blocks {
                let generic = &headers[&generic_block];
                if generic.is_concrete() {
                    continue;
                }
                let covers_every_head = matches!(generic.target, ImplTargetKey::TypeParam { .. });
                let generic_beneath = headers.lies_beneath(&generic_block);
                for &specific_block in &blocks {
                    // A pair beneath is entered there.
                    if generic_beneath && headers.lies_beneath(&specific_block) {
                        continue;
                    }
                    let specific = &headers[&specific_block];
                    let yields = specific_block != generic_block
                        && (covers_every_head
                            || (specific.is_concrete() && specific.target == generic.target));
                    if !yields {
                        continue;
                    }
                    let head = Head::of_target(&specific.target);
                    for method in &generic.methods {
                        if let Some(yields_to) =
                            ImplMethodHeader::declared(&specific.methods, &method.name)
                        {
                            let to = (defs.ast_id(yields_to.def), head);
                            self.stands_for.gather(defs.ast_id(method.def), to);
                        }
                    }
                }
            }
        }
    }
}

/// Call graph plus the root sets and report candidates, assembled in one
/// walk. A body is read when a closure first reaches it.
struct Graph<'a> {
    state: &'a AnnotateState,
    modules: &'a IndexMap<ModuleSource, Module>,
    index: LivenessIndex,
    /// Production roots (world exports, `pub` / `export` / `internal` items,
    /// methods, struct-field defaults) — seeds of the `E` closure. Only this
    /// compile's own modules have any: what a snapshot serves names no
    /// candidate, and a method it dispatches to is a root of its own.
    export_seeds: Vec<AstId>,
    /// User-authored free functions / globals eligible for dead reporting,
    /// in source order.
    report_candidates: Vec<AstId>,
    /// The candidates declared in test code, which a test may be alone in
    /// reaching.
    test_code: IndexSet<AstId>,
}

impl<'a> Graph<'a> {
    fn new(
        state: &'a AnnotateState,
        modules: &'a IndexMap<ModuleSource, Module>,
        index: LivenessIndex,
    ) -> Self {
        Self {
            state,
            modules,
            index,
            export_seeds: Vec::new(),
            report_candidates: Vec::new(),
            test_code: IndexSet::default(),
        }
    }

    fn add_candidate(&mut self, key: AstId, test_code: bool) {
        self.report_candidates.push(key);
        if test_code {
            self.test_code.insert(key);
        }
    }

    fn seed_export(&mut self, key: AstId) {
        self.export_seeds.push(key);
    }

    /// Seed what a module offers: a trait's default bodies come with it, since
    /// an impl this graph does not see may inherit one.
    fn seed_offered(&mut self, key: AstId) {
        self.seed_export(key);
        let defaults = self.index.default_bodies.get(&key);
        self.export_seeds.extend(defaults.into_iter().flatten());
    }

    fn seed_test(&mut self, key: AstId) {
        self.index.test_seeds.add(key);
    }

    /// Seed a root of the emitted program: reify emits it whether or not
    /// anything reaches it. Not itself a use, so the `E` closure is unmoved.
    fn seed_emit(&mut self, key: AstId) {
        self.index.emit_seeds.add(key);
    }

    /// Seed a root of both closures: it is emitted, and so counts as used.
    fn seed_world(&mut self, key: AstId) {
        self.seed_export(key);
        self.seed_emit(key);
    }

    fn hold_function(
        &mut self,
        func: &Function,
        source: &ModuleSource,
        item: usize,
        member: Member,
    ) {
        if function_bodies(func).next().is_some() {
            self.hold(func.id, source, item, member);
        }
    }

    fn hold(&mut self, owner: AstId, source: &ModuleSource, item: usize, member: Member) {
        let held = Held {
            source: source.clone(),
            item,
            member,
            user_authored: source.is_user_authored(),
        };
        self.index.held.insert(owner, held);
    }

    fn defs(&self) -> &'a DefTable {
        self.state.tysys.resolutions.defs()
    }

    /// What the bodies `owner` holds read in their own module's walk.
    fn reads(&self, owner: AstId, held: &Held) -> Rc<ItemReads> {
        let sem = &self.state.module_semantics[&held.source];
        let bodies = || held.bodies(self.modules);
        (sem.reads).item(self.defs(), owner, bodies, &sem.bindings, &sem.types)
    }

    /// The walks of the trait default `method`, each with the impl block
    /// inheriting it.
    fn inherited(&self, method: AstId) -> impl Iterator<Item = (AstId, &'a DefaultMethodFacts)> {
        let state = self.state;
        (self.index.inherited.gathered(&method)).map(move |(source, block)| {
            let walks = &state.module_semantics[source].default_method_facts;
            (*block, &walks[&(*block, method)])
        })
    }

    /// What a trait's default `method` reads in the walk `facts` holds.
    fn inherited_reads(&self, method: AstId, facts: &DefaultMethodFacts) -> Rc<ItemReads> {
        let bodies = || self.index.held[&method].bodies(self.modules);
        (facts.reads).item(self.defs(), method, bodies, &facts.bindings, &facts.types)
    }

    /// Run each reachability closure and classify each report candidate.
    fn finish(self) -> (Liveness, LivenessIndex) {
        let production = self.used_from(self.export_seeds.clone());
        let tests = self.used_from(self.index.test_seeds.keys().copied().collect());
        let (emit_live, held_types) = self.emitted();

        let mut dead_items = Vec::new();
        let mut test_only_items = Vec::new();
        for key in &self.report_candidates {
            if production.contains(key) {
                continue;
            }
            if tests.contains(key) {
                if !self.test_code.contains(key) {
                    test_only_items.push(*key);
                }
            } else {
                dead_items.push(*key);
            }
        }

        let liveness = Liveness {
            emit_live,
            held_types,
            dead_items,
            test_only_items,
        };
        (liveness, self.index)
    }

    /// What `work` uses, as far as a report candidate may be used: a stdlib
    /// body names nothing beyond the stdlib. It reaches further only by
    /// dispatch to a method, which is a root of the production closure anyway.
    fn used_from(&self, mut work: Vec<AstId>) -> IndexSet<AstId> {
        let mut reached: IndexSet<AstId> = IndexSet::default();
        while let Some(key) = work.pop() {
            if !reached.insert(key) {
                continue;
            }
            work.extend(self.index.edges.gathered(&key));
            work.extend(self.index.stands_for.gathered(&key).map(|(id, _)| id));
            if let Some(held) = self.index.held.get(&key).filter(|held| held.user_authored) {
                work.extend(&self.reads(key, held).names);
                for (_, facts) in self.inherited(key) {
                    work.extend(&self.inherited_reads(key, facts).names);
                }
            }
        }
        reached
    }

    /// What the emitted program calls, and the types it holds. An impl
    /// monomorphization may pick waits until a reached item holds a type its
    /// block serves.
    fn emitted(&self) -> (IndexSet<AstId>, IndexSet<Head>) {
        let index = &self.index;
        let mut held_types = HeldTypes::new(self.state, &index.impls_by_head);
        let mut reached: IndexSet<AstId> = IndexSet::default();
        let mut waiting: IndexMap<Head, Vec<Picked<'a>>> = IndexMap::default();
        let mut work: Vec<AstId> = (index.emit_seeds.keys())
            .chain(index.test_seeds.keys())
            .copied()
            .collect();
        let mut picked: Vec<(Picked<'a>, Option<Head>)> = (index.held_emit_seeds.iter())
            .map(|(&id, &head)| (Picked::Item(id), head))
            .collect();
        loop {
            for head in held_types.take_new() {
                let woken = waiting.swap_remove(&head).into_iter().flatten();
                picked.extend(woken.map(|item| (item, None)));
                // The defaults of a struct's fields go with it.
                work.extend(held_types.declaration(head));
            }
            if let Some((item, head)) = picked.pop() {
                match (head, item) {
                    (Some(head), item) if !held_types.holds(head) => {
                        waiting.entry(head).or_default().push(item);
                    }
                    (_, Picked::Item(id)) => work.push(id),
                    (_, Picked::Inherited(method, facts)) => {
                        let reads = self.inherited_reads(method, facts);
                        work.extend(&reads.names);
                        held_types.hold(&reads.types);
                    }
                }
                continue;
            }
            let Some(key) = work.pop() else {
                return (reached, held_types.into_heads());
            };
            if !reached.insert(key) {
                continue;
            }
            work.extend(index.edges.gathered(&key));
            let impls = index.stands_for.gathered(&key);
            picked.extend(impls.map(|&(id, head)| (Picked::Item(id), head)));
            if let Some(held) = index.held.get(&key) {
                let reads = self.reads(key, held);
                work.extend(&reads.names);
                held_types.hold(&reads.types);
                for (block, facts) in self.inherited(key) {
                    let walk = Picked::Inherited(key, facts);
                    picked.push((walk, Head::of_impl(self.state, block)));
                }
            }
        }
    }
}

/// What waits for a type its impl serves.
enum Picked<'a> {
    Item(AstId),
    /// The walk of a trait's default method for one impl inheriting it.
    Inherited(AstId, &'a DefaultMethodFacts),
}

/// What the compiler names by construction, so no edge in this graph reaches
/// it. Each entry is one entity, not a whole type: registering a type would
/// root every method on it.
#[derive(Default)]
pub(crate) struct CompilerNamed {
    /// Inherent methods, by the type that declares them.
    pub(crate) methods: IndexMap<String, IndexSet<String>>,
    /// Free functions, by the module that declares them — the CM ABI helpers.
    /// Beside each is the head its calls are minted for, where one is.
    pub(crate) functions: IndexMap<ModuleSource, IndexMap<String, Option<Head>>>,
    /// `impl` blocks whose trait a synthesis pass dispatches — see
    /// [`crate::compiler_item::CompilerItem::dispatched_by_synthesis`]. Their
    /// methods are emitted once the head beside the block is held: no edge here
    /// can name a call minted after this pass.
    pub(crate) synthesis_dispatched_impls: IndexMap<AstId, Option<Head>>,
}

impl CompilerNamed {
    fn names_method(&self, owner: Option<&str>, name: &str) -> bool {
        owner.is_some_and(|owner| {
            self.methods
                .get(owner)
                .is_some_and(|names| names.contains(name))
        })
    }

    /// The entry of [`Self::functions`] for `name`, `None` where it has none.
    fn named_function(&self, source: &ModuleSource, name: &str) -> Option<&Option<Head>> {
        self.functions.get(source)?.get(name)
    }
}
