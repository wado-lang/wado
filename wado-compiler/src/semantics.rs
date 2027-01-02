//! Semantic analysis — the shared frontend entry point. [`semantics`] runs the
//! same lex → parse → bind → load → analyze → resolve pipeline
//! `compile_with_options` does, then stops: everything downstream exists only to
//! emit Wasm bytes. The resulting [`Semantics`] carries every fact an editor
//! query needs without paying for monomorphize / lower / codegen.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use crate::analyze::Analyzer;
use crate::ast::{
    AstId, AstIdSpace, AstVisitor, ExportTarget, Expr, ForOfStmt, IdCollector, ImplBlock, Item,
    ItemBodies, Module, SelfKind, UseDecl, Visibility,
};
use crate::ast_index::{AstIndex, FunctionLocation};
use crate::body_checks::Findings;
use crate::compiler_host::{
    Code, CompilerHost, Diagnostic, DiagnosticSpan, ErasedHost, LocalBoxFuture, LogLevel, Severity,
};
use crate::compiler_trace;
use crate::component_model::{CmInterfaceRegistry, UserCmError, declares_cm_binding};
use crate::coverage::{CoverageMap, CoverageScope, plan_module, render_plan};
use crate::defs::DefId;
use crate::dependency_snapshot::order_by_layer;
use crate::effect_check::{BodyFacts, CheckedBodies};
use crate::elaborator::Elaborator;
use crate::elaborator::assert::render_plans;
use crate::elaborator::flow::ExprTypes;
use crate::elaborator::liveness::{Liveness, LivenessScope, PackageScope};
use crate::elaborator::orchestration::{AnnotateState, rt_unreachable_calls};
use crate::elaborator::sem::types::{
    CoercionKind, DesugarKind, FallbackSite, MethodDispatch, TypeAnnotations,
};
use crate::elaborator::sem::{Fact, ModuleSemantics};
use crate::entry_name::EntryName;
use crate::hashmap::{IndexMap, IndexSet};
use crate::kiln::InvocationIndex;
use crate::kiln::request_adapter::inject_kiln_request_adapter;
use crate::layered::LayeredMap;
use crate::loader::resolve_use_decl_source;
use crate::logger::Logger;
use crate::marker::write_out_markers;
use crate::module_path::resolve_import_with_entry;
use crate::module_source::{ModuleSource, ModuleSourceInterner, ParseModules};
use crate::name::RefKind;
use crate::pgo::{Applied, MarkMap};
use crate::resolve::Resolutions;
use crate::source_place::{self, Step};
use crate::stdlib_snapshot::{
    get_or_init_snapshot, judged_modules, reparsed_snapshot_module, snapshot_sources,
};
use crate::symbol::{Symbol, SymbolTable};
use crate::symbol_notation::SymbolNotation;
use crate::tir::{
    EffectRows, FunctionRef, ResolvedType, StructDef, TemplateId, TirFunction, TirModule,
    TirStruct, TypeId,
};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::unparse::unparse_contract_clause_renamed;
use crate::wit_emit::{WitContract, WitEmitInput};
use crate::world_registry::{ExportMapping, ExportMappings, WorldRegistry, world_key};
use crate::{
    ast, load_erased, loader, parse, provider_directives, report_without_span, symbol_notation,
};

/// A ready-to-query analysis result.
///
/// `Semantics` owns every piece of semantic state produced by the analysis
/// pipeline. The AST modules are preserved verbatim (so positions,
/// [`AstId`]s, and spans resolve against the same tree the parser saw).
/// [`SymbolTable`] is owned; [`TypeTable`] is exposed as an immutable
/// snapshot taken at the end of resolve. LSP queries read the snapshot.
/// The lowering pipeline consumes the shared `state` field to continue
/// interning types into the same table without invalidating the snapshot.
pub struct Semantics {
    pub entry_module_source: ModuleSource,
    pub modules: IndexMap<ModuleSource, Module>,
    pub symbols: SymbolTable,
    pub types: TypeTable,
    /// `ModuleSource` interner shared with the analyze + resolve phases; an LSP
    /// query borrows it to resolve a clicked import path.
    ///
    /// Single-threaded, one `borrow_mut` at a time: never hold a `RefMut` across
    /// a call into [`Semantics`] or [`crate::Elaborator`], or the nested borrow
    /// panics. Write `sem.interner.borrow_mut().<one call>` and let it drop.
    pub interner: std::rc::Rc<std::cell::RefCell<ModuleSourceInterner>>,
    /// The redirects the load followed, so a query resolves an import to the
    /// module the loader loaded.
    invocations: InvocationIndex,
    /// Per-module structural index (name spans, write targets, span lookup),
    /// built on the first query into its module ([`Self::ast_index`]). LSP
    /// queries (and the in-tree [`name_span_of`] / [`span_of_key`] helpers)
    /// consult this instead of re-walking the AST on every request. A batch
    /// compile queries few modules, and a package check loads megabytes of
    /// generated parsers none of its queries reach.
    ast_indices: IndexMap<ModuleSource, OnceCell<AstIndex>>,
    /// Shared elaborator state from [`Elaborator::annotate_modules`], paired with
    /// `is_complete` to distinguish three outcomes: `(None, false)` — analyze or
    /// resolve bailed, leaving only `symbols` + `ast_indices`; `(Some(_), false)`
    /// — annotate finished but the body walk or reify bailed; `(Some(_), true)`
    /// — full success. Batch compilation rejects all but the last.
    pub(crate) state: Option<AnnotateState>,
    /// Which module's parse minted each id space, over the loaded modules. Lets
    /// bare-`AstId` facts be resolved back to their owning module (spans, URIs)
    /// without carrying a module in every key.
    pub(crate) space_modules: ParseModules,
    /// Which [`ModuleSemantics`] may hold a fact at a node — the routing every
    /// `AstId`-keyed query below reads through, in place of a second copy.
    pub(crate) fact_homes: FactHomes,
    /// TIR modules produced by [`crate::elaborator::Elaborator::build_tir_from_state`].
    /// The batch compiler consumes these directly, and only when complete.
    /// Otherwise a module is left out when its walk, its parse or a misplaced
    /// `vouched` logged an error outside every body, when its walk typed an
    /// expression there with the error type, or when its reify
    /// copies a default or an associated constant's value from a module left
    /// out.
    /// Each module kept lacks the bodies such an error stands in, so its calls
    /// and reads may name a function or global no module holds.
    pub(crate) tir_modules: IndexMap<ModuleSource, TirModule>,
    /// The functions reify made that the program does not emit, by module,
    /// which `tir_modules` leaves out: the checks over the TIR judge every
    /// body, and every other reader sees what is emitted.
    pub(crate) unemitted: IndexMap<ModuleSource, Vec<Rc<RefCell<TirFunction>>>>,
    /// Source-level liveness produced between `annotate_bodies` and `reify`.
    /// `dead_items` feeds the unused-diagnostics emitter; `emit_live` is the
    /// set the reified TIR is pruned to. Empty when annotate did not complete.
    pub(crate) liveness: Liveness,
    /// True when every analysis phase ran to completion without bailing.
    /// Batch compilation refuses to continue when this is false; LSP queries
    /// proceed with whatever partial state the phases managed to produce.
    pub(crate) is_complete: bool,
    /// Compiler-owned WIT emit facts (target world + default interface). Set by
    /// the CLI before WIT emission so `wado wit` and the `wado compile` embed
    /// path derive them identically. `None` until set.
    pub(crate) wit_contract: Option<WitContract>,
    /// What each `export(World::name)` in the entry module names. Empty unless
    /// lowering succeeded.
    pub(crate) export_mappings: ExportMappings,
    /// The name each type the entry's `export use` adopts is published under.
    published_names: IndexMap<DefId, String>,
    /// The coverage plan reify instrumented this compile with, under
    /// `wado test --coverage` or `--pgo`.
    pub(crate) coverage: Option<CoverageMap>,
    /// Where the profile this compile applied marked code rare.
    pub(crate) marks: Option<MarkMap>,
    /// The modules served from the snapshot seeding this, whose build checked
    /// them: a user's code cannot change what a check finds in one.
    pub(crate) snapshot_modules: IndexSet<ModuleSource>,
    /// What the effect check found of the bodies of `snapshot_modules`. A
    /// snapshot holds its own modules' too, for the compiles it seeds.
    pub(crate) checked: Rc<CheckedBodies>,
}

/// A definition location, assembled from a symbol.
///
/// Returned by [`Semantics::definition_of`]. The `uri` is derived from
/// `ModuleSource::source_path` — it is present for user-authored
/// modules (entry point, local files) and absent for stdlib / builtin
/// sources that have no on-disk URI.
pub struct Definition {
    pub module: ModuleSource,
    pub ast_id: AstId,
    pub span: Option<Span>,
    pub uri: Option<String>,
}

/// Why [`Semantics::resolve_symbol_notation`] could not resolve a notation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolResolveError {
    /// The notation's module is not loaded in this `Semantics`.
    ModuleNotLoaded,
    /// The module is loaded but defines no matching symbol or member.
    SymbolNotFound,
}

/// What [`Semantics::write_target`] answers for a write.
pub(crate) struct WriteTarget<'e> {
    /// Where the write lands.
    pub place: &'e Expr,
    /// Whether the write indexes on its way to `place`, as `p.x[i]` does. An
    /// index assignment calls `index_assign`, which reads the value it
    /// indexes; a field step only stores.
    pub indexes: bool,
}

/// Rewrites each type the TIR holds as [`TypeTable::close_type`] does.
struct EffectRowWriter<'t> {
    table: &'t mut TypeTable,
    rows: &'t EffectRows,
    written: IndexMap<TypeId, TypeId>,
}

impl TirMutVisitor for EffectRowWriter<'_> {
    fn visit_type_id(&mut self, type_id: &mut TypeId) {
        *type_id = *self
            .written
            .entry(*type_id)
            .or_insert_with(|| self.table.close_type(*type_id, self.rows));
    }
}

impl Semantics {
    /// The modules a check of the program judges.
    pub(crate) fn judged_modules(&self) -> impl Iterator<Item = (&ModuleSource, &Module)> {
        judged_modules(&self.modules, &self.snapshot_modules)
    }

    /// Keep what [`check_bodies`] found of a snapshot's modules, for the
    /// compiles it seeds.
    ///
    /// [`check_bodies`]: crate::body_checks::check_bodies
    pub(crate) fn record_checked(&mut self, found: Findings) {
        let mut reached = self.checked.reached.clone();
        reached.extend(found.reached);
        self.checked = Rc::new(CheckedBodies {
            rows: found.rows,
            reached,
        });
    }

    /// Write the row the effect check solved each effect variable to into every
    /// type the TIR holds, so no TIR type names a variable from here on.
    pub fn write_back_effect_rows(&mut self, solved: &EffectRows) {
        let Some(state) = &self.state else {
            return;
        };
        {
            let table = state.tysys.type_table.borrow();
            for var in table.effect_row_closings().keys() {
                let early = &table.early_effect_rows()[var];
                let late = solved.get(var).map(Vec::as_slice).unwrap_or_default();
                assert!(
                    early.len() == late.len() && early.iter().all(|e| late.contains(e)),
                    "a closed row {var:?} keeps the solution it was read at"
                );
            }
        }
        let rows = state.tysys.type_table.borrow().solved_effect_rows(solved);
        let mut table = state.tysys.type_table.borrow_mut();
        table.close_effect_rows();
        let mut writer = EffectRowWriter {
            table: &mut table,
            rows: &rows,
            written: IndexMap::default(),
        };
        for module in self.tir_modules.values_mut() {
            for func in &module.functions {
                writer.walk_function(&mut func.borrow_mut());
            }
            for global in &mut module.globals {
                writer.walk_global(global);
            }
        }
    }

    /// Power-assert capture plans across every module that annotate reached,
    /// for `wado dump --assert-plan`. `None` before annotate has run.
    pub fn assert_plan_text(&self) -> Option<String> {
        let state = self.state.as_ref()?;
        let mut out = String::new();
        for (module_source, module_sem) in &state.module_semantics {
            let plans = render_plans(module_sem);
            if plans.is_empty() {
                continue;
            }
            out.push_str(&format!("// --- Module: {module_source} ---\n"));
            out.push_str(&plans);
        }
        Some(out)
    }

    /// The entry module's coverage plan, for `wado dump --coverage-plan`.
    /// `None` before annotate has run.
    pub fn coverage_plan_text(&self) -> Option<String> {
        let state = self.state.as_ref()?;
        let module = self.modules.get(&self.entry_module_source)?;
        let planned = plan_module(
            &self.entry_module_source,
            module,
            &rt_unreachable_calls(state),
        );
        Some(render_plan(&planned.plan))
    }

    /// Each region the profile marked, as `module:line:column kind mark`.
    #[must_use]
    pub fn marked_regions(&self) -> &[String] {
        self.marks.as_ref().map_or(&[], MarkMap::marked)
    }

    /// True when every analysis phase ran to completion without bailing.
    ///
    /// Batch compilation should treat `false` here as a hard error
    /// (downstream phases assume populated `state` / `tir_modules`). LSP
    /// queries ignore this flag — they answer whatever partial state allows.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.is_complete
    }

    /// The compiler-owned WIT emit contract, if set by the CLI.
    #[must_use]
    pub fn wit_contract(&self) -> Option<&WitContract> {
        self.wit_contract.as_ref()
    }

    /// Set the WIT emit contract (target world + default interface).
    pub fn set_wit_contract(&mut self, c: WitContract) {
        self.wit_contract = Some(c);
    }

    /// A borrowed [`crate::wit_emit::WitEmitInput`] view over the WIT-relevant
    /// subset.
    #[must_use]
    pub fn wit_emit_input(&self) -> WitEmitInput<'_> {
        WitEmitInput {
            is_complete: self.is_complete,
            tir_modules: &self.tir_modules,
            types: &self.types,
            cm_interface_registry: self.cm_interface_registry(),
            world_registry: self.world_registry(),
            wit_contract: self.wit_contract.as_ref(),
            export_mappings: &self.export_mappings,
            published_names: &self.published_names,
        }
    }

    /// The name each type the entry's `export use` adopts is published under.
    #[must_use]
    pub fn published_names(&self) -> &IndexMap<DefId, String> {
        &self.published_names
    }

    /// A cloned handle to the CM interface registry `Arc` (`None` before it is
    /// built), for taking a [`crate::wit_emit::WitEmitSnapshot`].
    #[must_use]
    pub fn cm_interface_registry_arc(&self) -> Option<std::sync::Arc<CmInterfaceRegistry>> {
        self.state
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.tysys.cm_interface_registry))
    }

    /// A cloned handle to the world registry `Arc`, paired with
    /// [`Self::cm_interface_registry_arc`].
    #[must_use]
    pub fn world_registry_arc(&self) -> Option<std::sync::Arc<WorldRegistry>> {
        self.state
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.world_registry))
    }

    /// Component Model world registry produced during annotate: every `world`
    /// declaration the frontend saw, stdlib and user-declared alike, keyed by
    /// fully-qualified name. Consumed by the WIT producer and by world-shape
    /// decisions in codegen / DCE. `None` when no elaborator state was built —
    /// an LSP query proceeds without world data, batch compilation does not.
    #[must_use]
    pub fn world_registry(&self) -> Option<&WorldRegistry> {
        self.state.as_ref().map(|s| &*s.world_registry)
    }

    /// Name resolution: which declaration a spelling in a module reaches.
    #[must_use]
    pub(crate) fn resolutions(&self) -> Option<&Resolutions> {
        self.state.as_ref().map(|s| &*s.tysys.resolutions)
    }

    /// The resolved `#[cm(…)]` / `#[cm_import(…)]` view of every CM interface
    /// the frontend saw. `None` under the same conditions as [`Self::world_registry`].
    #[must_use]
    pub fn cm_interface_registry(&self) -> Option<&CmInterfaceRegistry> {
        self.state.as_ref().map(|s| &*s.tysys.cm_interface_registry)
    }

    /// Construct an empty [`Semantics`] holding only the bookkeeping that
    /// always exists (entry module source, interner) plus per-module
    /// [`AstIndex`] entries for whatever modules the loader returned. Every
    /// downstream field is empty and [`Self::is_complete`] returns `false`.
    ///
    /// Used as the partial-result return value when an analysis phase bails
    /// in [`semantics_of`].
    fn partial(
        entry_module_source: ModuleSource,
        modules: IndexMap<ModuleSource, Module>,
        ast_indices: IndexMap<ModuleSource, OnceCell<AstIndex>>,
        symbols: SymbolTable,
        interner: std::rc::Rc<std::cell::RefCell<ModuleSourceInterner>>,
        invocations: InvocationIndex,
    ) -> Self {
        let space_modules = ParseModules::of(&modules);
        Self {
            entry_module_source,
            modules,
            symbols,
            types: TypeTable::new(),
            interner,
            invocations,
            ast_indices,
            state: None,
            space_modules,
            fact_homes: FactHomes::default(),
            tir_modules: IndexMap::default(),
            unemitted: IndexMap::default(),
            liveness: Liveness::default(),
            is_complete: false,
            wit_contract: None,
            export_mappings: ExportMappings::default(),
            published_names: IndexMap::default(),
            coverage: None,
            marks: None,
            snapshot_modules: IndexSet::default(),
            checked: Rc::default(),
        }
    }

    /// Innermost AST node containing the given `(line, column)` in `module`.
    ///
    /// Returns `None` if the module is unknown or no node covers the position.
    /// Answered from the per-module [`AstIndex`]; no AST traversal happens at
    /// query time once the module's index is built.
    #[must_use]
    pub fn ast_id_at(&self, module: &ModuleSource, line: usize, column: usize) -> Option<AstId> {
        self.ast_index(module)?.ast_id_at(line, column)
    }

    fn ast_index(&self, module: &ModuleSource) -> Option<&AstIndex> {
        let cell = self.ast_indices.get(module)?;
        Some(cell.get_or_init(|| AstIndex::build(&self.modules[module])))
    }

    /// The `fact` recorded for `id`, read from the module [`Self::fact_home`]
    /// routes it to. `None` when no walk recorded one; the first walk's where
    /// several did ([`Self::facts_at`]).
    fn fact_at<V>(&self, fact: Fact<V>, id: AstId) -> Option<&V> {
        self.facts_at(fact, id).next()
    }

    /// The patterns naming one float a rounding step can miss, by the module
    /// that writes them, keyed by the span of the arm or statement holding
    /// them. A walk resolving another module's default argument, associated
    /// constant or trait default body notes it in its own facts, so every
    /// walk's notes are gathered and routed by the span's id space.
    pub(crate) fn inexact_float_patterns(
        &self,
    ) -> IndexMap<ModuleSource, IndexMap<Span, IndexSet<String>>> {
        let mut by_module: IndexMap<ModuleSource, IndexMap<Span, IndexSet<String>>> =
            IndexMap::default();
        for types in self.walks() {
            for (site, shown) in &types.inexact_float_patterns {
                let module = self
                    .space_modules
                    .module_of_space(site.space)
                    .expect("a pattern's span indexes a loaded parse")
                    .clone();
                by_module
                    .entry(module)
                    .or_default()
                    .entry(*site)
                    .or_default()
                    .extend(shown.iter().cloned());
            }
        }
        by_module
    }

    /// The destructuring assignments that keep their desugaring, keyed by the
    /// assignment's span, which names its module. Gathered from every walk, as
    /// [`Self::inexact_float_patterns`] are, so one that falls back in any walk
    /// of a default body is here, whichever module walked it.
    pub(crate) fn destructuring_fallbacks(&self) -> IndexMap<Span, &FallbackSite> {
        self.walks()
            .flat_map(|types| &types.destructuring_fallbacks)
            .map(|(site, fallback)| (*site, fallback))
            .collect()
    }

    /// The facts of every body walk: each module's own, and each trait default
    /// body's, which a walk resolves in the module that takes it.
    fn walks(&self) -> impl Iterator<Item = &TypeAnnotations> {
        self.state.iter().flat_map(|state| {
            state.module_semantics.values().flat_map(|sem| {
                std::iter::once(&sem.types)
                    .chain(sem.default_method_facts.values().map(|facts| &facts.types))
            })
        })
    }

    /// The position in [`AnnotateState::module_semantics`] of the module that
    /// answers for `fact` at `id`: the last that holds one. Several walks can
    /// hold one kind for one node — a callee's parameter default is typed once
    /// per call site — and one node's kinds need not come from one walk.
    fn fact_home<V>(&self, fact: Fact<V>, id: AstId) -> Option<(u32, &ModuleSemantics)> {
        let module_semantics = &self.state.as_ref()?.module_semantics;
        let parser = parsed_by(module_semantics, &self.space_modules, id.space());
        let mut homes = (self.fact_homes).latest_first(id, parser, module_semantics);
        homes.find_map(|home| {
            let (_source, sem) = module_semantics.get_index(home as usize)?;
            fact.all(sem, id).next().is_some().then_some((home, &**sem))
        })
    }

    /// Every value recorded for `fact` at `id`, from the module
    /// [`Self::fact_home`] routes it to: one for a binding, and for a body fact
    /// one per walk that reached the node — the module's own, then each
    /// element's of a tuple `for-of` whose unrolled body holds the node.
    fn facts_at<V>(&self, fact: Fact<V>, id: AstId) -> impl Iterator<Item = &V> {
        self.fact_home(fact, id)
            .into_iter()
            .flat_map(move |(_home, sem)| fact.all(sem, id))
    }

    /// Every entry [`Self::fact_at`] would answer with — iteration through the
    /// same routing, so a shadowed entry no query returns is left out, and a
    /// node several walks reached appears once, with the first walk's value.
    fn iter_live<V>(&self, fact: Fact<V>) -> impl Iterator<Item = (AstId, &V)> {
        self.iter_live_at(fact, |_| true, |_| true)
    }

    /// [`Self::iter_live`] over the nodes `at` holds of, recorded by the
    /// modules `by` holds of: both are asked before the routing, which costs
    /// more.
    fn iter_live_at<V>(
        &self,
        fact: Fact<V>,
        by: impl Fn(&ModuleSource) -> bool,
        at: impl Fn(AstId) -> bool,
    ) -> impl Iterator<Item = (AstId, &V)> {
        let at = Rc::new(at);
        let mut seen: IndexSet<AstId> = IndexSet::default();
        self.state
            .as_ref()
            .into_iter()
            .flat_map(|state| state.module_semantics.iter().enumerate())
            .filter(move |(_, (source, _))| by(source))
            .flat_map(move |(home, (_, sem))| {
                let home = position(home);
                let at = Rc::clone(&at);
                fact.entries(sem).filter(move |(id, _)| {
                    at(*id) && self.fact_home(fact, *id).map(|(home, _)| home) == Some(home)
                })
            })
            .filter(move |(id, _)| seen.insert(*id))
    }

    /// Symbol for the given key, or `None` if the key does not refer to a
    /// declared symbol. Falls back to the synthetic local table when the key
    /// names a `let` / parameter binding rather than an item.
    #[must_use]
    pub fn symbol_at(&self, id: AstId) -> Option<&Symbol> {
        self.symbols
            .get(&id)
            .or_else(|| self.fact_at(ModuleSemantics::LOCAL_SYMBOLS, id))
    }

    /// Resolve a use-site `AstId`, an
    /// [`IdentExpr::name_id`](crate::ast::IdentExpr::name_id) for a path, to the
    /// `AstId` of its defining binding. Returns `None` if the key does
    /// not appear in the reference map — in which case the caller should
    /// fall back to name-based lookup via the symbol table.
    #[must_use]
    pub fn referenced_symbol(&self, id: AstId) -> Option<AstId> {
        self.fact_at(ModuleSemantics::REFERENCES, id).copied()
    }

    /// The symbol a use site at `id` resolves to.
    #[must_use]
    pub(crate) fn referenced_symbol_at(&self, id: AstId) -> Option<&Symbol> {
        self.referenced_symbol(id)
            .and_then(|def| self.symbol_at(def))
    }

    /// Iterate every declared symbol with its canonical key, across all
    /// modules. Includes both item-level symbols and the synthetic local
    /// table (`let` / parameter bindings), mirroring [`Self::symbol_at`].
    /// Callers that want a single module filter on `key.module`. Used by
    /// semantic-token highlighting to classify declaration sites in one pass
    /// instead of a positional lookup per token.
    pub fn iter_symbols(&self) -> impl Iterator<Item = (AstId, &Symbol)> {
        self.symbols
            .iter()
            .map(|(id, s)| (*id, s))
            .chain(self.iter_live(ModuleSemantics::LOCAL_SYMBOLS))
    }

    /// Iterate every recorded use-site `(use_key, def_key)` edge.
    ///
    /// Each `use_key` is the node spelling the name, for a path its
    /// [`IdentExpr::name_id`](crate::ast::IdentExpr::name_id); `def_key` is the
    /// binding's defining [`AstId`]. Use sites of locals, parameters,
    /// item-level definitions (functions, types, globals) and imported items
    /// are all recorded here.
    pub fn iter_references(&self) -> impl Iterator<Item = (AstId, AstId)> {
        self.iter_live(ModuleSemantics::REFERENCES)
            .map(|(use_id, def_id)| (use_id, *def_id))
    }

    /// [`Self::iter_references`], of the use sites `modules` write.
    pub(crate) fn iter_references_in(
        &self,
        modules: &IndexSet<ModuleSource>,
    ) -> impl Iterator<Item = (AstId, AstId)> {
        // A snapshot was built before the program, so what it serves recorded
        // nothing of a module it does not.
        let any_served = modules.iter().any(|m| self.snapshot_modules.contains(m));
        let by = move |home: &ModuleSource| any_served || !self.snapshot_modules.contains(home);
        let written = |id| self.module_of_id(id).is_some_and(|m| modules.contains(m));
        self.iter_live_at(ModuleSemantics::REFERENCES, by, written)
            .map(|(use_id, def_id)| (use_id, *def_id))
    }

    /// Find every use-site `AstId` whose definition is `def_id`.
    ///
    /// Walks [`Self::iter_references`] and collects matches. The returned keys
    /// can be passed to [`Self::span_of_id`] for source ranges. The defining
    /// occurrence itself is **not** included — callers that want it should add
    /// it via [`Self::name_span_of`] / [`Self::span_of_id`].
    #[must_use]
    pub fn references_to(&self, def_id: AstId) -> Vec<AstId> {
        self.iter_references()
            .filter(|(_use_id, target)| *target == def_id)
            .map(|(use_id, _target)| use_id)
            .collect()
    }

    /// The node writing the name `site` spells, where a `use` gives that name:
    /// the alias in `use { a as b }`, the namespace in `use ns from "…"`.
    #[must_use]
    pub fn given_name(&self, site: AstId) -> Option<AstId> {
        self.resolutions()?.given_name(site)
    }

    /// Every site spelling the name a `use` gives at `name`, itself included.
    #[must_use]
    pub fn sites_of_given_name(&self, name: AstId) -> Vec<AstId> {
        self.resolutions()
            .into_iter()
            .flat_map(|resolutions| resolutions.sites_of_given_name(name))
            .collect()
    }

    /// The alias `module` exports `name` by, which some re-export writes;
    /// `None` for a name spelled as its declaration, or reaching none.
    #[must_use]
    pub fn exported_given_name(&self, module: &ModuleSource, name: &str) -> Option<AstId> {
        self.symbols.export_alias(module, name)
    }

    /// Resolved type for the declaring symbol at `key`, if `key` refers to a
    /// type-declaring AST node (struct, enum, variant, flags, newtype,
    /// resource).
    #[must_use]
    pub fn type_at(&self, id: AstId) -> Option<&ResolvedType> {
        let type_id = self.types.type_of_symbol(&id)?;
        Some(self.types.get(type_id))
    }

    /// Renderable name of the inferred type for a local binding (a let
    /// pattern's `AstId`, a function/closure parameter's `AstId`, or a
    /// `for x of …` element binding's `AstId`). Suitable for inlay-hint
    /// display.
    ///
    /// Returns `None` when `key` does not name a local binding (e.g. it
    /// refers to an item), or when the elaborator bailed before reaching
    /// the binding's body.
    #[must_use]
    pub fn local_type_name(&self, id: AstId) -> Option<String> {
        Some(self.types.name(self.local_type(id)?))
    }

    /// Inferred [`TypeId`] for the local binding at `id` (a `let` pattern, a
    /// function / closure parameter, a `for x of …` element), as the body walk
    /// recorded it. `None` for anything that is not a local binding the walk
    /// reached.
    #[must_use]
    pub fn local_type(&self, id: AstId) -> Option<TypeId> {
        self.fact_at(ModuleSemantics::LOCAL_TYPES, id).copied()
    }

    /// Resolved [`TypeId`] for the expression at `key`, recorded by the
    /// elaborator's body walk. Covers every visited [`AstId`] inside a
    /// function body (including operands of binary ops, call arguments,
    /// and trailing block values). Returns `None` when the key does not
    /// name an expression that the elaborator reached — typically an item
    /// id or a body the elaborator bailed on.
    #[must_use]
    pub fn expression_type(&self, id: AstId) -> Option<TypeId> {
        self.fact_at(ModuleSemantics::EXPRESSION_TYPES, id).copied()
    }

    /// [`Self::expression_type`] from every walk that reached the expression:
    /// a tuple `for-of`'s body is walked once per element.
    pub fn expression_types(&self, id: AstId) -> impl Iterator<Item = TypeId> + '_ {
        self.facts_at(ModuleSemantics::EXPRESSION_TYPES, id)
            .copied()
    }

    /// [`Self::local_type`] from every walk that reached the binding.
    pub fn local_types(&self, id: AstId) -> impl Iterator<Item = TypeId> + '_ {
        self.facts_at(ModuleSemantics::LOCAL_TYPES, id).copied()
    }

    /// Iterate every expression the body walk typed, as `(AstId, TypeId)`.
    /// Pair with [`Self::module_of_id`] to filter by module.
    pub fn iter_expression_types(&self) -> impl Iterator<Item = (AstId, TypeId)> + '_ {
        self.iter_live(ModuleSemantics::EXPRESSION_TYPES)
            .map(|(id, ty)| (id, *ty))
    }

    /// Method-dispatch decision recorded for the `MethodCallExpr` at
    /// `key`, if any. Synthetic calls (for-of's `.into_iter()` /
    /// `.next()`) and the short-circuiting paths inside
    /// `resolve_method_call_with` (tuple `.len()` / `.zip()`,
    /// static-method-as-instance error) leave no entry. See
    /// [`crate::elaborator::sem::types::MethodDispatch`] for the data
    /// shape.
    #[must_use]
    pub(crate) fn method_dispatch_at(&self, id: AstId) -> Option<&MethodDispatch> {
        self.method_dispatches_at(id).next()
    }

    /// Every dispatch recorded for the method call at `id`: one, or one per
    /// element for a call in the body a tuple `for-of` unrolls, where each
    /// element's receiver may select a different method. A check that must
    /// hold for the call reads them all; [`Self::method_dispatch_at`] answers
    /// the first.
    pub(crate) fn method_dispatches_at(&self, id: AstId) -> impl Iterator<Item = &MethodDispatch> {
        self.facts_at(ModuleSemantics::METHOD_DISPATCH, id)
    }

    /// The parameter types the callee of the call at `id` takes, one list per
    /// walk that resolved it, with this call's type arguments substituted.
    /// A list may lead with the receiver where the call spells it as an
    /// argument, so a reader pairs it with the arguments only where the
    /// lengths agree.
    pub(crate) fn callee_param_types_at(&self, id: AstId) -> impl Iterator<Item = &[TypeId]> {
        let methods = self
            .method_dispatches_at(id)
            .map(|dispatch| dispatch.param_types.as_slice());
        let statics = self
            .facts_at(ModuleSemantics::STATIC_METHOD_DISPATCH, id)
            .map(|dispatch| dispatch.param_types.as_slice());
        let calls = self
            .facts_at(ModuleSemantics::CALL_PARAM_TYPES, id)
            .map(Vec::as_slice);
        methods.chain(statics).chain(calls)
    }

    /// Stable public view onto the recorded method-dispatch decision:
    /// `(resolved_function_name, defining_module, self_kind_str)`, or `None` for
    /// a synthetic or short-circuited call path. In-crate consumers read the
    /// full `crate::elaborator::sem::types::MethodDispatch` instead.
    #[must_use]
    pub fn method_dispatch_view(&self, id: AstId) -> Option<(String, ModuleSource, String)> {
        let dispatch = self.method_dispatch_at(id)?;
        let self_kind = match dispatch.self_kind {
            SelfKind::None => "none",
            SelfKind::Value => "value",
            SelfKind::Ref => "ref",
            SelfKind::MutRef => "mut_ref",
        };
        Some((
            dispatch.function_ref.name.clone(),
            dispatch.function_ref.module_source.clone(),
            self_kind.to_string(),
        ))
    }

    /// [`source_place::names_storage`], over the types every walk recorded.
    pub(crate) fn names_storage(&self, expr: &Expr) -> bool {
        source_place::names_storage(
            expr,
            |base| self.names_elsewhere(base),
            |root| self.lends(root).is_some(),
        )
    }

    /// Whether the value of `expr` is a reference or a cell.
    fn names_elsewhere(&self, expr: &Expr) -> bool {
        self.expr_types(expr)
            .into_iter()
            .any(|ty| self.types.names_elsewhere(ty))
    }

    /// How `expr` lends the place it names.
    pub(crate) fn lends(&self, expr: &Expr) -> Option<RefKind> {
        self.state.as_ref()?.tysys.lends(
            expr,
            |id| self.fact_at(ModuleSemantics::LENT_NAMES, id).copied(),
            |id| self.method_dispatch_at(id)?.method_def,
            |id| {
                self.fact_at(ModuleSemantics::STATIC_METHOD_DISPATCH, id)?
                    .method_def
            },
        )
    }

    /// [`TypeAnnotations::loops_over_walk`], of the module that holds `id`.
    pub(crate) fn loops_over_walk(&self, id: AstId) -> bool {
        self.fact_home(ModuleSemantics::DESUGARS, id)
            .is_some_and(|(_home, sem)| sem.types.loops_over_walk(id))
    }

    /// Whether a value of `type_id` is move-only in a body whose `affine` type
    /// parameters are `affine_params`.
    pub(crate) fn is_affine(&self, type_id: TypeId, affine_params: &[TypeId]) -> bool {
        self.state
            .as_ref()
            .expect("the move check runs on annotated semantics")
            .tysys
            .is_affine(type_id, affine_params)
    }

    /// The `affine` binders the body, or the defaults, of the declaration at
    /// `decl` see. `None` for one no walk reached, as in the partial semantics
    /// the language service reads after an analysis phase bailed.
    pub(crate) fn affine_params(&self, decl: AstId) -> Option<&[TypeId]> {
        let module = self
            .module_of_id(decl)
            .expect("a declaration is in a module");
        self.state
            .as_ref()?
            .module_semantics
            .get(module)?
            .types
            .decl_affine_params
            .get(&decl)
            .map(Vec::as_slice)
    }

    /// The index of the first field or case of the struct or variant declared
    /// at `decl` that holds an affine value in every instantiation.
    pub(crate) fn first_affine_member(&self, decl: AstId) -> Option<usize> {
        let type_id = self.types.type_of_symbol(&decl)?;
        self.state
            .as_ref()
            .expect("the affine declaration check runs on annotated semantics")
            .tysys
            .first_affine_member(type_id)
    }

    /// Whether a value of `type_id` reaches a `&mut` a call handed it may write
    /// through. Without the annotate state nothing is known, so any may.
    pub(crate) fn reaches_mut_ref(&self, type_id: TypeId) -> bool {
        self.state
            .as_ref()
            .is_none_or(|state| state.tysys.reaches_mut_ref(type_id))
    }

    /// Whether a value `expr` evaluates to reaches a `&mut`
    /// ([`Self::reaches_mut_ref`]).
    pub(crate) fn expr_reaches_mut_ref(&self, expr: &Expr) -> bool {
        self.expr_types(expr)
            .into_iter()
            .any(|ty| self.reaches_mut_ref(ty))
    }

    /// Where a write to `place` lands once it has gone down every field and
    /// index of a value it holds: `p` of `p.x[i]` where neither `p` nor `p.x`
    /// is a reference, `r.x` where `r` is one or a cell.
    pub(crate) fn write_target<'e>(&self, place: &'e Expr) -> WriteTarget<'e> {
        let mut indexes = false;
        let mut at = place;
        while let Some((step, base)) = source_place::step(at)
            && !self.names_elsewhere(base)
        {
            indexes |= step == Step::Index;
            at = base;
        }
        WriteTarget { place: at, indexes }
    }

    /// Whether a call of `func` takes its receiver `&mut`: the declaration
    /// its signature instantiates says so, or, with none, the receiver's own
    /// type, which reify gave the parameter's.
    pub(crate) fn takes_mut_receiver(&self, func: &FunctionRef, receiver: TypeId) -> bool {
        let tysys = &self
            .state
            .as_ref()
            .expect("the write check runs on annotated semantics")
            .tysys;
        match self.declared_callee(func) {
            Some(def) => tysys.takes_mut_receiver(def),
            None => self.types.ref_kind(receiver) == Some(RefKind::Mut),
        }
    }

    /// The struct `def` declares, or `None` where no loaded module's TIR does.
    pub(crate) fn declared_struct(&self, def: StructDef) -> Option<&TirStruct> {
        self.tir_modules
            .get(self.types.struct_head_module(def))?
            .struct_of(def)
    }

    /// Every function reify made of the module `source`, `module` in
    /// `tir_modules`, emitted or not.
    pub(crate) fn reified_functions<'s>(
        &'s self,
        source: &ModuleSource,
        module: &'s TirModule,
    ) -> impl Iterator<Item = &'s Rc<RefCell<TirFunction>>> {
        module
            .functions
            .iter()
            .chain(self.unemitted.get(source).into_iter().flatten())
    }

    /// The declaration whose signature a call of `func` instantiates: the one
    /// it selected, or, where it selected none (a dispatch through a bound,
    /// a method the compiler derives), the trait's own declaration of it.
    pub(crate) fn declared_callee(&self, func: &FunctionRef) -> Option<DefId> {
        if let Some(def) = func.template.as_ref().and_then(TemplateId::def) {
            return Some(def);
        }
        self.types.implemented_method(func.method_info.as_ref()?)
    }

    /// The function `call` runs, where it is one whatever the instance. A trait's
    /// own declaration is not: an impl may write another body. Nor is what an
    /// open instance of an impl reaches: a more specific impl may win.
    pub(crate) fn callee_body_at(&self, call: &Expr) -> Option<&ast::Function> {
        let method = |dispatched: Vec<(Option<DefId>, &FunctionRef)>| {
            let settled = |callee: &FunctionRef| {
                let args = callee.monomorph_info.iter().flat_map(|m| &m.impl_type_args);
                args.copied().all(|arg| self.types.is_concrete(arg))
            };
            let first = dispatched.first()?.0;
            let one = (dispatched.iter()).all(|&(def, callee)| def == first && settled(callee));
            let def = first.filter(|_| one)?;
            Some(self.state.as_ref()?.tysys.resolutions.defs().ast_id(def))
        };
        let declaration = match call {
            Expr::Call(call) => match &call.callee {
                Expr::Ident(ident) => self.referenced_symbol(ident.name_id()),
                _ => None,
            },
            Expr::MethodCall(call) => method(
                self.method_dispatches_at(call.id)
                    .map(|dispatch| (dispatch.method_def, &dispatch.function_ref))
                    .collect(),
            ),
            Expr::StaticMethodCall(call) => method(
                self.facts_at(ModuleSemantics::STATIC_METHOD_DISPATCH, call.id)
                    .map(|dispatch| (dispatch.method_def, &dispatch.function_ref))
                    .collect(),
            ),
            _ => None,
        }?;
        let (function, item) = self.function_and_item_at(declaration)?;
        item.as_trait().is_none().then_some(function)
    }

    /// Whether the method call at `id` takes its receiver as `&mut self`, in
    /// any of its recorded dispatches.
    pub(crate) fn method_call_takes_mut_receiver(&self, id: AstId) -> bool {
        self.method_dispatches_at(id)
            .any(|dispatch| dispatch.self_kind == SelfKind::MutRef)
    }

    /// Iterate every recorded method-dispatch decision keyed by the
    /// `MethodCallExpr`'s `(module, AstId)`. Pair with
    /// [`Self::method_dispatch_view`] for the stable public view onto
    /// each entry.
    pub fn iter_method_dispatch(&self) -> impl Iterator<Item = AstId> + '_ {
        self.iter_live(ModuleSemantics::METHOD_DISPATCH)
            .map(|(id, _)| id)
    }

    /// Stable public view onto the recorded coercion choice:
    /// `(coercion_kind_str, target_type_id)` for an expression the body walk
    /// adapted via `try_coerce`, `None` for one that already matched or was
    /// resolved without an expected type. The string is the
    /// `crate::elaborator::sem::types::CoercionKind` variant, snake-cased.
    #[must_use]
    pub fn coercion_view(&self, id: AstId) -> Option<(String, TypeId)> {
        let choice = self.fact_at(ModuleSemantics::COERCIONS, id)?;
        let kind = match choice.kind {
            CoercionKind::NumericLiteral => "numeric_literal",
            CoercionKind::NullToOption => "null_to_option",
            CoercionKind::LiteralNewtype => "literal_newtype",
            CoercionKind::BytesNewtype => "bytes_newtype",
            CoercionKind::ClosureToFnNewtype => "closure_to_fn_newtype",
            CoercionKind::CompositeNewtype => "composite_newtype",
            CoercionKind::TupleToSequence => "tuple_to_sequence",
            CoercionKind::StructToMap => "struct_to_map",
        };
        Some((kind.to_string(), choice.target_type))
    }

    /// Iterate every recorded coercion choice keyed by the source
    /// expression's `(module, AstId)`. Pair with [`Self::coercion_view`]
    /// for the stable public view onto each entry.
    pub fn iter_coercions(&self) -> impl Iterator<Item = AstId> + '_ {
        self.iter_live(ModuleSemantics::COERCIONS).map(|(id, _)| id)
    }

    /// WEP 2026-05-26: stable public view onto the recorded
    /// desugar tag at `key`.
    ///
    /// Returns the variant name (`lower_snake_case`) for a TIR-direct
    /// rewrite site (`assert`, `matches`, comparison chain, for-of,
    /// `while`, compound assignment) or `None` for nodes that did not
    /// take a desugar path. See
    /// `crate::elaborator::sem::types::DesugarKind` for the full
    /// variant set.
    #[must_use]
    pub fn desugar_view(&self, id: AstId) -> Option<String> {
        let kind = self.fact_at(ModuleSemantics::DESUGARS, id)?;
        let name = match kind {
            DesugarKind::Assert => "assert",
            DesugarKind::Matches => "matches",
            DesugarKind::ComparisonChain => "comparison_chain",
            DesugarKind::ForOfTuple => "for_of_tuple",
            DesugarKind::ForOfVariadic => "for_of_variadic",
            DesugarKind::ForOfIterator => "for_of_iterator",
            DesugarKind::ForOfNever => "for_of_never",
            DesugarKind::ForOfWalk => "for_of_walk",
            DesugarKind::CStyleFor => "c_style_for",
            DesugarKind::While => "while",
            DesugarKind::WhileLetChain => "while_let_chain",
            DesugarKind::IfLetChain => "if_let_chain",
            DesugarKind::CompoundAssign => "compound_assign",
            DesugarKind::DestructuringAssign => "destructuring_assign",
            DesugarKind::NewtypeFromCollapse => "newtype_from_collapse",
            DesugarKind::NewtypeFromUnwrap => "newtype_from_unwrap",
            DesugarKind::NewtypeFromWrap => "newtype_from_wrap",
        };
        Some(name.to_string())
    }

    /// Iterate every recorded desugar tag keyed by the enclosing AST
    /// node's `(module, AstId)`. Pair with [`Self::desugar_view`] for the
    /// stable public view onto each entry.
    pub fn iter_desugars(&self) -> impl Iterator<Item = AstId> + '_ {
        self.iter_live(ModuleSemantics::DESUGARS).map(|(id, _)| id)
    }

    /// URI (filename) of a module, when the module has one.
    ///
    /// Built-in and stdlib modules have no on-disk URI and return `None`.
    #[must_use]
    pub fn uri_of(&self, module: &ModuleSource) -> Option<String> {
        let uri = module.source_path();
        if uri.is_empty() { None } else { Some(uri) }
    }

    /// AST [`Function`](crate::ast::Function) node declaring `key` — free
    /// functions and `impl` / `trait` methods, which share that AST shape.
    /// `None` for interface and resource methods: they are `Function` nodes
    /// like any other, but the index deliberately skips them, so they are
    /// reached through the symbol table. O(1): the per-module [`AstIndex`]
    /// holds each function's address, so nothing scans the AST at query time.
    #[must_use]
    pub fn function_at(&self, id: AstId) -> Option<&ast::Function> {
        self.function_and_item_at(id).map(|(f, _)| f)
    }

    /// The function [`Semantics::function_at`] answers for `id`, with the
    /// `contract` clauses that bind it, written as source. A trait method's
    /// live in its trait's hidden holder, and bind every impl of it as well,
    /// read there under the impl's parameter names.
    #[must_use]
    pub fn function_with_contracts_at(&self, id: AstId) -> Option<(&ast::Function, Vec<String>)> {
        let (f, item) = self.function_and_item_at(id)?;
        let (declaring_trait, renames) = if let Item::Impl(b) = item {
            let implemented = self.implemented(b).and_then(Item::as_trait);
            let renames = implemented.map(|t| self.impl_param_renames(t, f));
            (implemented, renames.unwrap_or_default())
        } else {
            (item.as_trait(), IndexMap::default())
        };
        let contracts = f
            .binding_contracts(declaring_trait)
            .into_iter()
            .map(|clause| unparse_contract_clause_renamed(clause, &renames))
            .collect();
        Some((f, contracts))
    }

    /// The clauses [`Semantics::function_with_contracts_at`] answers for `m`,
    /// a method of an analyzed `impl` block.
    #[must_use]
    pub fn method_contracts(&self, m: &ast::Function) -> Vec<String> {
        self.function_with_contracts_at(m.id)
            .expect("an analyzed impl's method is a function")
            .1
    }

    /// Where `t`'s clauses on its method name a parameter that the impl
    /// method `f` names otherwise: each identifier resolving to that
    /// parameter, mapped to `f`'s name for it.
    fn impl_param_renames(&self, t: &ast::TraitDecl, f: &ast::Function) -> IndexMap<AstId, String> {
        let Some(holder) = t.contract_holder(&f.name) else {
            return IndexMap::default();
        };
        let renamed: IndexMap<AstId, &str> = holder
            .params
            .iter()
            .zip(&f.params)
            .filter(|(held, own)| held.name != own.name)
            .map(|(held, own)| (held.id, own.name.as_str()))
            .collect();
        if renamed.is_empty() {
            return IndexMap::default();
        }
        let mut collector = IdCollector::default();
        collector.visit_block(
            holder
                .body
                .as_ref()
                .expect("a holder's body is its clauses"),
        );
        collector
            .ids
            .into_iter()
            .filter_map(|id| {
                let param = self.referenced_symbol(id)?;
                Some((id, (*renamed.get(&param)?).to_owned()))
            })
            .collect()
    }

    /// The `impl` block of `module` spanning `impl_span`. A reader holding its
    /// own parse of the module's source names the block by its span, which
    /// every parse of that source agrees on.
    #[must_use]
    pub fn impl_block_at(&self, module: &ModuleSource, impl_span: Span) -> &ImplBlock {
        self.modules[module]
            .items
            .iter()
            .find_map(|item| {
                let Item::Impl(b) = item else {
                    return None;
                };
                (b.span.start == impl_span.start && b.span.end == impl_span.end).then_some(b)
            })
            .expect("every parse of a module's source spans its impl blocks alike")
    }

    /// The item declaring the trait or interface `b` implements; `None` for an
    /// inherent block.
    #[must_use]
    pub fn implemented(&self, b: &ImplBlock) -> Option<&Item> {
        self.declaration_of(b.trait_type.as_ref()?)
    }

    /// The bindings of the one variable `id` binds, in source order: an
    /// or-pattern binds it once per alternative, anything else once.
    #[must_use]
    pub fn alternatives_of(&self, id: AstId) -> Vec<AstId> {
        self.module_of_id(id)
            .and_then(|module| self.ast_index(module)?.alternatives_of(id))
            .map_or_else(|| vec![id], <[AstId]>::to_vec)
    }

    /// The declarations that must share the name of `id`. A trait or interface
    /// member goes with the member of that name in every loaded `impl` of it: a
    /// member of an `impl` of a trait reaches the trait's declaration and so
    /// every other `impl`. A variable goes with its
    /// [alternatives](Self::alternatives_of). Anything else is its own family.
    /// The trait's or interface's member comes first, where it is loaded.
    #[must_use]
    pub fn name_family(&self, id: AstId) -> Vec<AstId> {
        let Some((member, item)) = self.member_and_item_at(id) else {
            return self.alternatives_of(id);
        };
        let declaring = match item {
            Item::Impl(b) => match self.implemented(b) {
                Some(declaring) => declaring,
                None => return vec![id],
            },
            Item::Trait(_) | Item::Interface(_) => item,
            Item::Use(_)
            | Item::Function(_)
            | Item::Struct(_)
            | Item::Enum(_)
            | Item::Variant(_)
            | Item::Flags(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::Resource(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Error(_) => return vec![id],
        };
        let declaring_id = declaring.id();
        let mut family: Vec<AstId> = declared_as(declaring, member).into_iter().collect();
        for module in self.modules.values() {
            for item in &module.items {
                if let Item::Impl(b) = item
                    && self.implemented(b).is_some_and(|d| d.id() == declaring_id)
                    && let Some(declared) = declared_as(item, member)
                {
                    family.push(declared);
                }
            }
        }
        if !family.contains(&id) {
            family.push(id);
        }
        family
    }

    /// The member `id` declares, with the item holding it.
    fn member_and_item_at(&self, id: AstId) -> Option<(Member<'_>, &Item)> {
        let module = self.modules.get(self.module_of_id(id)?)?;
        module.items.iter().find_map(|item| {
            let (_, member) = members(item).find(|(declared, _)| *declared == id)?;
            Some((member, item))
        })
    }

    /// The item declaring the head of `ty`: `Option` for `Option<T>`.
    #[must_use]
    pub fn declaration_of(&self, ty: &ast::Type) -> Option<&Item> {
        let resolutions = self.resolutions()?;
        let id = resolutions.defs().ast_id(resolutions.head_decl(ty)?);
        let module = self.modules.get(self.module_of_id(id)?)?;
        module.items.iter().find(|item| item.id() == id)
    }

    /// The function [`Semantics::function_at`] answers, with the item holding it.
    fn function_and_item_at(&self, id: AstId) -> Option<(&ast::Function, &Item)> {
        let owning = self.module_of_id(id)?;
        let module = self.modules.get(owning)?;
        let location = self.ast_index(owning)?.function_location(id)?;
        let (item_idx, method_idx) = match location {
            FunctionLocation::Free { item_idx } => (item_idx, None),
            FunctionLocation::Method {
                item_idx,
                method_idx,
            } => (item_idx, Some(method_idx)),
        };
        let item = module.items.get(item_idx)?;
        let f = match (item, method_idx) {
            (Item::Function(f), None) => Some(f),
            (Item::Impl(b), Some(i)) => b.methods.get(i),
            (Item::Trait(t), Some(i)) => t.methods.get(i),
            _ => None,
        }?;
        Some((f, item))
    }

    /// Definition location of the symbol identified by `key`.
    ///
    /// Resolves the key to its [`Symbol`], then packages the declaring module,
    /// `AstId`, span, and URI into a [`Definition`]. Returns `None` if the
    /// key does not refer to a declared symbol.
    #[must_use]
    pub fn definition_of(&self, id: AstId) -> Option<Definition> {
        let sym = self.symbol_at(id)?;
        let module = sym.module_source().clone();
        Some(Definition {
            uri: self.uri_of(&module),
            module,
            ast_id: sym.defined_at,
            span: sym.span,
        })
    }

    /// Resolve a parsed [`SymbolNotation`](crate::symbol_notation::SymbolNotation)
    /// to a [`Definition`]. A free notation (`mod#name`) resolves a module-level
    /// symbol; a receiver notation (`mod#Type::m`) a method or associated
    /// constant. The module is resolved against the entry — relative paths
    /// anchor at its directory — and must already be loaded here.
    #[expect(
        clippy::disallowed_methods,
        reason = "a symbol notation is text a tool supplies, naming a module's member"
    )]
    pub fn resolve_symbol_notation(
        &self,
        notation: &SymbolNotation,
    ) -> Result<Definition, SymbolResolveError> {
        let Some(module) = self
            .resolve_notation_module(&notation.module)
            .filter(|module| self.modules.contains_key(module))
        else {
            return Err(SymbolResolveError::ModuleNotLoaded);
        };
        let Some(receiver) = &notation.receiver else {
            let symbol = self
                .symbols
                .lookup_in_module(&module, &notation.member)
                .ok_or(SymbolResolveError::SymbolNotFound)?;
            let def_module = symbol.module_source().clone();
            let ast_id = symbol.defined_at;
            return Ok(Definition {
                uri: self.uri_of(&def_module),
                module: def_module,
                ast_id,
                span: self.name_span_of(ast_id).or(symbol.span),
            });
        };
        self.resolve_member(&module, receiver, &notation.member)
    }

    /// Resolve `Type::member` / `Type.member` / `Type^Trait::member` against the
    /// `impl` blocks — and, for `Trait::member`, the `trait` declaration — in
    /// `module`. The receiver matches by base name only: `^Trait` disambiguates,
    /// but generic arguments are parsed and ignored, so with both
    /// `impl Foo<i32>` and `impl Foo<bool>` defining `member` the first wins.
    fn resolve_member(
        &self,
        module: &ModuleSource,
        receiver: &symbol_notation::Receiver,
        member: &str,
    ) -> Result<Definition, SymbolResolveError> {
        let ast = self
            .modules
            .get(module)
            .ok_or(SymbolResolveError::ModuleNotLoaded)?;
        let want_type = receiver.base_type_name();
        let want_trait = receiver.base_trait_name();

        for item in &ast.items {
            match item {
                Item::Impl(b) if receiver_matches_impl(b, want_type, want_trait) => {
                    if let Some(m) = b.methods.iter().find(|m| m.name == member) {
                        return Ok(self.member_definition(module, m.id, m.name_span));
                    }
                    if let Some(c) = b.constants.iter().find(|c| c.name == member) {
                        let span = self.name_span_of(c.id).unwrap_or(c.span);
                        return Ok(self.member_definition(module, c.id, span));
                    }
                }
                // `Trait::member` (no `^`) — a method declared on the trait itself.
                Item::Trait(t) if want_trait.is_none() && t.name == want_type => {
                    if let Some(m) = t.methods.iter().find(|m| m.name == member) {
                        return Ok(self.member_definition(module, m.id, m.name_span));
                    }
                }
                _ => {}
            }
        }
        Err(SymbolResolveError::SymbolNotFound)
    }

    /// Names of the members (methods + associated constants) reachable on
    /// `receiver`'s type in `module` — used to suggest targets when a
    /// `Type::member` notation does not resolve. With `public_only`, an
    /// inherent `impl`'s non-`pub` members are omitted (trait-`impl` members
    /// are always included, being the trait's public surface). Sorted and
    /// deduplicated.
    #[must_use]
    pub fn type_member_names(
        &self,
        module: &ModuleSource,
        receiver: &symbol_notation::Receiver,
        public_only: bool,
    ) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let Some(ast) = self.modules.get(module) else {
            return names;
        };
        let want_type = receiver.base_type_name();
        let want_trait = receiver.base_trait_name();
        for item in &ast.items {
            match item {
                Item::Impl(b) if receiver_matches_impl(b, want_type, want_trait) => {
                    let inherent = b.trait_type.is_none();
                    names.extend(
                        b.methods
                            .iter()
                            .filter(|m| member_visible(public_only, inherent, m.visibility))
                            .map(|m| m.name.clone()),
                    );
                    names.extend(
                        b.constants
                            .iter()
                            .filter(|c| member_visible(public_only, inherent, c.visibility))
                            .map(|c| c.name.clone()),
                    );
                }
                Item::Trait(t) if want_trait.is_none() && t.name == want_type => {
                    names.extend(
                        t.methods
                            .iter()
                            .filter(|m| !m.is_contract_holder())
                            .map(|m| m.name.clone()),
                    );
                }
                _ => {}
            }
        }
        names.sort();
        names.dedup();
        names
    }

    fn member_definition(&self, module: &ModuleSource, id: AstId, name_span: Span) -> Definition {
        Definition {
            uri: self.uri_of(module),
            module: module.clone(),
            ast_id: id,
            span: Some(name_span),
        }
    }

    /// Resolve the module half of a symbol notation to a [`ModuleSource`],
    /// anchored at the entry module (relative paths from its directory;
    /// `core:` / `wasi:` location-independent). `None` where the fold refuses
    /// the path.
    #[must_use]
    pub fn resolve_notation_module(&self, module_spec: &str) -> Option<ModuleSource> {
        self.resolve_module_from(&self.entry_module_source, module_spec)
    }

    /// The module `module_spec` names when a `use` in `from` without a
    /// generator imports it. `None` where the fold refuses the path.
    #[must_use]
    pub fn resolve_module_from(
        &self,
        from: &ModuleSource,
        module_spec: &str,
    ) -> Option<ModuleSource> {
        resolve_import_with_entry(
            &mut self.interner.borrow_mut(),
            from,
            module_spec,
            Some(&self.entry_module_source),
        )
        .ok()
    }

    /// The module `use_decl`, a `use` in `from`, imports, as the loader
    /// loaded it. `None` for a malformed asset path.
    #[must_use]
    pub fn resolve_use(&self, from: &ModuleSource, use_decl: &UseDecl) -> Option<ModuleSource> {
        resolve_use_decl_source(
            &mut self.interner.borrow_mut(),
            from,
            use_decl,
            Some(&self.entry_module_source),
            &self.invocations,
        )
    }

    /// Module-level symbol names declared in `module`, sorted and deduplicated.
    /// Used to suggest valid targets when a symbol notation does not resolve.
    /// With `public_only`, only `pub` items (plus `pub use` re-exports) are
    /// listed; otherwise every declared item is.
    #[must_use]
    pub fn module_symbol_names(&self, module: &ModuleSource, public_only: bool) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(ast) = self.modules.get(module) {
            for item in &ast.items {
                let (visibility, name) = match item {
                    Item::Function(d) => (d.visibility, &d.name),
                    Item::Struct(d) => (d.visibility, &d.name),
                    Item::Enum(d) => (d.visibility, &d.name),
                    Item::Variant(d) => (d.visibility, &d.name),
                    Item::Flags(d) => (d.visibility, &d.name),
                    Item::Newtype(d) => (d.visibility, &d.name),
                    Item::Trait(d) => (d.visibility, &d.name),
                    Item::Resource(d) => (d.visibility, &d.name),
                    Item::Global(d) => (d.visibility, &d.name),
                    Item::Interface(d) => (d.visibility, &d.name),
                    _ => continue,
                };
                if !public_only || visibility.is_public() {
                    names.push(name.clone());
                }
            }
        }
        // `pub use` re-exports are public names regardless of the filter.
        names.extend(self.symbols.reexport_names(module));
        names.sort();
        names.dedup();
        names
    }

    /// Module that owns the node `id`, resolved through the per-parse
    /// [`crate::ast::AstIdSpace`] each loaded module's ids live in. `None`
    /// for ids of unloaded/transient origin (e.g. `AstId::fresh`).
    #[must_use]
    pub fn module_of_id(&self, id: AstId) -> Option<&ModuleSource> {
        self.space_modules.module_of_space(id.space())
    }

    /// Span of the AST node identified by `key` — the source range of the
    /// node itself, not the module's name span. Useful for computing hover /
    /// highlight ranges from use sites. Answered from
    /// [`AstIndex::span_of`](crate::ast_index::AstIndex::span_of), which is
    /// total over every parser-allocated [`AstId`].
    #[must_use]
    pub fn span_of_id(&self, id: AstId) -> Option<Span> {
        self.ast_index(self.module_of_id(id)?)?.span_of(id)
    }

    /// Span of the defining identifier alone — what go-to-definition wants,
    /// where `Symbol::span` covers the whole `fn foo() { … }`. Read from the
    /// per-module [`AstIndex`], which holds one for
    /// every declaration node exposing a `name_span`. `None` for nodes without
    /// one: anonymous `impl` blocks, `Item::Resource`, tests.
    #[must_use]
    pub fn name_span_of(&self, id: AstId) -> Option<Span> {
        self.ast_index(self.module_of_id(id)?)?.name_span_of(id)
    }

    /// True iff `key` names an `IdentExpr` that appears as the direct
    /// LHS of `=` or a compound-assign in its declaring module. Used by
    /// document-highlight to classify a use-site as Read vs. Write without
    /// re-walking the body.
    #[must_use]
    pub fn is_write_target(&self, id: AstId) -> bool {
        self.module_of_id(id)
            .and_then(|m| self.ast_index(m))
            .is_some_and(|idx| idx.is_write_target(id))
    }

    /// Resolve a 1-based `(line, column)` position to a [`Cursor`] over
    /// `module`. Returns `None` when the module is unknown or no id-bearing
    /// AST node covers the position.
    ///
    /// The returned cursor is *positional* — it always carries the AST id
    /// at the cursor, even if that id is not on a name. Use
    /// [`Cursor::def_key`] to filter to "cursor lands on a recognised
    /// name".
    #[must_use]
    pub fn cursor_at(
        &self,
        module: &ModuleSource,
        line: usize,
        column: usize,
    ) -> Option<Cursor<'_>> {
        let ast_id = self.ast_id_at(module, line, column)?;
        Some(Cursor {
            sem: self,
            module: module.clone(),
            id: ast_id,
            on_name: self
                .name_span_of(ast_id)
                .is_some_and(|name| name.contains(line, column)),
        })
    }
}

impl ExprTypes for Semantics {
    fn is_never(&self, expr: &Expr) -> bool {
        self.fact_home(ModuleSemantics::EXPRESSION_TYPES, expr.id())
            .is_some_and(|(_home, sem)| sem.types.is_never(&self.types, expr.id()))
    }

    fn loops_over_walk(&self, for_of: &ForOfStmt) -> bool {
        Self::loops_over_walk(self, for_of.id)
    }

    fn walks_in_place(&self, for_of: &ForOfStmt) -> bool {
        self.fact_home(ModuleSemantics::FOR_OF_ITERATORS, for_of.id)
            .is_some_and(|(_home, sem)| sem.types.walks_in_place(for_of.id))
    }

    fn is_projection(&self, expr: &Expr) -> bool {
        !matches!(expr, Expr::Ident(_)) && self.lends(expr).is_some()
    }
}

/// A positional handle into [`Semantics`].
///
/// Captures the cursor's AST id and module so call sites can chain
/// `def_key()`, `def_symbol()`, `references_to_def()`, etc. instead of
/// threading the same `(sem, module, line, col)` tuple through every
/// query helper. Constructed via [`Semantics::cursor_at`].
pub struct Cursor<'a> {
    sem: &'a Semantics,
    module: ModuleSource,
    id: AstId,
    /// The position is on the declaration's own name, which names it even
    /// where no symbol-table entry does: a method, a field, an enum case.
    on_name: bool,
}

impl<'a> Cursor<'a> {
    /// Module the cursor is positioned in.
    #[must_use]
    pub fn module(&self) -> &ModuleSource {
        &self.module
    }

    /// `AstId` of the AST node at the cursor.
    #[must_use]
    pub fn key(&self) -> AstId {
        self.id
    }

    /// Source span of the AST node at the cursor, if available.
    #[must_use]
    pub fn span(&self) -> Option<Span> {
        self.sem.span_of_id(self.id)
    }

    /// `AstId` of the binding the cursor names, following the use→def edge
    /// when present. Returns `None` when the cursor does not land on a
    /// recognised name (e.g. on punctuation, on an expression body, on a
    /// numeric literal).
    #[must_use]
    pub fn def_key(&self) -> Option<AstId> {
        if let Some(def) = self.sem.referenced_symbol(self.id) {
            return Some(def);
        }
        if self.on_name || self.sem.symbol_at(self.id).is_some() {
            return Some(self.id);
        }
        None
    }

    /// Symbol named by the cursor, after chasing the use→def edge.
    #[must_use]
    pub fn def_symbol(&self) -> Option<&'a Symbol> {
        self.sem.symbol_at(self.def_key()?)
    }

    /// Identifier-only span of the binding the cursor names (the
    /// `name_span` of the declaration). Returns `None` if the cursor does
    /// not name a known binding or the binding has no narrow name span
    /// (e.g. anonymous `impl` blocks).
    #[must_use]
    pub fn def_name_span(&self) -> Option<Span> {
        self.sem.name_span_of(self.def_key()?)
    }

    /// Best span at the binding's declaration site, falling back from the
    /// narrow `name_span` to the symbol's declared span to the AST node's
    /// span. Returns `None` only when the cursor does not name a known
    /// binding.
    ///
    /// `goto-definition` and `find-references` use this to highlight
    /// declarations that lack a dedicated `name_span` field
    /// (`Item::Resource`, anonymous `impl` blocks, tests).
    #[must_use]
    pub fn def_span(&self) -> Option<Span> {
        let def = self.def_key()?;
        self.sem
            .name_span_of(def)
            .or_else(|| self.sem.symbol_at(def).and_then(|s| s.span))
            .or_else(|| self.sem.span_of_id(def))
    }

    /// True iff the cursor lands on an `IdentExpr` that appears as the
    /// direct LHS of `=` or a compound assignment. Mirrors
    /// [`Semantics::is_write_target`] for the cursor's own key.
    #[must_use]
    pub fn is_write_target(&self) -> bool {
        self.sem.is_write_target(self.id)
    }

    /// Every use-site `AstId` for the binding the cursor names.
    /// Returns an empty `Vec` when the cursor does not name a known binding.
    #[must_use]
    pub fn references_to_def(&self) -> Vec<AstId> {
        match self.def_key() {
            Some(def) => self.sem.references_to(def),
            None => Vec::new(),
        }
    }
}

/// Run the full frontend (parse → load → [`semantics_of`]) over `source` with no
/// kiln invocations and the default log level. Callers needing to inspect the
/// parsed entry between stages, or a custom log level, compose the three
/// primitives instead. Always returns a [`Semantics`]: on failure
/// [`Semantics::is_complete`] is `false` and the downstream fields are empty.
pub async fn semantics<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
) -> Semantics {
    semantics_for_world(source, host, entry, None, InvocationIndex::new()).await
}

/// [`semantics`] with the target world and kiln redirects threaded through, so a
/// re-analysis off the codegen path matches the main compile.
///
/// `target_world` drives the Kiln `Request<T>` adapter rewrite for the
/// `core:kiln/generator` world; `invocations` redirects `use … with { generator }`
/// clauses to their generated modules. A caller re-analyzing a kiln consumer must
/// pass the same values the compile used, or the load fails and analysis reports
/// incomplete.
pub async fn semantics_for_world<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
    target_world: Option<&str>,
    invocations: InvocationIndex,
) -> Semantics {
    let entry = entry.into();
    semantics_for_world_erased(
        source,
        &ErasedHost::new(host),
        entry.text(),
        target_world,
        invocations,
    )
    .await
}

fn semantics_for_world_erased<'a>(
    source: &'a str,
    host: &'a ErasedHost<'a>,
    filename: Option<&'a str>,
    target_world: Option<&'a str>,
    invocations: InvocationIndex,
) -> LocalBoxFuture<'a, Semantics> {
    Box::pin(semantics_for_world_body(
        source,
        host,
        filename,
        target_world,
        invocations,
    ))
}

async fn semantics_for_world_body(
    source: &str,
    host: &ErasedHost<'_>,
    filename: Option<&str>,
    target_world: Option<&str>,
    invocations: InvocationIndex,
) -> Semantics {
    let parsed = parse(source);
    // Surface every recovered lex/parse error, then analyze the partial AST
    // so queries still resolve in the regions outside the error. If load/bind
    // then fails on the partial AST, the result still collapses to
    // `Semantics::empty()` below — recovery helps only when binding succeeds,
    // which holds for the common cases (missing brace, garbage item) where
    // scopes stay separate.
    for d in parsed.diagnostics(filename) {
        host.emit_diagnostic(d);
    }
    match load_erased(parsed, filename, host, invocations, LogLevel::default()).await {
        Ok(mut loaded) => {
            inject_kiln_request_adapter(
                target_world,
                &loaded.entry_module_source,
                &mut loaded.modules,
                &mut loaded.cm_source_interfaces,
                host,
            );
            semantics_of_erased(loaded, host, LogLevel::default())
        }
        Err(e) => {
            let logger = Logger::new(host, LogLevel::default());
            match filename {
                Some(f) => {
                    let _ = logger.error_at(f, e);
                }
                None => {
                    let _ = logger.error(e);
                }
            }
            Semantics::empty()
        }
    }
}

impl Semantics {
    /// An empty [`Semantics`], for when an upstream phase fails outright and
    /// callers still want every query to return its natural empty answer.
    ///
    /// Caveat: `entry_module_source` is [`ModuleSource::entry_point_uninitialized`],
    /// which compares equal to any other `EntryPoint` regardless of filename.
    /// Empty `modules` masks it today; do not populate partial state and rely on
    /// that equality meaning anything.
    #[must_use]
    pub fn empty() -> Self {
        let interner = std::rc::Rc::new(std::cell::RefCell::new(ModuleSourceInterner::new()));
        Semantics::partial(
            ModuleSource::entry_point_uninitialized(),
            IndexMap::default(),
            IndexMap::default(),
            SymbolTable::new(),
            interner,
            InvocationIndex::new(),
        )
    }
}

/// Stage 3 of the frontend: analyze + resolve over an already-loaded module set.
/// Pairs with [`crate::parse`] and [`crate::load`]; [`semantics`] wraps all
/// three. Always returns a [`Semantics`]: on bail the downstream fields are
/// empty and [`Semantics::is_complete`] is `false`.
pub fn semantics_of<H: CompilerHost>(
    loaded: loader::LoadResult,
    host: &H,
    log_level: LogLevel,
) -> Semantics {
    semantics_of_erased(loaded, &ErasedHost::new(host), log_level)
}

fn semantics_of_erased(
    mut loaded: loader::LoadResult,
    host: &ErasedHost<'_>,
    log_level: LogLevel,
) -> Semantics {
    let logger = Logger::new(host, log_level);
    let (directives, refused) = provider_directives(&mut loaded);
    let sem = semantics_with_logger(
        loaded,
        &logger,
        None,
        None,
        &LivenessScope::Compilation,
        None,
        &directives.into_iter().map(|d| d.fq).collect(),
    );
    // Reported last: a phase stops early on a logger that holds an error.
    for error in refused {
        let _ = logger.error(error);
    }
    sem
}

/// Which modules' walks recorded a fact at a node besides the module that
/// parsed it. Nearly every fact is at a node of the module that recorded it, so
/// only the rest are listed.
#[derive(Debug, Default)]
pub(crate) struct FactHomes {
    also: LayeredMap<AstId, Vec<ModuleSource>>,
}

/// The position of the module that parsed `space`, among those with facts.
fn parsed_by(
    module_semantics: &IndexMap<ModuleSource, Rc<ModuleSemantics>>,
    parses: &ParseModules,
    space: AstIdSpace,
) -> Option<u32> {
    let source = parses.module_of_space(space)?;
    module_semantics.get_index_of(source).map(position)
}

impl FactHomes {
    /// Those of the modules in `module_semantics` that are not `served`, over
    /// `beneath`, which holds the rest.
    fn build(
        beneath: Option<&Self>,
        module_semantics: &IndexMap<ModuleSource, Rc<ModuleSemantics>>,
        parses: &ParseModules,
        served: &IndexSet<ModuleSource>,
    ) -> Self {
        let mut also =
            beneath.map_or_else(LayeredMap::default, |homes| LayeredMap::over(&homes.also));
        for (home, sem) in module_semantics {
            if served.contains(home) {
                continue;
            }
            let mut last: Option<(AstIdSpace, bool)> = None;
            for id in sem.fact_sites() {
                let parsed_here = match last {
                    Some((space, here)) if space == id.space() => here,
                    _ => parses.module_of_space(id.space()) == Some(home),
                };
                last = Some((id.space(), parsed_here));
                if !parsed_here && also.own().get(&id).and_then(|homes| homes.last()) != Some(home)
                {
                    also.gather(id, home.clone());
                }
            }
        }
        Self { also }
    }

    /// The position of every module that may hold a fact at `id`, the latest
    /// first, given the one that parsed it.
    fn latest_first(
        &self,
        id: AstId,
        parsed_by: Option<u32>,
        module_semantics: &IndexMap<ModuleSource, Rc<ModuleSemantics>>,
    ) -> impl Iterator<Item = u32> {
        let also = self.also.gathered(&id).map(|home| {
            let at = module_semantics.get_index_of(home);
            position(at.expect("a module whose walk recorded a fact is loaded"))
        });
        let mut later: Vec<u32> = also.collect();
        later.sort_unstable_by(|a, b| b.cmp(a));
        let split = later.partition_point(|home| parsed_by.is_some_and(|by| *home > by));
        let earlier = later.split_off(split);
        later.into_iter().chain(parsed_by).chain(earlier)
    }
}

fn position(home: usize) -> u32 {
    u32::try_from(home).expect("module count fits in u32")
}

/// Logger-sharing variant. Internal: lets callers that already maintain a
/// `Logger` for the full compile pipeline nest analyze/resolve trace
/// spans under the same root. Reify instruments for `coverage` and marks
/// cold what `profile` never ran.
pub(crate) fn semantics_with_logger<H: CompilerHost>(
    mut load_result: loader::LoadResult,
    logger: &Logger<'_, H>,
    coverage: Option<CoverageScope>,
    profile: Option<Applied<'_>>,
    liveness_scope: &LivenessScope,
    dependencies: Option<Rc<Semantics>>,
    provided_import_fqs: &IndexSet<String>,
) -> Semantics {
    let stdlib = {
        let _span = logger.span("stdlib_snapshot");
        get_or_init_snapshot(coverage, profile)
    };
    if let Some(stdlib) = &stdlib {
        order_by_layer(&mut load_result, stdlib);
    }

    // Before any phase reports: a diagnostic's span names the file it indexes
    // by looking its parse up here.
    let space_modules = ParseModules::of(&load_result.modules);
    logger.register_parses(&space_modules);
    logger.register_asset_origins(std::mem::take(&mut load_result.asset_origins));

    // Wrap the loader's interner in `Rc<RefCell<>>` so analyze and the
    // per-module elaborators can each `borrow_mut()` it from `&self`
    // contexts. Single-threaded sharing matches the rest of the
    // compiler's `Rc<RefCell<TypeTable>>` plumbing.
    let interner = std::rc::Rc::new(std::cell::RefCell::new(load_result.interner));

    // Per-thread `Semantics` snapshot: `dependencies`, which continues the
    // stdlib's, or else the stdlib's.  When present,
    // `annotate_modules` seeds its `TypeTable` / decl maps / registries
    // from this snapshot and `build_tir_from_state` copies the
    // pre-lowered `TirModule`s it serves directly into its result, skipping
    // the work otherwise duplicated across a `wado test` run.  `None` when
    // called from inside the stdlib snapshot builder itself (re-entry
    // guard); a fresh full pipeline runs in that case.
    let snapshot = {
        let parsed_alike =
            |snap: &Rc<Semantics>| reparsed_snapshot_module(snap, &load_result.modules).is_none();
        let dependencies = dependencies.filter(parsed_alike);
        if dependencies.is_some() {
            compiler_trace!("dependency_snapshot", "seeds the compile");
        }
        dependencies.or_else(|| stdlib.filter(parsed_alike))
    };
    let snapshot_modules = snapshot
        .as_deref()
        .map(snapshot_sources)
        .unwrap_or_default();
    if let Some(snap) = &snapshot {
        // A pass below writes into the parse, and the snapshot holds the
        // modules it serves as written.
        for source in &snapshot_modules {
            let module = (load_result.modules.get_mut(source))
                .expect("a compile loads every module its snapshot serves");
            module.items = snap.modules[source].items.clone();
        }
    }

    let (symbols, analyze_ok) = {
        let _span = logger.span("analyze");
        let mut analyzer = Analyzer::new(logger)
            .with_invocations(load_result.invocations.clone())
            .with_interner(interner.clone());
        if let Some(snap) = &snapshot {
            analyzer = analyzer.over(&snap.symbols, snapshot_modules.clone());
        }
        // Bail is converted to `analyze_ok = false`; we still consume the
        // analyzer so partial symbol entries (whatever was recorded before
        // the bail) survive into the returned Semantics.
        let ok = analyzer
            .analyze_loaded_modules(
                &load_result.modules,
                &load_result.entry_module_source,
                load_result.implicit_modules.clone(),
            )
            .is_ok();
        (analyzer.into_symbols(), ok)
    };
    if analyze_ok {
        for (source, module) in &mut load_result.modules {
            if !snapshot_modules.contains(source) {
                module.items.spell_out_bare_packs();
            }
        }
        write_out_markers(
            snapshot.as_deref().and_then(Semantics::resolutions),
            &snapshot_modules,
            &mut load_result.modules,
            &symbols,
        );
    }

    // Set up once the AST is final, and before anything can bail, so cursor
    // positioning (`Semantics::ast_id_at`) works in partial mode, which the
    // LSP relies on for file-path jumps.
    let ast_indices: IndexMap<ModuleSource, OnceCell<AstIndex>> = load_result
        .modules
        .keys()
        .map(|source| (source.clone(), OnceCell::new()))
        .collect();

    if !analyze_ok {
        return Semantics::partial(
            load_result.entry_module_source,
            load_result.modules,
            ast_indices,
            symbols,
            interner,
            load_result.invocations,
        );
    }

    let included_files = std::rc::Rc::new(load_result.included_files);
    let state = {
        let _span = logger.span("elaborate/annotate");
        Elaborator::annotate_modules(
            &symbols,
            &load_result.modules,
            &load_result.entry_module_source,
            logger,
            included_files,
            load_result.invocations.clone(),
            interner.clone(),
            &load_result.cm_source_interfaces,
            snapshot.as_deref(),
        )
        .ok()
    };
    let Some(mut state) = state else {
        return Semantics::partial(
            load_result.entry_module_source,
            load_result.modules,
            ast_indices,
            symbols,
            interner,
            load_result.invocations,
        );
    };

    // Run the full body-level resolve pass, the single source of truth for
    // use→def edges: LSP and batch compilation both read what the elaborator
    // recorded, with no second lexical scan to drift out of sync. On Bail the
    // partial facts and TIR are still kept so cursor queries work against
    // whatever bodies were reached.
    let (tir_modules, unemitted, lower_ok) = {
        let _span = logger.span("elaborate/build_tir");
        let (tir_modules, unemitted, lowered) = Elaborator::build_tir_from_state(
            &mut state,
            &symbols,
            &load_result.modules,
            load_result.entry_module_source.clone(),
            logger,
            snapshot.as_deref(),
            coverage,
            profile,
            liveness_scope,
            provided_import_fqs,
        );
        (tir_modules, unemitted, lowered.is_ok())
    };
    // Take an immutable snapshot of the type table at the end of lowering.
    // LSP queries read this snapshot; any further lowering (none today) would
    // continue interning into the shared `Rc<RefCell<TypeTable>>` held by
    // `state.tysys.type_table`.
    let types = state.tysys.type_table.borrow().clone();

    let fact_homes = FactHomes::build(
        snapshot.as_deref().map(|snap| &snap.fact_homes),
        &state.module_semantics,
        &space_modules,
        &snapshot_modules,
    );

    // A recovered syntax error anywhere in the loaded set means the parse was
    // partial (covers block-internal errors that leave no `Item::Error` node),
    // so the result is never "complete" even if later phases ran clean.
    let no_syntax_errors = load_result.modules.values().all(|m| !m.has_syntax_errors());

    // Source-level liveness was computed inside `build_tir_from_state`
    // (between `annotate_bodies` and `reify`, so reify can gate on it). Move
    // it onto `Semantics` for the diagnostic emitter and LSP.
    let liveness = std::mem::take(&mut state.liveness);
    let coverage = state.coverage.take();
    let marks = state.marks.take();

    let cm_bound = lower_ok
        && register_user_cm_bindings(&mut state, &load_result.modules, &snapshot_modules, logger);

    if lower_ok && let LivenessScope::Package(package) = liveness_scope {
        check_member_worlds(
            package,
            &load_result.modules,
            &state.tysys.resolutions,
            logger,
        );
    }
    let export_mappings = if lower_ok {
        export_mappings_of(
            &load_result.modules,
            &load_result.entry_module_source,
            &state.tysys.resolutions,
        )
    } else {
        ExportMappings::default()
    };
    let published_names = state
        .tysys
        .resolutions
        .defs()
        .adopted_by(&load_result.entry_module_source)
        .into_iter()
        .map(|(def, name)| (def, name.to_string()))
        .collect();
    let checked = snapshot
        .as_deref()
        .map(|snap| Rc::clone(&snap.checked))
        .unwrap_or_default();
    Semantics {
        entry_module_source: load_result.entry_module_source,
        modules: load_result.modules,
        symbols,
        types,
        interner,
        invocations: load_result.invocations,
        ast_indices,
        state: Some(state),
        space_modules,
        fact_homes,
        tir_modules,
        unemitted,
        liveness,
        is_complete: cm_bound && no_syntax_errors,
        wit_contract: None,
        export_mappings,
        published_names,
        coverage,
        marks,
        snapshot_modules,
        checked,
    }
}

impl Semantics {
    /// What each `export(World::name)` in `module` names, in a program that
    /// lowered.
    pub(crate) fn export_mappings_in(&self, module: &ModuleSource) -> ExportMappings {
        let resolutions = self
            .resolutions()
            .expect("a program that lowered has its resolutions");
        export_mappings_of(&self.modules, module, resolutions)
    }
}

/// What each `export(World::name)` in `module` names, every target having
/// resolved to a world.
fn export_mappings_of(
    modules: &IndexMap<ModuleSource, Module>,
    module: &ModuleSource,
    resolutions: &Resolutions,
) -> ExportMappings {
    let defs = resolutions.defs();
    let mappings = modules[module]
        .functions()
        .flat_map(|func| {
            func.export_targets.iter().map(move |target| ExportMapping {
                world: world_named(target, modules, resolutions),
                export_name: target.name.name.clone(),
                function: defs.def_at(func.id),
                function_name: func.name.clone(),
                span: target.span,
            })
        })
        .collect();
    ExportMappings::new(mappings)
}

/// The [`world_key`] of the world `target` names, in a program that lowered.
fn world_named(
    target: &ExportTarget,
    modules: &IndexMap<ModuleSource, Module>,
    resolutions: &Resolutions,
) -> String {
    let defs = resolutions.defs();
    let world_def = resolutions
        .declared(target.world.id)
        .expect("lowering rejects an export target naming no world");
    let world_id = defs.ast_id(world_def);
    modules[defs.module(world_def)]
        .items
        .iter()
        .find_map(|item| {
            let Item::World(world) = item else {
                return None;
            };
            (world.id == world_id).then(|| world_key(world))
        })
        .expect("a world def is a world declaration in its module")
}

/// Hold each member of `package` to the worlds it is given: a member given
/// some names no other in `export(World::name)`, and one exporting a function
/// is given a world, names one, or is part of an entry's program.
fn check_member_worlds<H: CompilerHost>(
    package: &PackageScope,
    modules: &IndexMap<ModuleSource, Module>,
    resolutions: &Resolutions,
    logger: &Logger<'_, H>,
) {
    let error = |member: &ModuleSource, message: String, span: &Span| {
        let _ = logger.error(Diagnostic {
            severity: Severity::Error,
            code: Code::MemberWorld,
            message,
            span: Some(DiagnosticSpan::from_span(span, Some(&member.source_path()))),
        });
    };
    for member in &package.members {
        let module = &modules[member];
        if let Some(given) = package.given.get(member) {
            for target in module.functions().flat_map(|func| &func.export_targets) {
                let world = world_named(target, modules, resolutions);
                if !given.contains(&world) {
                    let given = given.join("`, `");
                    error(
                        member,
                        format!(
                            "`{}` names the world `{world}`, which the package does not \
                             give this module; it is given `{given}`",
                            target.world.name,
                        ),
                        &target.span,
                    );
                }
            }
        } else if !package.production.contains(member)
            && let Some(func) = module.functions().find(|func| func.is_export)
        {
            error(
                member,
                format!(
                    "`{}` is exported, but nothing gives this module a world: \
                     name it with `export(World::{})`, or map the module to a world \
                     in `wado.toml`",
                    func.name, func.name,
                ),
                &func.name_span,
            );
        }
    }
}

/// Register the CM bindings the program's own modules and its dependencies
/// declare into the analysis' registry, but for the `served` ones the layer
/// beneath holds. False once one is refused.
fn register_user_cm_bindings<H: CompilerHost>(
    state: &mut AnnotateState,
    modules: &IndexMap<ModuleSource, Module>,
    served: &IndexSet<ModuleSource>,
    logger: &Logger<'_, H>,
) -> bool {
    let bindings: Vec<(&ModuleSource, &Module)> = judged_modules(modules, served)
        .filter(|(source, module)| {
            !source.is_core()
                && !source.is_binding()
                && !source.is_wasm_asset()
                && declares_cm_binding(module)
        })
        .collect();
    if bindings.is_empty() {
        return true;
    }
    let refuse = |code: Code, message: String| {
        report_without_span(logger, code, message);
        false
    };
    let tysys = &mut state.tysys;
    let registry = Arc::make_mut(&mut tysys.cm_interface_registry);
    if let Err(error) = registry.register_user_cm_modules(&bindings, &tysys.resolutions) {
        return match error {
            UserCmError::Duplicate(msg) => refuse(Code::DuplicateDefinition, msg),
            UserCmError::UnboundType(msg) => refuse(Code::CmBoundaryType, msg),
        };
    }
    // Only once every module is registered: an `interface` naming a resource's
    // operations may sit in a module other than the one declaring it.
    bindings
        .iter()
        .try_for_each(|(_, module)| registry.validate_cm_function_names(module))
        .map_or_else(|msg| refuse(Code::UnknownType, msg), |()| true)
}

/// Where `item` declares `member`.
fn declared_as(item: &Item, member: Member<'_>) -> Option<AstId> {
    members(item)
        .find(|(_, declared)| *declared == member)
        .map(|(id, _)| id)
}

/// What an `impl` answers a trait's member by. A function and an associated
/// type of one name are two members.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Member<'a> {
    Function(&'a str),
    AssocType(&'a str),
}

/// The functions and associated types `item` declares.
fn members(item: &Item) -> impl Iterator<Item = (AstId, Member<'_>)> {
    let functions = match item.bodies() {
        ItemBodies::Functions(functions) => functions,
        ItemBodies::Test(_) | ItemBodies::Global(_) | ItemBodies::None => &[],
    };
    let declared = if let Item::Trait(t) = item {
        t.associated_types.as_slice()
    } else {
        &[]
    };
    let bound = if let Item::Impl(b) = item {
        b.associated_types.as_slice()
    } else {
        &[]
    };
    (functions.iter().map(|f| (f.id, Member::Function(&f.name))))
        .chain((declared.iter()).map(|t| (t.id, Member::AssocType(&t.name))))
        .chain((bound.iter()).map(|t| (t.id, Member::AssocType(&t.name))))
}

/// True when `b` is an `impl` on `want_type` and — if `want_trait` is set —
/// implements that trait. Both type names are compared by base name (generic
/// arguments are not matched; see `resolve_member`). Shared by member
/// resolution and the member-suggestion list so they never disagree.
fn receiver_matches_impl(b: &ImplBlock, want_type: &str, want_trait: Option<&str>) -> bool {
    if b.ty.head_base_name() != Some(want_type) {
        return false;
    }
    match want_trait {
        Some(wt) => b.trait_type.as_ref().and_then(|t| t.head_base_name()) == Some(wt),
        None => true,
    }
}

/// Whether a type member is shown in the public-API view. Inherent-`impl`
/// members need `pub`; trait-`impl` members are always shown (they are the
/// trait's public surface). Shared with `unparse::unparse_impl_block_signature`.
pub(crate) fn member_visible(public_only: bool, inherent: bool, visibility: Visibility) -> bool {
    !public_only || !inherent || visibility.is_public()
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;
    use crate::Lints;
    use crate::affine_move_check::check_affine_moves_semantic;
    use crate::body_checks::check_bodies;
    use crate::compiler_host::InMemoryCompilerHost;
    use crate::effect_check::check_semantics;
    use crate::hashmap;
    use crate::load;
    use crate::pgo;
    use crate::rarity::Mark;
    use crate::tir::{TirExpr, TirExprKind};
    use crate::tir_visitor::TirRefVisitor;

    /// The body walk's facts stay in the [`ModuleSemantics`] that recorded
    /// them, and `Semantics` reads through to it rather than holding a copy.
    #[test]
    fn body_facts_have_one_home() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "fn main() { let x = 1 + 2; let y = x + 3; }",
            &host,
            Some("entry.wado"),
        ));
        let entry = sem.entry_module_source.clone();
        let module_sem = &sem.state.as_ref().expect("annotate state").module_semantics[&entry];

        assert!(!module_sem.types.expression_types.is_empty());
        assert!(!module_sem.types.local_types.is_empty());
        assert!(!module_sem.bindings.references.is_empty());
        assert!(!module_sem.bindings.local_symbols.is_empty());

        let expr_id = *module_sem.types.expression_types.keys().next().unwrap();
        assert!(sem.expression_type(expr_id).is_some());
        let local_id = *module_sem.types.local_types.keys().next().unwrap();
        assert!(sem.local_type_name(local_id).is_some());
        let use_id = *module_sem.bindings.references.keys().next().unwrap();
        assert!(sem.referenced_symbol(use_id).is_some());
        let sym_id = *module_sem.bindings.local_symbols.keys().next().unwrap();
        assert!(sem.symbol_at(sym_id).is_some());

        // The same holds for a module served from the stdlib snapshot, which
        // carries its facts per module rather than re-splitting flat ones.
        let stdlib_facts = sem
            .state
            .as_ref()
            .expect("annotate state")
            .module_semantics
            .iter()
            .filter(|(source, _)| **source != entry)
            .any(|(_, sem)| {
                !sem.types.expression_types.is_empty() && !sem.bindings.references.is_empty()
            });
        assert!(stdlib_facts);
    }

    /// A trait's member, an interface's operation and an inherent method each
    /// gather what must share their name, from any member of the family.
    #[test]
    fn a_member_family_spans_the_trait_and_its_impls() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "trait T { fn go(&self) -> i32; }
             struct A {}
             struct B {}
             impl T for A { fn go(&self) -> i32 { return 1; } }
             impl T for B { fn go(&self) -> i32 { return 2; } }
             impl A { fn own(&self) -> i32 { return 3; } }
             interface Tick { fn tick() -> i32; }
             struct H {}
             impl Tick for H { fn tick(&mut self) -> i32 { resume 1 } }
             trait Both { type both; fn both(&self) -> i32; }
             impl Both for A { type both = i32; fn both(&self) -> i32 { return 1; } }",
            &host,
            Some("entry.wado"),
        ));
        let entry = &sem.modules[&sem.entry_module_source];
        let ids_of = |member: Member<'_>| -> Vec<AstId> {
            entry
                .items
                .iter()
                .filter_map(|item| declared_as(item, member))
                .collect()
        };
        let go = ids_of(Member::Function("go"));
        assert_eq!(go.len(), 3);
        for id in &go {
            assert_eq!(sem.name_family(*id), go);
        }
        let tick = ids_of(Member::Function("tick"));
        assert_eq!(tick.len(), 2);
        assert_eq!(sem.name_family(tick[1]), tick);
        let own = ids_of(Member::Function("own"));
        assert_eq!(sem.name_family(own[0]), own);
        for both in [Member::Function("both"), Member::AssocType("both")] {
            let ids = ids_of(both);
            assert_eq!(ids.len(), 2);
            assert_eq!(sem.name_family(ids[1]), ids);
        }
    }

    /// A stdlib module served from the snapshot reads the snapshot's facts in
    /// place rather than a copy made per compile.
    #[test]
    fn a_compile_shares_the_snapshot_facts() {
        let snap = get_or_init_snapshot(None, None).expect("not re-entering the builder");
        let snap_state = snap
            .state
            .as_ref()
            .expect("the stdlib snapshot is complete");
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics("fn main() {}", &host, Some("entry.wado")));
        let state = sem.state.as_ref().expect("annotate state");

        let prelude = state
            .module_semantics
            .keys()
            .find(|source| source.to_string() == "core:prelude")
            .expect("every compile loads the prelude");
        assert!(std::rc::Rc::ptr_eq(
            &state.module_semantics[prelude],
            &snap_state.module_semantics[prelude],
        ));
    }

    /// A query resolves a `use` naming a generator as the loader did, to the
    /// module the generator wrote and not to its input.
    #[test]
    fn a_query_resolves_a_clause_to_the_generated_module() {
        let host = InMemoryCompilerHost::with_files(&[(
            "/out/calc.wado",
            "#![generated(by = \"lib:gale\")]\npub struct Parser {}\n",
        )]);
        let mut invocations = InvocationIndex::new();
        invocations.insert("entry.wado", "./Calc.g4", "kiln:/out/calc.wado");
        let sem = block_on(semantics_for_world(
            "use calc from \"./Calc.g4\" with { generator: { module: \"lib:gale\" } };\n",
            &host,
            Some("entry.wado"),
            None,
            invocations,
        ));
        let entry = &sem.entry_module_source;
        let Item::Use(clause) = &sem.modules[entry].items[0] else {
            unreachable!("the entry's first item is its clause");
        };
        let resolved = sem.resolve_use(entry, clause).expect("not an asset");
        assert!(sem.modules.contains_key(&resolved), "{resolved}");
    }

    /// What `wado test --coverage --coverage-include=stdlib` analyzes `source` to.
    fn measuring_stdlib(source: &str) -> Semantics {
        analyzed(source, Some(STDLIB), None)
    }

    /// `source` analyzed as `entry.wado`, measuring `coverage` and applying
    /// `profile`.
    fn analyzed(
        source: &str,
        coverage: Option<CoverageScope>,
        profile: Option<&pgo::Profile>,
    ) -> Semantics {
        let host = InMemoryCompilerHost::new();
        let loaded = block_on(load(
            parse(source),
            Some("entry.wado"),
            &host,
            InvocationIndex::new(),
            LogLevel::default(),
        ))
        .expect("the entry loads");
        semantics_with_logger(
            loaded,
            &Logger::new(&host, LogLevel::default()),
            coverage,
            profile.map(|profile| profile.applied(pgo::Thresholds::default())),
            &LivenessScope::Compilation,
            None,
            &IndexSet::default(),
        )
    }

    const STDLIB: CoverageScope = CoverageScope {
        include_deps: false,
        stdlib: true,
    };

    /// A compile measuring the stdlib seeds from a snapshot whose stdlib took
    /// its probes when built, and numbers its regions as the snapshot did,
    /// whatever else it loads.
    #[test]
    fn a_stdlib_measuring_compile_seeds_from_the_probed_snapshot() {
        let snap = get_or_init_snapshot(Some(STDLIB), None).expect("not re-entering the builder");
        let seed = snap
            .coverage
            .as_ref()
            .expect("the snapshot measures the stdlib");
        let sem = measuring_stdlib(
            "use { to_string } from \"core:json\";\nfn main() { let _ = to_string(&1); }",
        );
        let state = sem.state.as_ref().expect("annotate state");
        let prelude = state
            .module_semantics
            .keys()
            .find(|source| source.to_string() == "core:prelude")
            .expect("every compile loads the prelude");
        assert!(std::rc::Rc::ptr_eq(
            &state.module_semantics[prelude],
            &snap.state.as_ref().expect("complete").module_semantics[prelude],
        ));

        let base_of = |map: &CoverageMap, name: &str| {
            map.modules
                .iter()
                .zip(&map.bases)
                .find_map(|(plan, &base)| (plan.name == name).then_some(base))
        };
        let map = sem.coverage.as_ref().expect("the compile measures");
        assert_eq!(base_of(map, "core:prelude"), base_of(seed, "core:prelude"));
        assert!(base_of(map, "core:json") >= Some(seed.end()));
        assert!(base_of(map, "./entry.wado") >= Some(seed.end()));
    }

    /// A stdlib trait's default body that reify replays in the entry module
    /// takes the stdlib's probes, as the stdlib's own instances do.
    #[test]
    fn a_replayed_stdlib_default_body_takes_its_probes() {
        struct Probes(Vec<u64>);
        impl TirRefVisitor for Probes {
            fn visit_expr(&mut self, expr: &TirExpr) {
                if let TirExprKind::Call { func, args, .. } = &expr.kind
                    && func.name == "coverage_probe"
                    && let [id] = args.split().1
                    && let TirExprKind::IntLiteral { value, .. } = id.expr.kind
                {
                    self.0.push(value);
                }
                self.walk_expr(expr);
            }
        }
        let seed_end = get_or_init_snapshot(Some(STDLIB), None)
            .expect("not re-entering the builder")
            .coverage
            .as_ref()
            .expect("the snapshot measures the stdlib")
            .end();
        let sem = measuring_stdlib(
            "struct Countdown { n: i32 }
             impl Iterator for Countdown {
                 type Item = i32;
                 fn next(&mut self) -> Option<i32> {
                     if self.n == 0 { return null; }
                     self.n -= 1;
                     return Option::Some(self.n);
                 }
             }
             export fn run() { let _ = Countdown { n: 3 }.count(); }",
        );
        let mut probes = Probes(Vec::new());
        for func in &sem.tir_modules[&sem.entry_module_source].functions {
            if let Some(body) = func.borrow().body.as_ref() {
                probes.visit_block(body);
            }
        }
        assert!(probes.0.iter().any(|&id| id < u64::from(seed_end)));
    }

    /// The rarity markers in `block`.
    struct MarkerCalls(Vec<String>);

    impl TirRefVisitor for MarkerCalls {
        fn visit_expr(&mut self, expr: &TirExpr) {
            if let TirExprKind::Call { func, .. } = &expr.kind
                && let Some(mark) = func.intrinsic().and_then(Mark::of_intrinsic)
            {
                self.0.push(mark.intrinsic().to_string());
            }
            self.walk_expr(expr);
        }
    }

    /// The rarity markers in each function of `modules`, by function name.
    fn markers<'m>(
        modules: impl IntoIterator<Item = &'m TirModule>,
    ) -> IndexMap<String, Vec<String>> {
        let mut out = IndexMap::default();
        for module in modules {
            for func in &module.functions {
                let func = func.borrow();
                let mut markers = MarkerCalls(Vec::new());
                if let Some(body) = func.body.as_ref() {
                    markers.visit_block(body);
                }
                out.insert(func.name.clone(), markers.0);
            }
        }
        out
    }

    /// A profile marks in reify each outermost region it recorded no run of
    /// in a function that ran. A function that never ran gets no marker.
    #[test]
    fn a_profile_marks_what_never_ran_cold() {
        let source = "fn ran(x: i32) -> i32 { if x > 0 { return 1; } return 0; }
             fn never(x: i32) -> i32 { if x > 0 { return 1; } return 0; }
             export fn run() { ran(1); never(1); }";
        let plain = analyzed(source, Some(CoverageScope::default()), None);
        let plan = &plain
            .coverage
            .as_ref()
            .expect("the compile measures")
            .modules[0];
        let hash = |name: &str| {
            plan.functions
                .iter()
                .find(|f| f.name == name)
                .expect("planned")
                .hash
        };
        // `ran`'s body and its `then` ran, its omitted `else` and the rest
        // never did.
        let profile = pgo::parse(&format!(
            "wado-pgo 3\nmodule entry.wado\nfn {:016x} ran\n0 1\n1 1\nfn {:016x} never\n",
            hash("ran"),
            hash("never")
        ))
        .expect("it parses");
        let sem = analyzed(source, None, Some(&profile));
        assert_eq!(
            sem.marked_regions(),
            [
                "./entry.wado:1:47 else unlikely cold",
                "./entry.wado:1:48 rest unlikely cold"
            ]
        );
        let markers = markers([&sem.tir_modules[&sem.entry_module_source]]);
        assert_eq!(markers["ran"], ["cold_path", "cold_path"]);
        assert_eq!(markers["never"], [] as [String; 0]);
        assert_eq!(markers["run"], [] as [String; 0]);
    }

    /// A hot loop inside an unlikely branch prices its calls plain, as the
    /// branch's marker has the inliner do where it stands.
    #[test]
    fn a_region_under_an_unlikely_one_is_not_hot() {
        let f = "fn f(x: i32, rare: bool) -> i32 { let mut a = 0; if rare { for let i of 0..<1000 { a = a + g(i); } } return a; }";
        let source = format!(
            "fn g(x: i32) -> i32 {{ return x + 1; }}\n{f}\nexport fn run() {{ f(1, false); }}"
        );
        let plain = analyzed(&source, Some(CoverageScope::default()), None);
        let plan = &plain
            .coverage
            .as_ref()
            .expect("the compile measures")
            .modules[0];
        let hash = |name: &str| {
            plan.functions
                .iter()
                .find(|f| f.name == name)
                .expect("planned")
                .hash
        };
        // `f` ran 1000 times, took `rare` once, and looped 1000 times there.
        let profile = pgo::parse(&format!(
            "wado-pgo 3\nmodule ./entry.wado\nfn {:016x} g\n0 1000\n\
             fn {:016x} f\n0 1000\n1 1\n2 1000\n3 999\n",
            hash("g"),
            hash("f")
        ))
        .expect("it parses");
        let sem = analyzed(&source, None, Some(&profile));
        let heat = sem.marks.as_ref().expect("a profile applies").heat_map();
        let space = sem.modules[&sem.entry_module_source].ast_id_space();
        let call = Span {
            line: 2,
            column: u32::try_from(f.find("g(i)").expect("the call") + 1).unwrap(),
            space,
            ..Span::default()
        };
        assert_eq!(heat.heat(call), pgo::Heat::Plain);
    }

    /// A profile marks a `?` with what it measured: unlikely against the
    /// branch's runs, cold where it never ran. A path that rare keeps the
    /// `?`'s guess beside that mark.
    #[test]
    fn a_profile_overrides_the_guess_of_a_try() {
        let source = "fn half(x: i32) -> Option<i32> { if x % 2 == 0 { return Option::Some(x / 2); } return null; }
             fn rarely(x: i32) -> Option<i32> { return Option::Some(half(x)? + 1); }
             fn often(x: i32) -> Option<i32> { return Option::Some(half(x)? + 2); }
             export fn run() { rarely(2); often(3); }";
        let plain = analyzed(source, Some(CoverageScope::default()), None);
        let plan = &plain
            .coverage
            .as_ref()
            .expect("the compile measures")
            .modules[0];
        let hash = |name: &str| {
            plan.functions
                .iter()
                .find(|f| f.name == name)
                .expect("planned")
                .hash
        };
        // Region 1 of each caller is its `?`'s failure path, which never ran
        // in `rarely` and took 0.1% of its runs in `often`.
        let profile = pgo::parse(&format!(
            "wado-pgo 3\nmodule ./entry.wado\n\
             fn {:016x} rarely\n0 1000000\n\
             fn {:016x} often\n0 1000000\n1 1000\n\
             fn {:016x} half\n0 2000000\n1 1999000\n2 1000\n3 1000\n\
             fn {:016x} run\n0 1\n",
            hash("rarely"),
            hash("often"),
            hash("half"),
            hash("run"),
        ))
        .expect("it parses");
        let sem = analyzed(source, None, Some(&profile));
        let markers = markers([&sem.tir_modules[&sem.entry_module_source]]);
        assert_eq!(markers["rarely"], ["cold_path"]);
        assert_eq!(markers["often"], ["unlikely_path", "cold_path"]);
        // Entered once, so not cold: its calls may reach what ran a million
        // times.
        assert_eq!(markers["run"], [] as [String; 0]);
    }

    /// The snapshot a compile applying a profile to the stdlib seeds from has
    /// the stdlib's markers in place, and the compile reports them as its own.
    #[test]
    fn a_profiled_compile_seeds_from_a_marked_snapshot() {
        let probed = get_or_init_snapshot(Some(STDLIB), None).expect("not building");
        // A function that ran, with one region inside its body that did not:
        // the profile marks exactly that one.
        let (plan, function) = probed
            .coverage
            .as_ref()
            .expect("the snapshot measures the stdlib")
            .modules
            .iter()
            .find_map(|plan| {
                let regions = plan.regions_by_function();
                let function = plan
                    .functions
                    .iter()
                    .zip(&regions)
                    .find_map(|(function, ids)| (ids.len() == 2).then_some(function))?;
                Some((plan, function))
            })
            .expect("the stdlib has a function with one branch");
        let profile = pgo::parse(&format!(
            "wado-pgo 3\nmodule {}\nfn {:016x} {}\n0 1\n",
            plan.path, function.hash, function.name
        ))
        .expect("it parses");

        let plain = get_or_init_snapshot(None, None).expect("not building");
        let applied = profile.applied(pgo::Thresholds::default());
        let marked = get_or_init_snapshot(None, Some(applied)).expect("not building");
        let count = |snap: &Semantics| {
            markers(snap.tir_modules.values())
                .values()
                .flatten()
                .filter(|marker| *marker == "cold_path")
                .count()
        };
        assert_eq!(count(&marked), count(&plain) + 1);
        let again = get_or_init_snapshot(None, Some(applied)).expect("not building");
        assert!(std::rc::Rc::ptr_eq(&marked, &again));

        let sem = analyzed("export fn run() {}", None, Some(&profile));
        let region = &marked.marked_regions()[0];
        assert!(region.starts_with(&format!("{}:", plan.path)), "{region}");
        assert_eq!(sem.marked_regions(), marked.marked_regions());
    }

    /// Reify keeps the author's cold marker and places one on a `?`'s failure
    /// path and ahead of a trap.
    #[test]
    fn reify_marks_the_paths_a_program_makes_rare() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "fn authored(x: i32) -> i32 { if x > 0 { builtin::cold_path(); return 1; } return 0; }
             fn guessed(o: Option<i32>) -> Option<i32> { let v = o?; return Some(v); }
             fn asserted(x: i32) { assert x > 0; }
             fn panicked(x: i32) { if x > 0 { panic(\"no\"); } }
             export fn run() { authored(1); guessed(null); asserted(1); panicked(0); }",
            &host,
            Some("entry.wado"),
        ));
        let markers = markers([&sem.tir_modules[&sem.entry_module_source]]);
        assert_eq!(markers["authored"], ["cold_path"]);
        assert_eq!(markers["guessed"], ["cold_path"]);
        assert_eq!(markers["asserted"], ["cold_path"]);
        assert_eq!(markers["panicked"], ["cold_path"]);
    }

    /// A `!` statement is cold only where every path through it traps. One
    /// whose paths break or continue out, or loop forever, leaves the code
    /// around it hot; a loop a `break` leaves is no such path.
    #[test]
    fn only_a_statement_that_traps_is_marked_cold() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "fn breaks_out(xs: List<Option<i32>>) -> i32 {
                 let mut n = 0;
                 for let o of xs { let Some(v) = o else { break; }; n += v; continue; }
                 return n;
             }
             fn serves(o: Option<i32>) { let Some(_) = o else { loop { builtin::black_box(0); } }; panic(\"b\"); }
             fn traps_after_a_loop(o: Option<i32>, x: i32) {
                 let mut i = 0;
                 let Some(_) = o else { loop { i += 1; if i > x { break; } } panic(\"a\"); };
                 panic(\"b\");
             }
             export fn run() { breaks_out([null]); serves(null); traps_after_a_loop(null, 0); }",
            &host,
            Some("entry.wado"),
        ));
        let markers = markers([&sem.tir_modules[&sem.entry_module_source]]);
        assert_eq!(markers["breaks_out"], [] as [String; 0]);
        // Only the `panic("b")` after the `let … else`.
        assert_eq!(markers["serves"], ["cold_path"]);
        // Its else block's panic, and the `panic("b")` after it.
        assert_eq!(markers["traps_after_a_loop"], ["cold_path"; 2]);
    }

    /// The prune after reify drops a function's `unchecked` twin with the
    /// function, so no kept function calls one that was pruned.
    #[test]
    fn a_dead_function_is_pruned_with_its_unchecked_twin() {
        // The entry module is emitted whole, so the dead function lives in
        // another.
        let host = InMemoryCompilerHost::with_files(&[(
            "lib.wado",
            "fn helper(n: i32) -> i32 { return n; }
             fn dead(n: i32) -> i32 contract n > 0 { return helper(n); }
             pub fn live() {}",
        )]);
        let sem = block_on(semantics(
            r#"use { live } from "./lib.wado";
               export fn run() { live(); }"#,
            &host,
            Some("entry.wado"),
        ));
        assert!(sem.is_complete(), "{:?}", host.diagnostics());
        let (_, lib) = (sem.tir_modules.iter())
            .find(|(source, _)| source.to_string().ends_with("lib.wado"))
            .expect("the entry imports lib.wado");
        let kept: Vec<String> = (lib.functions.iter())
            .map(|f| f.borrow().name.clone())
            .collect();
        assert_eq!(kept, ["live"]);
    }

    /// A body's error keeps only that body from reify: its module's other
    /// bodies still reach the TIR an incomplete analysis keeps.
    #[test]
    fn a_faulted_body_is_reified_without_its_siblings() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "fn broken() -> i32 { return missing; }
             fn clean() -> i32 { return 1; }
             export fn run() { broken(); clean(); }",
            &host,
            Some("entry.wado"),
        ));
        assert!(!sem.is_complete());
        let kept: Vec<String> = sem.tir_modules[&sem.entry_module_source]
            .functions
            .iter()
            .map(|f| f.borrow().name.clone())
            .collect();
        assert_eq!(kept, ["clean", "run"]);
    }

    /// The names of the functions `source`'s entry module reifies to, or `None`
    /// where the module is left out.
    fn reified(source: &str) -> Option<Vec<String>> {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(source, &host, Some("entry.wado")));
        assert!(!sem.is_complete());
        let module = sem.tir_modules.get(&sem.entry_module_source)?;
        Some(
            module
                .functions
                .iter()
                .map(|f| f.borrow().name.clone())
                .collect(),
        )
    }

    /// An error in one body leaves the others' moves judged, as the language
    /// service shows them while the source is being edited.
    #[test]
    fn the_move_check_judges_clean_bodies_beside_a_faulted_one() {
        let host = InMemoryCompilerHost::new();
        let source = "affine struct Tok { id: i32 }
             impl Drop for Tok { fn drop(self) {} }
             fn eat(t: Tok) {}
             fn broken() -> i32 { return missing; }
             export fn run() { let t = Tok { id: 1 }; eat(t); eat(t); }";
        let sem = block_on(semantics(source, &host, Some("entry.wado")));
        assert!(!sem.is_complete());
        let errors = check_affine_moves_semantic(&sem);
        assert!(
            errors
                .iter()
                .any(|e| format!("{e:?}").contains("UseAfterMove")),
            "{errors:?}"
        );
    }

    /// What `check_bodies` reports of `source`, as a compile's own entry and as
    /// a module a snapshot serves.
    fn found_as_entry_and_as_served(source: &str) -> [Vec<Code>; 2] {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::default());
        let mut sem = analyzed(source, None, None);
        let found = |sem: &Semantics| {
            check_bodies(sem, None, Lints::Off, &logger)
                .errors
                .into_iter()
                .map(|error| error.code)
                .collect()
        };
        let as_entry = found(&sem);
        let entry = sem.entry_module_source.clone();
        sem.snapshot_modules.insert(entry);
        [as_entry, found(&sem)]
    }

    /// A snapshot's build put its modules through every check, so a compile
    /// it seeds walks none of their bodies again.
    #[test]
    fn a_served_module_is_not_checked_again() {
        for source in [
            // Effects.
            "use { println } from \"core:cli\";
             fn f() { println(\"\"); }",
            // Purity.
            "use { args } from \"core:cli\";
             fn f(n: List<String> = args()) {}",
            // Moves.
            "affine struct Tok { id: i32 }
             fn eat(t: Tok) {}
             fn f() { let t = Tok { id: 1 }; eat(move t); eat(move t); }",
            // Writes.
            "struct P { x: i32 }
             fn f(p: &P) { p.x = 1; }",
            // Scoped places.
            "fn f(x: &mut Option<i32>) { if let Some(n) = &mut *x { *x = null; *n = 1; } }",
        ] {
            let [as_entry, as_served] = found_as_entry_and_as_served(source);
            assert!(!as_entry.is_empty(), "the checks refuse {source}");
            assert!(as_served.is_empty(), "{as_served:?} in {source}");
        }
    }

    /// The rows a served module's bodies solved reach the compile that skips
    /// their check.
    #[test]
    fn a_compile_takes_the_rows_its_snapshot_solved() {
        let snap = get_or_init_snapshot(None, None).expect("not re-entering the builder");
        assert!(!snap.checked.rows.is_empty());
        let sem = analyzed("fn main() {}", None, None);
        let rows = check_semantics(&sem, None, Lints::Off).rows;
        for (var, row) in &snap.checked.rows {
            assert_eq!(rows.get(var), Some(row));
        }
    }

    /// Each instance of an expanding declaration holds a larger one, so the
    /// move check's walk through a value of one ends only at its refusal.
    #[test]
    fn the_move_check_ends_on_an_expanding_declaration() {
        let host = InMemoryCompilerHost::new();
        let source = "variant Direct<T> { Leaf(T), Deeper(Direct<List<T>>) }
             export fn run() { let n: Direct<i32> = Direct::Leaf(1); let m = n; }";
        let sem = block_on(semantics(source, &host, Some("entry.wado")));
        assert!(check_affine_moves_semantic(&sem).is_empty());
    }

    /// A syntax error keeps only the body it stands in from reify.
    #[test]
    fn a_body_with_a_syntax_error_is_reified_without_its_siblings() {
        let kept = reified(
            "fn broken() -> i32 { let x = ; return 1; }
             fn clean() -> i32 { return 1; }
             export fn run() { broken(); clean(); }",
        );
        assert_eq!(kept.unwrap(), ["clean", "run"]);
    }

    /// A trait default body with a syntax error is left out of every impl
    /// that inherits it, and a method's of its impl.
    #[test]
    fn a_method_with_a_syntax_error_is_reified_without_its_siblings() {
        let kept = reified(
            "trait T { fn f(&self) -> i32 { return ); } fn g(&self) -> i32 { return 2; } }
             struct S {}
             impl S { fn h(&self) -> i32 { return ]; } fn k(&self) -> i32 { return 3; } }
             impl T for S {}
             export fn run() { let s = S {}; s.f(); s.g(); s.h(); s.k(); }",
        );
        let kept = kept.unwrap();
        let names: Vec<&str> = kept.iter().map(String::as_str).collect();
        assert!(names.contains(&"run"), "{names:?}");
        assert!(
            ["::g", "::k"]
                .iter()
                .all(|kept| names.iter().any(|n| n.ends_with(kept))),
            "{names:?}"
        );
        assert!(
            !names
                .iter()
                .any(|n| n.ends_with("::f") || n.ends_with("::h")),
            "{names:?}"
        );
    }

    /// A trait default body its trait's reading rejects is left out of an impl
    /// whose own reading happens to accept it.
    #[test]
    fn a_trait_body_the_trait_rejects_is_left_out_of_its_impls() {
        let kept = reified(
            "trait T { fn f(&self) -> i32 { return self.g(); } }
             struct S {}
             impl S { fn g(&self) -> i32 { return 1; } }
             impl T for S {}
             export fn run() { let s = S {}; s.f(); }",
        );
        let kept = kept.unwrap();
        assert!(kept.iter().any(|n| n.ends_with("::g")), "{kept:?}");
        assert!(!kept.iter().any(|n| n.ends_with("::f")), "{kept:?}");
    }

    /// A declaration that fails to resolve keeps from reify only the bodies
    /// whose walk typed something with its error type.
    #[test]
    fn a_failed_declaration_keeps_only_its_error_typed_readers_from_reify() {
        for (declarations, reader, reader_kept) in [
            (
                "variant Nested<T> { Leaf(T), Deeper(List<Nested<List<T>>>) }",
                "let n: Nested<i32> = Nested::Leaf(1);",
                true,
            ),
            (
                "variant Direct<T> { Leaf(T), Deeper(Direct<List<T>>) }",
                "let n: Direct<i32> = Direct::Leaf(1);",
                true,
            ),
            (
                "struct Chain<T> { value: T, next: Option<Chain<List<T>>> }",
                "let c: Chain<i32> = Chain { value: 1, next: null }; let n = c.value.foo();",
                false,
            ),
            (
                "struct S {}
                 impl S { fn twice(&self) -> i32 { return 1; } }
                 impl S { fn twice(&self) -> i32 { return 2; } }",
                "let n = S {}.twice();",
                true,
            ),
        ] {
            let kept = reified(&format!(
                "{declarations}
                 fn clean() -> i32 {{ return 1; }}
                 fn reader() {{ {reader} }}
                 export fn run() {{ clean(); reader(); }}"
            ));
            let kept = kept.unwrap_or_else(|| panic!("{declarations}"));
            assert!(kept.iter().any(|n| n == "clean"), "{kept:?}");
            assert!(kept.iter().any(|n| n == "run"), "{kept:?}");
            let reader_was_kept = kept.iter().any(|n| n == "reader");
            assert_eq!(reader_was_kept, reader_kept, "{declarations}: {kept:?}");
        }
    }

    /// A syntax error anywhere in a global's initializer stands in it, past
    /// where the initializer expression's own span ends.
    #[test]
    fn a_syntax_error_in_a_global_initializer_stands_in_it() {
        for initializer in ["target = value(,)", "target = value as fn(i32, ,) -> i32"] {
            let kept = reified(&format!(
                "global mut target: i32 = 0;
                 fn value(x: i32) -> i32 {{ return x; }}
                 global init: () = {initializer};
                 fn clean() -> i32 {{ return 1; }}
                 export fn run() {{ clean(); }}"
            ));
            let kept = kept.unwrap_or_else(|| panic!("{initializer}"));
            assert!(kept.iter().any(|n| n == "clean"), "{initializer}");
        }
    }

    /// A declaration's own expression typed with the error type keeps its
    /// module from reify, as an error outside every body does. A parameter
    /// default is walked in its function's body, which it faults instead; a
    /// caller that leaves it out calls its holder and stays clean.
    #[test]
    fn an_error_typed_declaration_expression_keeps_its_module_from_reify() {
        let reified_with = |item: &str| {
            reified(&format!(
                "struct Chain<T> {{ value: T, next: Option<Chain<List<T>>> }}
                 fn make() -> Chain<i32> {{ return Chain {{ value: 1, next: null }}; }}
                 {item}
                 fn clean() -> i32 {{ return 1; }}
                 export fn run() {{ clean(); }}"
            ))
        };
        for item in [
            "struct Holder { x: i32 = make().value.foo() }",
            "struct Limits {} impl Limits { const MAX: i32 = make().value.foo(); }
             fn reads() -> i32 { return Limits::MAX; }",
        ] {
            assert_eq!(reified_with(item), None, "{item}");
        }
        assert_eq!(
            reified_with(
                "fn take(x: i32 = make().value.foo()) -> i32 { return x; }
                 fn caller() -> i32 { return take(); }"
            )
            .unwrap(),
            ["make", "caller", "clean", "run"]
        );
    }

    /// A syntax error outside every body keeps its module from reify.
    #[test]
    fn a_syntax_error_outside_every_body_keeps_its_module_from_reify() {
        assert_eq!(reified("struct S { x: }\n export fn run() { }"), None);
    }

    /// A test is named by its place among the module's tests, so a faulted
    /// test reify skips renames none after it.
    #[test]
    fn a_faulted_test_renames_no_later_test() {
        let last_test_name = |first: &str| {
            let host = InMemoryCompilerHost::new();
            let sem = block_on(semantics(
                &format!("test {{ {first} }} test {{ assert 1 == 1; }}"),
                &host,
                Some("entry.wado"),
            ));
            let module = &sem.tir_modules[&sem.entry_module_source];
            let last = module.tests.last().expect("the second test reifies");
            last.function_name.clone()
        };
        assert_eq!(
            last_test_name("missing();"),
            last_test_name("assert 1 == 1;")
        );
    }

    /// What an `iter_*` yields is what a point lookup answers, so the entry a
    /// node's other walk recorded is not handed out.
    #[test]
    fn iteration_yields_only_live_facts() {
        let host = InMemoryCompilerHost::new();
        let sem = block_on(semantics(
            "fn main() { let x = 1 + 2; println(`${x}`); }",
            &host,
            Some("entry.wado"),
        ));

        let mut live: hashmap::IndexSet<AstId> = hashmap::IndexSet::default();
        for (id, type_id) in sem.iter_expression_types() {
            assert!(live.insert(id), "iteration yielded {id:?} twice");
            assert_eq!(sem.expression_type(id), Some(type_id));
        }
        let mut seen_uses: hashmap::IndexSet<AstId> = hashmap::IndexSet::default();
        for (use_id, def_id) in sem.iter_references() {
            assert!(
                seen_uses.insert(use_id),
                "iteration yielded {use_id:?} twice"
            );
            assert_eq!(sem.referenced_symbol(use_id), Some(def_id));
        }

        // The dedup is load-bearing here, not vacuous: this program does have
        // nodes two walks reached.
        let recorded: usize = sem
            .state
            .as_ref()
            .expect("annotate state")
            .module_semantics
            .values()
            .map(|module_sem| module_sem.types.expression_types.len())
            .sum();
        assert!(recorded > live.len());
    }
}
