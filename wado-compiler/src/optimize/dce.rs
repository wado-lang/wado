//! Reachability analysis and dead-code elimination for the NIR package.

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::sync::Arc;

use cranelift_entity::EntityRef;

use super::arena_query::is_pure_nontrapping_operand_typed;
use super::body_memo::BodyMemo;
use super::mod_ref::{CallFacts, FnSummaries};
use crate::parallel::Executor;

use crate::canonical::CmCallTarget;
use crate::hashmap::IndexSet;

use crate::call_args::CallArgs;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::hashmap::IndexMap;
use crate::lower::plan::value_copy::{ValueCopyHelpers, copies_array_elements};
use crate::module_source::ModuleSource;
use crate::name::{
    FqTypeName, FreeFunctionName, FunctionId, MODULE_INIT_FUNCTION, MethodName, UNIT_TYPE_NAME,
    is_fn_type_name, mangle_generic_name, mangle_local_trait_method, mangle_method_generic,
    retired_name,
};
use crate::nir;
use crate::nir::{FuncId, FunctionRef, NirFunction, NirImport, NirStruct, StructInstance};
use crate::nir_arena::{
    ArenaCallArg, BlockId, BlockNode, Body, ExprId, ExprKind, NodeRef, Operand, PatKind, StmtId,
    StmtKind, StmtNode,
};
use crate::nir_package::{AmbientStream, NirPackage};
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::nir_visitor::{NirRefVisitor, reachable_exprs};
use crate::optimize::arena_query::{
    expr_node_may_trap, operand_values_may_trap, promoted_local_reads, reachable_nodes,
};
use crate::tir::{ResolvedType, StructDef, TypeId, projection_arguments};
use crate::type_table::TypeTable;

/// What a call reaches: a function in `project.functions`, by position, or a
/// name none of them carries, such as a host builtin's.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Target {
    Stored(usize),
    Extern(Box<FunctionId>),
}

/// Every target a walk of the call graph reached, in the order it reached them.
type Reached = IndexSet<Target>;

/// A pending `$Closure_N` `inspect` edge collected during the call-graph
/// walk. The edge is only added to the graph once the inspectable signature set
/// (computed from the reachable-without-inspect-roots set) is known. Storing them
/// out-of-band lets us build the call graph in a single AST walk instead of twice.
#[derive(Debug, Clone, PartialEq)]
struct PendingInspectEdge {
    /// The functor's `^Inspect` impl.
    inspect: FunctionId,
    /// `(arity, return_type)` key into `InspectableSignatures`.
    key: (usize, TypeId),
}

/// Analysis results for a single function
#[derive(Debug, Clone, Default, PartialEq)]
struct FunctionAnalysis {
    /// Functions called by this function
    callees: IndexSet<FunctionId>,
    /// The CM functions this calls, by `CmFunctionInfo::cm_identifier`
    effect_calls: IndexSet<String>,
    /// Pending `$Closure_N^Inspect::inspect` edges, added to the graph by
    /// `apply_inspect_edges` once the inspectable-signature set is known.
    pending_inspects: Vec<PendingInspectEdge>,
    /// `(module-path-joined-by-::, name)` pairs that this function reads via
    /// `GlobalVarGet`. Globals only written to (via `GlobalVarSet`) are not
    /// recorded here — those are dead per `remove_unreachable_globals`.
    used_globals: IndexSet<(String, String)>,
    /// Types directly referenced by this function (signature, locals,
    /// expression `type_id`s, and explicit type-bearing fields like
    /// `Cast.target_type`, `StructLiteral.struct_type`, etc.).
    /// Transitive closure happens later in
    /// [`populate_type_reachability`]'s Phase 2.
    used_types: IndexSet<TypeId>,
    /// The functions whose names `callees` and `pending_inspects` hold, by
    /// store position: a rename of one stales them.
    named: IndexSet<FuncId>,
    /// The signatures this function's `fn(..)^Inspect` calls receive.
    inspect_signatures: InspectableSignatures,
    /// Each `T` this function calls an element-copying builtin
    /// (`copies_array_elements`) on.
    copied_elems: IndexSet<TypeId>,
}

/// Combined DCE analysis: which functions / globals / types are
/// reachable from the project's entry points, plus declaration views
/// over the reachable type set that the downstream
/// `remove_unreachable_*` retain predicates need. Computed once up
/// front by [`analyze_dce`], then consumed by pure mutators.
pub struct DceAnalysis {
    /// Indices into `project.functions` that are reachable.
    pub functions: IndexSet<usize>,
    /// `(module-path-joined-by-::, global-name)` pairs that are read
    /// (via `GlobalVarGet`) by some reachable function. Globals only
    /// written to are dead.
    pub globals: IndexSet<(String, String)>,
    /// Reachable type IDs (transitively closed over struct fields,
    /// variant payloads, and per-type dependencies).
    pub types: IndexSet<TypeId>,
    /// The struct instances in `types`.
    pub structs: IndexSet<StructInstance>,
    /// The heads of [`Self::structs`].
    pub struct_heads: IndexSet<StructDef>,
    /// The variant and enum declarations `types` names.
    pub nominal_defs: IndexSet<DefId>,
}

impl DceAnalysis {
    /// Whether `s` survives the sweep — the one predicate, read both by the walk
    /// that pulls a struct's field types into the reachable set and by the retain
    /// that drops the rest. A generic declaration survives while any instance
    /// of it does.
    fn keeps_struct(&self, s: &NirStruct) -> bool {
        match s.instance() {
            Some(instance) => self.structs.contains(&instance),
            None => self.struct_heads.contains(&s.def),
        }
    }
}

/// Compute every DCE input from the unpruned `project` in dependency order:
/// functions, then globals, then types. Each downstream `remove_*` is then a
/// pure mutator over the matching field. The split also puts type reachability
/// before `remove_unreachable_globals` mutates function bodies — those mutations
/// expose no new types, but the ordering makes that invariant observable.
pub(super) fn analyze_dce(
    project: &mut NirPackage,
    cache: &mut DescriptorCache,
    exec: &Executor,
) -> DceAnalysis {
    // The callee descriptor for every `FuncId`. A call's callee is identified by
    // its stamped `func_id` (born resolved, authoritative — `wir_build` never
    // falls back to name resolution for a NIR call), and the record at that id
    // carries the identical identity (name / module / method_info /
    // monomorph_info) the call node's `FunctionRef` used to. Indexed by
    // `func_id.index()` (== store position, Phase 4a), so the reachability walk
    // reads identity by id without a self-borrowing `store[id]` deref.
    let descriptors = cache.descriptors(project);

    // Single AST walk per function body: build the call graph and
    // collect per-function used-globals / used-types in one go.
    let mut graph = build_analysis_graph(project, descriptors, exec);

    let mut analysis = DceAnalysis::empty();
    let (reachable, _) = compute_function_reachability(project, &mut graph, &[]);
    resolve_imports(project, &graph, &reachable);
    analysis.functions = stored_positions(&reachable).collect();
    analysis.globals = compute_global_reachability(&graph, &analysis.functions);
    populate_type_reachability(project, descriptors, &graph, &mut analysis);
    analysis
}

/// The functions the program reaches, by position in `project.functions`.
pub(super) struct ReachableFunctions {
    pub(super) all: IndexSet<usize>,
    /// Those no site in a body reaches: an export, a closure's `^Inspect` impl,
    /// and one whose calls the compiler has yet to write. A site reaches the
    /// callee it names, and its [`IndirectCallees`].
    pub(super) entries: IndexSet<usize>,
}

/// The functions an expression reaches without naming them in a call.
pub(super) struct IndirectCallees<'a> {
    functors: FunctorMethods,
    /// The builtins [`copies_array_elements`] holds of.
    copying: IndexSet<FuncId>,
    helpers: &'a ValueCopyHelpers<FuncId>,
    type_table: &'a TypeTable,
}

#[derive(Clone, Copy)]
pub(super) enum IndirectCallee {
    /// The `$call` of a closure whose value the expression takes.
    Taken(FuncId),
    /// The helper WIR build calls on each element of an array the expression
    /// copies.
    PerElement(FuncId),
}

impl IndirectCallee {
    pub(super) fn func_id(self) -> FuncId {
        match self {
            Self::Taken(id) | Self::PerElement(id) => id,
        }
    }
}

impl<'a> IndirectCallees<'a> {
    pub(super) fn of(project: &'a NirPackage, type_table: &'a TypeTable) -> Self {
        let copying = project
            .functions
            .iter()
            .filter_map(|f| {
                let f = f.borrow();
                copies_array_elements(f.intrinsic())
                    .then(|| f.id.expect("func_id assigned at lower"))
            })
            .collect();
        Self {
            functors: functor_methods(project),
            copying,
            helpers: &project.value_copy_helpers,
            type_table,
        }
    }

    pub(super) fn at(&self, body: &Body, e: ExprId) -> Option<IndirectCallee> {
        match &body.exprs[e].kind {
            ExprKind::ClosureToCanonical {
                functor_id,
                closure_module,
                ..
            } => {
                let (call, _) = &self.functors[&(closure_module.clone(), *functor_id)];
                Some(IndirectCallee::Taken(call.id))
            }
            ExprKind::Call { func_id, args, .. } if self.copying.contains(func_id) => {
                let elem = copied_element(self.type_table, body, args)?;
                element_copy_helper(self.helpers, self.type_table, elem)
                    .map(IndirectCallee::PerElement)
            }
            _ => None,
        }
    }
}

/// The element type of the array that `args`, the arguments of a builtin
/// [`copies_array_elements`] holds of, copy from, as WIR build reads it.
fn copied_element(
    type_table: &TypeTable,
    body: &Body,
    args: &CallArgs<ArenaCallArg>,
) -> Option<TypeId> {
    let array = type_table.peel_spelled_refs(body.operand_type(args.first()?.expr));
    Some(
        type_table
            .seq_element(array)
            .expect("an element-copying builtin's first operand is an array"),
    )
}

/// The `$value_copy$` helper of `elem`, or `None` where it copies as it is.
fn element_copy_helper(
    helpers: &ValueCopyHelpers<FuncId>,
    type_table: &TypeTable,
    elem: TypeId,
) -> Option<FuncId> {
    // A stale element-copying call can name a type already pruned from the
    // table; it has no helper, so skip it rather than resolve an absent id (the
    // structural key recurses through `TypeTable::get`, which panics on a
    // missing slot). The top-level id suffices: `retain` keeps the closure over
    // exactly those edges.
    type_table.get_pruned(elem)?;
    helpers.get(elem, type_table).copied()
}

/// The functions reachable from the exports and from `cached`, the clones a
/// later call may be pointed at. A clone is no entry for being in `cached`.
pub(super) fn reachable_function_positions(
    project: &NirPackage,
    cache: &mut DescriptorCache,
    walks: &mut ReachabilityCache,
    exec: &Executor,
    cached: impl IntoIterator<Item = FuncId>,
) -> ReachableFunctions {
    let descriptors = cache.descriptors(project);
    let functors = functor_methods(project);
    let (analyses, positions, resolved) = walks.analyses(project, exec, descriptors, &functors);
    let mut graph = assemble_analysis_graph(
        project,
        Cow::Borrowed(analyses),
        Cow::Borrowed(positions),
        Cow::Borrowed(resolved),
        functors,
    );
    let roots: Vec<Target> = cached
        .into_iter()
        .map(|id| Target::Stored(id.index()))
        .collect();
    let (reachable, entries) = compute_function_reachability(project, &mut graph, &roots);
    ReachableFunctions {
        all: stored_positions(&reachable).collect(),
        entries,
    }
}

/// `NirPackage::callee_descriptors_from` held across the whole of optimization,
/// appended to as functions are minted rather than rebuilt.
#[derive(Default)]
pub(super) struct DescriptorCache {
    refs: Vec<FunctionRef>,
    /// How much of `NirPackage::renamed` has been refreshed.
    renames_seen: usize,
    /// Where `assert_one_fresh` resumes its rotation.
    #[cfg(debug_assertions)]
    cursor: usize,
}

impl DescriptorCache {
    pub(super) fn descriptors(&mut self, project: &NirPackage) -> &[FunctionRef] {
        debug_assert!(
            self.refs.len() <= project.functions.len(),
            "descriptor cache outlived a function removal"
        );
        for &id in &project.renamed[self.renames_seen..] {
            if let Some(slot) = self.refs.get_mut(id.index()) {
                let func = project.functions[id.index()].borrow();
                *slot = FunctionRef::from_resolved(&func, func.module_source.clone());
            }
        }
        self.renames_seen = project.renamed.len();
        self.refs
            .extend(project.callee_descriptors_from(self.refs.len()));
        #[cfg(debug_assertions)]
        self.assert_one_fresh(project);
        &self.refs
    }

    /// A descriptor is keyed by store position, so a rename in place goes
    /// stale unless `NirPackage::renamed` logged it. One entry per
    /// read, rotating: a whole-table check costs its caller O(n²), since a
    /// pass may read once per function.
    #[cfg(debug_assertions)]
    fn assert_one_fresh(&mut self, project: &NirPackage) {
        if self.refs.is_empty() {
            return;
        }
        self.cursor %= self.refs.len();
        let descriptor = &self.refs[self.cursor];
        let f = project.functions[self.cursor].borrow();
        assert!(
            descriptor.name == f.name
                && descriptor.method_info.as_ref().map(|i| &i.method_name)
                    == f.method_info.as_ref().map(|i| &i.method_name),
            "a cached descriptor went stale: a function was renamed in place"
        );
        self.cursor += 1;
    }
}

/// Resolve a call node's stamped `func_id` to its callee descriptor. `func_id`
/// is total for every NIR call (born resolved): the field is a non-optional
/// [`FuncId`].
pub(super) fn callee_descriptor(descriptors: &[FunctionRef], func_id: FuncId) -> &FunctionRef {
    &descriptors[func_id.index()]
}

/// Function reachability via call-graph BFS, shared by DCE and argument analysis.
///
/// Consumes the call graph (and its pending inspect edges) built in the single
/// AST walk of [`build_analysis_graph`]; mutates the graph by adding the gated
/// per-functor `$Closure_N^Inspect` edges once the inspectable-signature set
/// is known. `extra_roots` are reached as the exports are, so every phase below
/// sees what they reach.
///
/// Beside what is reached are the [`ReachableFunctions::entries`].
fn compute_function_reachability(
    project: &NirPackage,
    graph: &mut AnalysisGraph,
    extra_roots: &[Target],
) -> (Reached, IndexSet<usize>) {
    let mut entries: IndexSet<usize> = exported_functions(project).collect();
    let roots: Vec<Target> = (entries.iter().copied().map(Target::Stored))
        .chain(extra_roots.iter().cloned())
        .collect();

    // Phase 2a: compute the provisional reachable set from the raw graph
    // (without per-functor `$Closure_N^Inspect` edges). This is what
    // determines whether a `:?` / `:#?` call site is actually live.
    let reachable_v1 = compute_reachable(graph, roots.iter().cloned());

    // Phase 2b: derive the inspectable `(arity, ret)` set from the reachable
    // functions only, then add the gated inspect edges to the call graph. The
    // per-functor impls themselves don't issue any `Fn^Inspect` calls (they
    // just write per-literal strings), so the inspectable set is stable under
    // this expansion — no fixpoint iteration is needed.
    let inspectable = inspectable_signatures(graph, &reachable_v1);
    apply_inspect_edges(graph, &inspectable);

    // Phase 2c: re-compute the reachable set from the augmented graph.
    let mut reachable = compute_reachable(graph, roots);

    // Phase 3: extend reachable set with optimizer-induced virtual edges.
    // A pass may *synthesize* calls during the optimization loop. Their targets
    // must survive the DCE that runs before it, or the rewrite cannot fire.
    extend_reachable_for_optimizer_passes(project, graph, &mut reachable, &mut entries);

    for pos in stored_positions(&reachable) {
        let inspects = graph.inspect_edges.get(&pos).into_iter().flatten();
        entries.extend(inspects.map(|name| graph.func_positions[name]));
    }
    (reachable, entries)
}

/// The positions in `project.functions` among `reachable`, in its order.
fn stored_positions(reachable: &Reached) -> impl Iterator<Item = usize> + '_ {
    reachable.iter().filter_map(|target| match target {
        Target::Stored(pos) => Some(*pos),
        Target::Extern(_) => None,
    })
}

/// Add functions the NIR optimizer's rewrites reach without a call edge: the
/// functions `#[optimizer_callee(from = ...)]` names, and `array_clone::<T>`'s
/// helper. A rewrite's target is an entry where no call reaches it yet: one a
/// call does reach runs as that call does until the rewrite adds its own.
fn extend_reachable_for_optimizer_passes(
    project: &NirPackage,
    graph: &AnalysisGraph,
    reachable: &mut Reached,
    entries: &mut IndexSet<usize>,
) {
    let items: Vec<(CompilerItem, Target)> = project
        .functions
        .iter()
        .enumerate()
        .filter_map(|(pos, func_rc)| Some((func_rc.borrow().compiler_item?, Target::Stored(pos))))
        .collect();
    let rewrites: Vec<(Vec<CompilerItem>, usize)> = project
        .functions
        .iter()
        .enumerate()
        .filter_map(|(pos, func_rc)| {
            let from = func_rc.borrow().rewritten_from().to_vec();
            (!from.is_empty()).then_some((from, pos))
        })
        .collect();
    // Rooted wherever what a rewrite replaces is reachable, though the rewrite
    // may never fire: a later DCE drops what no rewrite called. A
    // rooted target may itself be what another rewrite replaces, so to a
    // fixpoint. A generic item marks one id per monomorph, so any of them counts.
    loop {
        let reached_items: IndexSet<CompilerItem> = items
            .iter()
            .filter(|(_, target)| reachable.contains(target))
            .map(|(item, _)| *item)
            .collect();
        let rooted: Vec<usize> = rewrites
            .iter()
            .filter(|(from, target)| {
                !reachable.contains(&Target::Stored(*target))
                    && from.iter().any(|f| reached_items.contains(f))
            })
            .map(|&(_, target)| target)
            .collect();
        if rooted.is_empty() {
            break;
        }
        entries.extend(&rooted);
        reachable.extend(compute_reachable(
            graph,
            rooted.into_iter().map(Target::Stored),
        ));
    }

    // An `array_clone::<T>` site reaches its helper through the element type
    // rather than a call edge, so seed one root per value-typed site.
    //
    // Iterate to a fixpoint: a helper newly marked reachable may itself
    // call `array_clone::<T'>` for some `T'` whose helper isn't reachable
    // yet, and `compute_reachable` only follows direct call-graph edges
    // (it doesn't replay the array_clone scan). Single-pass would drop
    // inner helpers for chains like `List<List<List<T>>>`, and WIR build
    // would find no function for the helper its clone loop calls. Only a
    // reachable body seeds anything, so each is scanned once, when reached.
    let type_table = project.type_table.borrow();
    let functions = graph.analyses.len();
    let mut scanned = vec![false; functions];
    loop {
        let mut fresh: Vec<Target> = Vec::new();
        for index in 0..functions {
            if scanned[index] || !reachable.contains(&Target::Stored(index)) {
                continue;
            }
            scanned[index] = true;
            for &type_id in &graph.analyses[index].copied_elems {
                if let Some(helper) =
                    element_copy_helper(&project.value_copy_helpers, &type_table, type_id)
                {
                    assert!(helper.index() < functions, "a helper is in the store");
                    let helper = Target::Stored(helper.index());
                    if !reachable.contains(&helper) {
                        fresh.push(helper);
                    }
                }
            }
        }
        if fresh.is_empty() {
            break;
        }
        reachable.extend(compute_reachable(graph, fresh));
    }
}

/// The positions of the functions the component or a core module exports:
/// - `is_cm_export`: synthesized CM export wrappers (world-specific, always correct)
/// - `is_export` in `wasm_module` sources: raw wasm exports with no CM wrapper
fn exported_functions(project: &NirPackage) -> impl Iterator<Item = usize> + '_ {
    project
        .functions
        .iter()
        .enumerate()
        .filter_map(|(pos, func_rc)| {
            let func = func_rc.borrow();
            let is_root = func.is_cm_export
                || (func.is_export
                    && project
                        .wasm_module_sources
                        .contains_key(&func.module_source));
            is_root.then_some(pos)
        })
}

/// Resolve WASI imports and populate `project.imports` and `project.used_wasi_functions`
/// from the set of reachable functions and their effect usage.
fn resolve_imports(project: &mut NirPackage, graph: &AnalysisGraph, reachable: &Reached) {
    let mut used_wasi_functions: IndexSet<String> = stored_positions(reachable)
        .flat_map(|pos| graph.analyses[pos].effect_calls.iter().cloned())
        .collect();

    // Asked of the declaration, so a monomorphized builtin answers by the name
    // it was declared under.
    let reached_intrinsics: Vec<String> = stored_positions(reachable)
        .filter_map(|pos| {
            project.functions[pos]
                .borrow()
                .intrinsic()
                .map(str::to_string)
        })
        .collect();
    let reaches_intrinsic = |name: &str| reached_intrinsics.iter().any(|reached| reached == name);

    for stream in AmbientStream::ALL {
        if reaches_intrinsic(stream.write_builtin()) {
            used_wasi_functions.insert(stream.write_operation(&project.cm_interface_registry));
        }
    }

    // Collect imports using registry lookup instead of hard-coded match
    let mut imports: IndexSet<NirImport> = IndexSet::default();

    let add_import = |imports: &mut IndexSet<NirImport>, source: &ModuleSource, name: &str| {
        if let Some(info) = project.builtin_registry.get(source, name)
            && let Some(canonical_name) = &info.canonical_name
        {
            imports.insert(NirImport {
                module_source: source.clone(),
                namespace: info.namespace.clone(),
                canonical_name: canonical_name.clone(),
                func_name: name.to_string(),
                params: info.params.iter().map(|(_, ty)| *ty).collect(),
                return_type: info.return_type,
            });
        }
    };

    // Map reachable builtin function calls to imports via registry lookup
    for target in reachable {
        if let FunctionId::Free(f) = graph.function_id(target)
            && f.module_source.is_builtin()
        {
            add_import(&mut imports, &f.module_source, &f.name);
        }
    }

    // realloc is always needed for memory management
    add_import(&mut imports, &ModuleSource::builtin(), "realloc");

    // No `task-return` here: WIR translation types each delivery's canon from
    // the flat args at its own call site.

    // Store imports in the project
    project.imports = imports.into_iter().collect();
    // Sort imports for deterministic output
    project
        .imports
        .sort_by(|a, b| a.canonical_name.cmp(&b.canonical_name));
    project.reserve_asset_memory();

    project.used_wasi_functions = used_wasi_functions;
    project.use_nested_dependency_imports();
}

/// Filter string literals to those owned by surviving functions.
///
/// Called by `run_dce` once function DCE has stripped dead functions from
/// `project.functions`. The set of surviving `(module_source, name)` keys is
/// derived directly from `project.functions`, so this pass no longer needs
/// the reachable-`FunctionId` set and rebuilds no `FunctionId`s itself.
pub fn filter_string_literals(project: &mut NirPackage) {
    let surviving: IndexSet<(ModuleSource, String)> = project
        .functions
        .iter()
        .filter_map(|f| {
            let func = f.borrow();
            // Dead functions linger in `functions` (Phase 4 marks, never removes);
            // their string literals must not be kept alive.
            if func.is_dead {
                return None;
            }
            Some((func.module_source.clone(), func.name.clone()))
        })
        .collect();

    let mut reachable_strings: IndexSet<String> = IndexSet::default();
    for ((module_source, func_name), strings) in &project.function_strings {
        if surviving.contains(&(module_source.clone(), func_name.clone())) {
            reachable_strings.extend(strings.iter().cloned());
        }
    }

    project.string_literals = reachable_strings.into_iter().collect();
}

/// Retain only the bytes literals surviving functions reference. Unlike string
/// literals there is no per-function map, so this scans every surviving body for
/// `ExprKind::PackedArray` nodes. String `repr`s are `PackedArray` too, making
/// the scanned set a superset — harmless, since a shared payload dedups into the
/// same segment anyway.
pub fn filter_bytes_literals(project: &mut NirPackage) {
    let mut used_bytes: IndexSet<Vec<u8>> = IndexSet::default();

    for func_rc in &project.functions {
        let func = func_rc.borrow();
        if let Some(body) = func.body.as_ref() {
            collect_bytes_literals_block(body, body.root(), &mut used_bytes);
        }
    }

    project.bytes_literals.retain(|b| used_bytes.contains(b));
}

fn collect_bytes_literals_block(body: &Body, root: BlockId, used: &mut IndexSet<Vec<u8>>) {
    // Collect every `PackedArray` payload reachable from `root` (the `repr` of
    // any string / bytes literal), excluding patterns (the tree walk never
    // descended into `LetDestructure` / match-arm patterns, so a payload inside
    // a `ConstantValue` pattern is not counted).
    body.walk_nodes_under::<()>(NodeRef::Block(root), |node| {
        if matches!(node, NodeRef::Pat(_)) {
            return ControlFlow::Continue(false);
        }
        if let NodeRef::Expr(e) = node
            && let ExprKind::PackedArray(data) = &body.exprs[e].kind
        {
            used.insert(data.bytes.clone());
        }
        ControlFlow::Continue(true)
    });
}
/// Remove closure functors whose `$call` method was eliminated by function DCE.
pub fn remove_unreachable_closure_functors(project: &mut NirPackage) {
    // A dead `$call` lingers in `functions` (Phase 4 marks, never removes).
    project
        .closure_functors
        .retain(|functor| !functor.call_method.borrow().is_dead);
}

/// `FunctionId` → position in `project.functions`. `function_id_for` is
/// required to be injective over `project.functions`; `assemble_analysis_graph`
/// asserts this so a regression in the synthesis layer (e.g. duplicate
/// emission of a per-signature dispatch stub) trips immediately instead of
/// silently dropping a function during DCE retain.
type FuncPositions = IndexMap<FunctionId, usize>;

/// Result of the single call-graph build: each function's callees are its
/// analysis's, plus the `$Closure_N^Inspect` edges `apply_inspect_edges` adds
/// once the inspectable-signature set gates them.
struct AnalysisGraph<'a> {
    /// The inspect edges a caller's own callees lack, by caller position.
    inspect_edges: IndexMap<usize, IndexSet<FunctionId>>,
    func_positions: Cow<'a, FuncPositions>,
    /// Each function's facts, indexed by position in `project.functions`:
    /// [`compute_global_reachability`] and [`populate_type_reachability`]
    /// aggregate the reachable ones.
    analyses: Cow<'a, [FunctionAnalysis]>,
    /// Each function's callees as `func_positions` resolved them.
    resolved: Cow<'a, [Vec<CalleeSlot>]>,
    functors: FunctorMethods,
}

/// A callee name as the positions resolved it: the position of the function
/// it names, or its index in the caller's `callees` where none did.
#[derive(Clone, Copy)]
enum CalleeSlot {
    Stored(usize),
    Unresolved(usize),
}

/// `analysis`'s callees, resolved against `positions`.
fn resolve_callees(analysis: &FunctionAnalysis, positions: &FuncPositions) -> Vec<CalleeSlot> {
    analysis
        .callees
        .iter()
        .enumerate()
        .map(|(k, name)| {
            positions
                .get(name)
                .map_or(CalleeSlot::Unresolved(k), |&pos| CalleeSlot::Stored(pos))
        })
        .collect()
}

impl AnalysisGraph<'_> {
    fn function_id<'s>(&'s self, target: &'s Target) -> &'s FunctionId {
        match target {
            Target::Stored(pos) => {
                self.func_positions
                    .get_index(*pos)
                    .expect("a stored target")
                    .0
            }
            Target::Extern(id) => id,
        }
    }

    /// What the function at `pos` calls, its own callees then its inspect
    /// edges: the position of each a stored function holds, else its name.
    fn callees(&self, pos: usize) -> impl Iterator<Item = Result<usize, &FunctionId>> {
        let own = self.resolved[pos].iter().map(move |slot| match *slot {
            CalleeSlot::Stored(callee) => Ok(callee),
            // A function appended since the resolution may hold the name.
            CalleeSlot::Unresolved(k) => self.locate(&self.analyses[pos].callees[k]),
        });
        own.chain(
            self.inspect_edges
                .get(&pos)
                .into_iter()
                .flatten()
                .map(|name| self.locate(name)),
        )
    }

    /// The position of the function `name` names, or `name` where none does.
    fn locate<'s>(&'s self, name: &'s FunctionId) -> Result<usize, &'s FunctionId> {
        self.func_positions.get(name).copied().ok_or(name)
    }
}

/// Build the call graph **and** per-function used-globals / used-types
/// sets in a single AST walk per function body. The downstream
/// reachability passes (`analyze_global_reachability`,
/// `populate_type_reachability`) then union per-function facts for the
/// reachable subset instead of re-walking bodies — three independent
/// walks collapsed into one.
fn build_analysis_graph(
    project: &NirPackage,
    descriptors: &[FunctionRef],
    exec: &Executor,
) -> AnalysisGraph<'static> {
    let type_table = &*project.type_table.borrow();
    let functors = functor_methods(project);
    let analyses = exec.map(&project.functions, |f| {
        function_analysis(&f.borrow(), type_table, descriptors, &functors)
    });
    let mut positions =
        FuncPositions::with_capacity_and_hasher(project.functions.len(), rustc_hash::FxBuildHasher);
    extend_positions(project, &mut positions);
    let resolved = exec.map(&analyses, |analysis| resolve_callees(analysis, &positions));
    assemble_analysis_graph(
        project,
        Cow::Owned(analyses),
        Cow::Owned(positions),
        Cow::Owned(resolved),
        functors,
    )
}

/// One function's facts for the [`AnalysisGraph`], from its signature and body.
fn function_analysis(
    func: &NirFunction,
    type_table: &TypeTable,
    descriptors: &[FunctionRef],
    functors: &FunctorMethods,
) -> FunctionAnalysis {
    let mut walker = DceWalker::new(type_table, &func.module_source, descriptors, functors);
    walker.analyze(func);
    let mut analysis = walker.analysis;
    // Promoted operands hold their source type in the body's value pool, not
    // in an `ExprNode`, so the walker misses them. Keep those types reachable
    // (a literal of an otherwise-unreachable newtype) — else its `TypeId`
    // dangles after `remove_unreachable_types`.
    if let Some(body) = &func.body {
        for ty in body.values.recorded_types() {
            analysis.used_types.insert(ty);
        }
    }
    analysis
}

/// The [`DceWalker`] results [`reachable_function_positions`] reads, kept
/// across the fixed-point loop.
#[derive(Default)]
pub(super) struct ReachabilityCache {
    walks: BodyMemo<FunctionAnalysis>,
    renames_seen: usize,
    /// The positions of `project.functions` as the walks last saw it, extended
    /// as functions are appended and rebuilt after a rename.
    positions: FuncPositions,
    /// Each walk's callees as `positions` resolved them, kept while neither
    /// the walk nor a position it resolved moves.
    resolved: Vec<Vec<CalleeSlot>>,
}

impl ReachabilityCache {
    /// Every function's [`function_analysis`], position and resolved callees
    /// as `project` stands.
    fn analyses(
        &mut self,
        project: &NirPackage,
        exec: &Executor,
        descriptors: &[FunctionRef],
        functors: &FunctorMethods,
    ) -> (&[FunctionAnalysis], &FuncPositions, &[Vec<CalleeSlot>]) {
        let renamed: IndexSet<FuncId> = project.renamed[self.renames_seen..]
            .iter()
            .copied()
            .collect();
        self.renames_seen = project.renamed.len();
        if !renamed.is_empty() {
            self.walks
                .forget_where(|walk| !walk.named.is_disjoint(&renamed));
            self.positions.clear();
            self.resolved.clear();
        }
        assert!(
            self.positions.len() <= project.functions.len(),
            "a function was removed while the reachability cache was kept"
        );
        extend_positions(project, &mut self.positions);
        let type_table = &*project.type_table.borrow();
        let mut rederived = Vec::new();
        let walks = self.walks.refresh_observing(
            project,
            exec,
            |f| function_analysis(f, type_table, descriptors, functors),
            |pos, _, _| rederived.push(pos),
        );
        for pos in rederived {
            if let Some(slots) = self.resolved.get_mut(pos) {
                *slots = resolve_callees(&walks[pos], &self.positions);
            }
        }
        let positions = &self.positions;
        let unresolved = &walks[self.resolved.len()..];
        self.resolved
            .extend(exec.map(unresolved, |walk| resolve_callees(walk, positions)));
        (walks, &self.positions, &self.resolved)
    }
}

/// Add the positions of the functions past those `positions` holds.
fn extend_positions(project: &NirPackage, positions: &mut FuncPositions) {
    for pos in positions.len()..project.functions.len() {
        let func = project.functions[pos].borrow();
        let func_id = function_id_for(&func);
        if let Some(prior) = positions.insert(func_id.clone(), pos) {
            let prior = project.functions[prior].borrow();
            panic!(
                "function_id_for collision in project.functions: `{}` and `{}` \
                 map to the same FunctionId {func_id:?}. `function_id_for` \
                 must be injective; check the synthesis or monomorphize layer \
                 for duplicate emission.",
                prior.name, func.name,
            );
        }
    }
}

fn assemble_analysis_graph<'a>(
    project: &NirPackage,
    analyses: Cow<'a, [FunctionAnalysis]>,
    func_positions: Cow<'a, FuncPositions>,
    resolved: Cow<'a, [Vec<CalleeSlot>]>,
    functors: FunctorMethods,
) -> AnalysisGraph<'a> {
    assert_eq!(analyses.len(), project.functions.len());
    assert_eq!(func_positions.len(), project.functions.len());
    assert_eq!(resolved.len(), project.functions.len());
    AnalysisGraph {
        inspect_edges: IndexMap::default(),
        func_positions,
        analyses,
        resolved,
        functors,
    }
}

/// Add the gated `$Closure_N^Inspect::inspect` edges: one per (caller, struct,
/// trait) match against the inspectable-signature set computed in Phase 2b.
fn apply_inspect_edges(graph: &mut AnalysisGraph, sigs: &InspectableSignatures) {
    for (pos, analysis) in graph.analyses.iter().enumerate() {
        for edge in &analysis.pending_inspects {
            if sigs.contains(&edge.key) {
                graph
                    .inspect_edges
                    .entry(pos)
                    .or_default()
                    .insert(edge.inspect.clone());
            }
        }
    }
}

/// Every `(arity, return_type)` signature receiving a `fn(..)^Inspect` call.
/// Gates the per-functor root marking from `ClosureToCanonical`: with no real
/// caller those impls cannot be invoked indirectly.
type InspectableSignatures = IndexSet<(usize, TypeId)>;

/// The inspectable `(arity, return_type)` set of the *reachable* functions
/// only. Restricting it to live code keeps a dead `:?`/`:#?` call from forcing
/// per-functor inspect impls to stay alive for an unrelated reachable closure of
/// the same signature.
fn inspectable_signatures(graph: &AnalysisGraph, reachable: &Reached) -> InspectableSignatures {
    stored_positions(reachable)
        .flat_map(|pos| graph.analyses[pos].inspect_signatures.iter().copied())
        .collect()
}

/// Compute the `FunctionId` used by the call graph for a NIR function.
/// Mirrors the keying logic in `build_analysis_graph`; centralising
/// it here so other passes (notably the inspectable-signatures scan)
/// can compare against the call graph's reachable set.
fn function_id_for(func: &NirFunction) -> FunctionId {
    let module_source = &func.module_source;
    if let Some(ref info) = func.method_info {
        if func.monomorph_info.is_some() {
            // A monomorphized method keys as a free function: its mangled
            // name already carries the receiver, the trait and every type
            // argument, so nothing more identifies it.
            FunctionId::Free(FreeFunctionName::new(
                module_source.clone(),
                func.name.clone(),
            ))
        } else {
            // Type arguments are part of a method's identity: `field<T>` and
            // `field<i32>` are two functions, and the bare name collapses them.
            FunctionId::Method(MethodName::new(
                module_source.clone(),
                info.fq_struct_name(),
                info.trait_name.clone(),
                info.full_method_name(),
            ))
        }
    } else {
        FunctionId::free(module_source, &func.name)
    }
}

/// Single-walk DCE fact collector: collects **all** per-function facts the DCE
/// driver needs (callees, effect calls, pending inspect edges, used globals,
/// used types) in one [`Body::for_each_reachable_node`] traversal of a function
/// body.
struct DceWalker<'a> {
    type_table: &'a TypeTable,
    current_module: &'a ModuleSource,
    descriptors: &'a [FunctionRef],
    functors: &'a FunctorMethods,
    /// The `Inspect` trait, whose calls on a function value record a signature.
    inspect: Option<DefId>,
    analysis: FunctionAnalysis,
}

/// Each closure functor's `$call` and `^Inspect` impl, by `(module, functor id)`,
/// as their records name them: `dae` renames what it reshapes, so a name built
/// from the functor id would miss one.
type FunctorMethods = IndexMap<(ModuleSource, u32), (FunctorMethod, FunctorMethod)>;

/// One of a functor's methods: its name, and where the name lives.
struct FunctorMethod {
    name: FunctionId,
    id: FuncId,
}

impl FunctorMethod {
    fn of(func: &NirFunction) -> Self {
        Self {
            name: function_id_for(func),
            id: func.id.expect("func_id assigned at lower"),
        }
    }
}

fn functor_methods(project: &NirPackage) -> FunctorMethods {
    project
        .closure_functors
        .iter()
        .map(|f| {
            let methods = (
                FunctorMethod::of(&f.call_method.borrow()),
                FunctorMethod::of(&f.inspect_method.borrow()),
            );
            ((f.module_source.clone(), f.id), methods)
        })
        .collect()
}

impl<'a> DceWalker<'a> {
    fn new(
        type_table: &'a TypeTable,
        current_module: &'a ModuleSource,
        descriptors: &'a [FunctionRef],
        functors: &'a FunctorMethods,
    ) -> Self {
        Self {
            type_table,
            current_module,
            descriptors,
            functors,
            inspect: type_table.compiler_items().trait_def(CompilerItem::Inspect),
            analysis: FunctionAnalysis::default(),
        }
    }

    /// Walk a function's signature, locals, monomorphisation type
    /// arguments, and body. The signature/local/monomorph pre-walk
    /// covers types not visible from the body (e.g. an unused
    /// generic parameter type that still needs to survive WIR name
    /// mangling).
    fn analyze(&mut self, func: &NirFunction) {
        for param in &func.params {
            self.analysis.used_types.insert(param.type_id);
        }
        self.analysis.used_types.insert(func.return_type);
        for local in &func.locals {
            self.analysis.used_types.insert(local.type_id);
        }
        if let Some(info) = &func.monomorph_info {
            for &ta in &info.impl_type_args {
                self.analysis.used_types.insert(ta);
            }
            for &ta in &info.method_type_args {
                self.analysis.used_types.insert(ta);
            }
        }
        if let Some(body) = func.body.as_ref() {
            self.walk_body(body);
        }
    }

    /// Record a directly-referenced type. Transitive closure (struct
    /// fields, variant payloads, generic dependencies) happens once,
    /// later, in [`populate_type_reachability`]'s Phase 2 fixed-point
    /// loop — so the per-expression walker only needs to mark the
    /// node's own `TypeId` here.
    fn add_type(&mut self, type_id: TypeId) {
        self.analysis.used_types.insert(type_id);
    }

    fn record_call(&mut self, func: &nir::FunctionRef) {
        let callee_id = if let Some(call_info) = func.method_info.as_ref() {
            // Static method call (e.g. `Box::get`, `String^Display::fmt`):
            // `func.name` is `"Struct::method"` or `"Struct^Trait::method"`.
            if func.is_monomorphized() {
                FunctionId::Free(FreeFunctionName::new(
                    func.module_source.clone(),
                    func.name.clone(),
                ))
            } else {
                // `full_method_name`, not `method_name`: `function_id_for` keys
                // on the type arguments too, so a call keyed without them names
                // no definition and DCE drops a live method.
                FunctionId::Method(MethodName::new(
                    func.module_source.clone(),
                    call_info.fq_struct_name(),
                    call_info.trait_name.clone(),
                    call_info.full_method_name(),
                ))
            }
        } else {
            // Free function call. `method_info` is the discriminator — a name
            // is not one: a synthesized helper embeds a type mangle, which
            // carries `::` for an associated-type projection
            // (`$value_copy$S::MapSerializer`).
            FunctionId::free(&func.module_source, &func.name)
        };
        self.analysis.callees.insert(callee_id);
    }

    fn record_method_call(&mut self, receiver_type: TypeId, func: &nir::FunctionRef) {
        let func_name = func.name.clone();

        // Monomorphized methods (e.g. `List<i32>::len`) already have
        // their concrete name on `func`; non-monomorphized methods are
        // dispatched by `receiver`'s type below.
        if func.is_monomorphized() {
            // Use the func's actual module_source — monomorphized functions
            // are placed in the module that uses them.
            let callee_id =
                FunctionId::Free(FreeFunctionName::new(func.module_source.clone(), func_name));
            self.analysis.callees.insert(callee_id);
            return;
        }

        // Non-monomorphized method - determine target from receiver type.
        // Strip any reference wrappers and newtypes to get the base type.
        let mut current_type = self.type_table.get(receiver_type);
        let mut newtype_info: Option<DefId> = None;
        loop {
            match current_type {
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                    current_type = self.type_table.get(*inner);
                }
                ResolvedType::Newtype { def, base_type, .. } => {
                    // Remember the outermost newtype for its own trait impls
                    if newtype_info.is_none() {
                        newtype_info = Some(*def);
                    }
                    current_type = self.type_table.get(*base_type);
                }
                _ => break,
            }
        }
        let base_receiver_type = current_type.clone();

        // Extract method name and trait name from method_info
        let (method_name, trait_name) = if let Some(info) = func.method_info.clone() {
            (info.method_name.clone(), info.trait_name)
        } else {
            (func_name, None)
        };

        // Mark the *resolved* method target reachable directly from
        // `func.method_info`. That info was captured before newtype erasure
        // (Phase 9b), so it carries the real struct name; the receiver-type
        // dispatch below cannot recover it once the type is erased — e.g. an
        // `f32x4` struct field erases to its `v128` base, so `self.v.max(..)`
        // would be recorded as `v128::max` and the real `f32x4::max` dropped
        // as unreachable, failing WIR build. This is additive: DCE only adds
        // callees here, so trusting the resolved target cannot remove a real
        // function — it only guarantees the actual call target is kept.
        if let Some(info) = func.method_info.as_ref() {
            let resolved_id = FunctionId::Method(MethodName::new(
                func.module_source.clone(),
                info.fq_struct_name(),
                info.trait_name.clone(),
                info.method_name.clone(),
            ));
            self.analysis.callees.insert(resolved_id);
        }

        // If the receiver was a newtype (e.g., flags type), also mark
        // the newtype's own methods as reachable (e.g., Perms^Inspect::inspect).
        if let Some(newtype) = newtype_info {
            let method_id = FunctionId::Method(MethodName::new(
                self.type_table.def_module(newtype).clone(),
                FqTypeName::declared(self.type_table.defs(), newtype),
                trait_name.clone(),
                method_name.clone(),
            ));
            self.analysis.callees.insert(method_id);
        }

        match base_receiver_type {
            ResolvedType::Struct {
                ref def,
                ref type_args,
            } if !type_args.is_empty() => {
                let module_source = self.type_table.struct_head_module(*def);
                let name = &self.type_table.struct_mangled_name(*def, type_args);
                // Monomorphized struct method (e.g. `Pair<i32>::get`):
                // monomorphized functions live in the *using* module, so
                // route the callee id through `current_module`.
                let mangled_func_name = MethodName::format_local(
                    &FqTypeName::shape(module_source, name),
                    trait_name.as_ref(),
                    &method_name,
                );
                let callee_id = FunctionId::Free(FreeFunctionName::new(
                    self.current_module.clone(),
                    mangled_func_name,
                ));
                self.analysis.callees.insert(callee_id);
            }
            ResolvedType::Variant { def, type_args } if !type_args.is_empty() => {
                let name = self.type_table.decl_name(def).to_string();
                // Generic instance method (e.g.
                // `Option<i32>^Inspect::inspect`). Trait methods
                // need the trait name baked into the mangle so trait-
                // and inherent-name collisions stay separate.
                let type_arg_names: Vec<String> = type_args
                    .iter()
                    .map(|t| self.type_table.mangle_type_name(*t))
                    .collect();
                let mangled_func_name = if let Some(ref trait_n) = trait_name {
                    let generic_name = mangle_generic_name(&name, &type_arg_names);
                    mangle_local_trait_method(&generic_name, &trait_n.to_mangled(), &method_name)
                } else {
                    mangle_method_generic(&name, &type_arg_names, &method_name)
                };
                let callee_id = FunctionId::Free(FreeFunctionName::new(
                    self.current_module.clone(),
                    mangled_func_name,
                ));
                self.analysis.callees.insert(callee_id);
            }
            ResolvedType::Struct { def, .. } => {
                let module_source = self.type_table.struct_head_module(def).clone();
                // Non-monomorphized struct method.
                let method_id = FunctionId::Method(MethodName::new(
                    module_source.clone(),
                    self.type_table.fq_struct_head(def),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);

                // Also mark reachable using the FunctionRef's module source,
                // since trait impls may live in a different module than the type
                // (e.g., `impl Display for String` is in format.wado, not string.wado)
                let func_module = func.module_source.clone();
                if func_module != module_source
                    && let Some(info) = func.method_info.clone()
                {
                    let alt_method_id = FunctionId::Method(MethodName::new(
                        func_module,
                        info.fq_struct_name(),
                        info.trait_name.clone(),
                        info.method_name,
                    ));
                    self.analysis.callees.insert(alt_method_id);
                }
            }
            ResolvedType::Primitive(prim) => {
                // Trait/inherent methods on primitives (`i32^Ord::cmp`,
                // `char::is_ascii_space`, `42.to_string()`, …).
                if method_name == "to_string" {
                    add_to_string_callee(receiver_type, self.type_table, &mut self.analysis);
                }
                let method_id = FunctionId::Method(MethodName::new(
                    ModuleSource::of_primitive(prim),
                    FqTypeName::builtin(prim.as_str()),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Unit => {
                let method_id = FunctionId::Method(MethodName::new(
                    ModuleSource::primitive(),
                    FqTypeName::builtin(UNIT_TYPE_NAME),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Tuple(elems) => {
                let elements: Vec<FqTypeName> = elems
                    .iter()
                    .map(|t| self.type_table.fq_type_name(*t))
                    .collect();
                let method_id = FunctionId::Method(MethodName::new(
                    self.current_module.clone(),
                    FqTypeName::tuple(elements),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Resource { def, type_args } if !type_args.is_empty() => {
                let name = self.type_table.decl_name(def).to_string();
                // Generic resource method, e.g. `Future<T>^Inspect::inspect`.
                let resource_args: Vec<FqTypeName> = type_args
                    .iter()
                    .map(|t| self.type_table.fq_type_name(*t))
                    .collect();
                let method_id = FunctionId::Method(MethodName::new(
                    self.current_module.clone(),
                    FqTypeName::builtin(name.as_str()).with_args(resource_args),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Variant { def, .. } => {
                let module_source = self.type_table.def_module(def).clone();
                // Variant method, e.g. `Shape^Inspect::inspect`.
                let method_id = FunctionId::Method(MethodName::new(
                    module_source,
                    FqTypeName::declared(self.type_table.defs(), def),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Enum { def } => {
                let module_source = self.type_table.def_module(def).clone();
                // Enum method (user-defined or auto-derived trait impl).
                let method_id = FunctionId::Method(MethodName::new(
                    module_source,
                    FqTypeName::declared(self.type_table.defs(), def),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            ResolvedType::Function { .. } => {
                // A `fn(..)` method hangs off the type's own name, the same
                // spelling `synthesis::traits` registers its stub under.
                let method_id = FunctionId::Method(MethodName::new(
                    self.current_module.clone(),
                    self.type_table.fn_receiver_name(&base_receiver_type),
                    trait_name,
                    method_name,
                ));
                self.analysis.callees.insert(method_id);
            }
            _ => {}
        }
    }

    fn record_cm_raw_call(&mut self, target: &CmCallTarget) {
        // Only a CM import is tracked here; a canonical built-in has no
        // interface to attribute it to.
        let CmCallTarget::Import(function) = target else {
            return;
        };
        self.analysis.effect_calls.insert(function.clone());
    }

    fn record_closure_to_canonical(
        &mut self,
        functor_id: u32,
        target_fn_type: TypeId,
        closure_module: &ModuleSource,
    ) {
        // `$call` is always live: the canonical closure struct holds
        // a `ref.func` to it directly.
        let (call, inspect) = self
            .functors
            .get(&(closure_module.clone(), functor_id))
            .expect(
                "a functor whose closure a live body converts reaches its `$call`, so DCE keeps it",
            );
        self.analysis.callees.insert(call.name.clone());
        self.analysis.named.extend([call.id, inspect.id]);

        // A per-functor `$Closure_N^Inspect` impl only needs to stay alive
        // when its matching `fn(..)^Inspect` dispatch stub is reachable, so a
        // program that never prints a closure of that shape keeps neither it
        // nor its per-literal source-string constant. The gating set is derived
        // from the first reachable-set computation, so record a pending edge
        // for `apply_inspect_edges` to resolve later.
        if let ResolvedType::Function {
            params,
            return_type,
            ..
        } = self.type_table.get(target_fn_type)
        {
            self.analysis.pending_inspects.push(PendingInspectEdge {
                inspect: inspect.name.clone(),
                key: (params.len(), *return_type),
            });
        }
    }
}

impl DceWalker<'_> {
    /// An `Inspect` call on a function value: record its `(arity, return
    /// type)`. The receiver is `&Fn(...)`, possibly boxed by the boxing pass.
    fn record_inspect_signature(&mut self, recv_ty: TypeId, callee: &FunctionRef) {
        let Some(info) = &callee.method_info else {
            return;
        };
        if self.inspect.is_none()
            || info.trait_decl() != self.inspect
            || !is_fn_type_name(&info.base_struct_name())
        {
            return;
        }
        if let ResolvedType::Function {
            params,
            return_type,
            ..
        } = self
            .type_table
            .get(self.type_table.peel_spelled_refs(recv_ty))
        {
            self.analysis
                .inspect_signatures
                .insert((params.len(), *return_type));
        }
    }

    fn walk_body(&mut self, body: &Body) {
        body.for_each_reachable_node(|node| self.record_node(body, node));
    }

    fn record_node(&mut self, body: &Body, node: NodeRef) {
        match node {
            NodeRef::Stmt(s) => {
                // The `Let` binding's declared type is not visible from its
                // `value` (the value's `type_id` is the RHS type before coercion).
                if let StmtKind::Let { type_id, .. } = &body.stmts[s].kind {
                    self.add_type(*type_id);
                }
            }
            NodeRef::Expr(e) => {
                // Every expression has a result type that needs to stay alive.
                self.add_type(body.exprs[e].type_id);
                match &body.exprs[e].kind {
                    ExprKind::Call { func_id, args, .. } => {
                        self.analysis.named.insert(*func_id);
                        let callee = callee_descriptor(self.descriptors, *func_id);
                        // An element-copying builtin reaches its helper by the
                        // element type of its first operand's array, as WIR
                        // build reads it, not by a call edge.
                        if copies_array_elements(callee.intrinsic()) {
                            self.analysis.copied_elems.extend(copied_element(
                                self.type_table,
                                body,
                                args,
                            ));
                        }
                        match body.exprs[e].kind.as_method_call() {
                            Some((receiver, _, _)) => {
                                let recv_ty = body.operand_type(receiver);
                                self.record_inspect_signature(recv_ty, callee);
                                self.record_method_call(recv_ty, callee);
                            }
                            None => self.record_call(callee),
                        }
                    }
                    ExprKind::CmRawCall { target, .. } => self.record_cm_raw_call(target),
                    ExprKind::ClosureToCanonical {
                        functor_id,
                        target_fn_type,
                        closure_module,
                        ..
                    } => {
                        self.add_type(*target_fn_type);
                        self.record_closure_to_canonical(
                            *functor_id,
                            *target_fn_type,
                            closure_module,
                        );
                    }
                    ExprKind::GlobalVarGet {
                        module_source,
                        name,
                    } => {
                        self.analysis
                            .used_globals
                            .insert(global_key(module_source, name));
                    }
                    ExprKind::Cast { target_type, .. } => self.add_type(*target_type),
                    ExprKind::StructLiteral { struct_type, .. } => self.add_type(*struct_type),
                    ExprKind::VariantConstruct { variant_type, .. } => self.add_type(*variant_type),
                    ExprKind::VariantPayload { payload_type, .. } => self.add_type(*payload_type),
                    _ => {}
                }
            }
            NodeRef::Pat(p) => match &body.pats[p].kind {
                PatKind::Binding { type_id, .. } => self.add_type(*type_id),
                PatKind::Variant {
                    enum_type,
                    payload_type,
                    ..
                } => {
                    self.add_type(*enum_type);
                    self.add_type(*payload_type);
                }
                PatKind::Enum { enum_type, .. } => self.add_type(*enum_type),
                PatKind::Struct { struct_type, .. } => self.add_type(*struct_type),
                _ => {}
            },
            NodeRef::Block(_) => {}
        }
    }
}

/// Mark the `to_string` impl that lowering will dispatch
/// `receiver.to_string()` to. `impl i32`, `impl ()`, etc. live in
/// `core:prelude/primitive`; `String::to_string` is a no-op and needs
/// no call.
fn add_to_string_callee(type_id: TypeId, type_table: &TypeTable, analysis: &mut FunctionAnalysis) {
    match type_table.get(type_id) {
        ResolvedType::Primitive(prim) => {
            let method_id = FunctionId::Method(MethodName::new(
                ModuleSource::of_primitive(*prim),
                FqTypeName::builtin(prim.as_str()),
                None,
                "to_string".to_string(),
            ));
            analysis.callees.insert(method_id);
        }
        ResolvedType::Unit => {
            let method_id = FunctionId::Method(MethodName::new(
                ModuleSource::primitive(),
                FqTypeName::builtin(UNIT_TYPE_NAME),
                None,
                "to_string".to_string(),
            ));
            analysis.callees.insert(method_id);
        }
        _ => {}
    }
}

/// Worklist walk over `graph` from all of `roots` at once. A separate walk per
/// root would re-visit whatever the roots share.
fn compute_reachable(graph: &AnalysisGraph, roots: impl IntoIterator<Item = Target>) -> Reached {
    /// A target on the worklist, borrowing an extern's name from the graph or
    /// the roots rather than copying it per edge.
    enum Pending<'g> {
        Stored(usize),
        Extern(&'g FunctionId),
    }
    let roots: Vec<Target> = roots.into_iter().collect();
    let mut reachable = Reached::default();
    let mut externs: IndexSet<&FunctionId> = IndexSet::default();
    let mut worklist: Vec<Pending> = roots
        .iter()
        .map(|root| match root {
            Target::Stored(pos) => Pending::Stored(*pos),
            Target::Extern(id) => Pending::Extern(id),
        })
        .collect();
    while let Some(pending) = worklist.pop() {
        let pos = match pending {
            Pending::Extern(id) => {
                if externs.insert(id) {
                    reachable.insert(Target::Extern(Box::new(id.clone())));
                }
                continue;
            }
            Pending::Stored(pos) => pos,
        };
        if !reachable.insert(Target::Stored(pos)) {
            continue;
        }
        for callee in graph.callees(pos) {
            match callee {
                Ok(callee) if !reachable.contains(&Target::Stored(callee)) => {
                    worklist.push(Pending::Stored(callee));
                }
                Err(callee) if !externs.contains(callee) => worklist.push(Pending::Extern(callee)),
                _ => {}
            }
        }
    }
    reachable
}

/// Mark every function whose original position is **not** in
/// `reachable_positions` (computed by [`analyze_dce`]) as dead by clearing
/// its body. The function record stays in `project.functions` at its
/// original position, so `FuncId == position` holds for the whole pipeline
/// (`dce` never renumbers). A dead function then lingers as an inert bodyless record,
/// indistinguishable from an extern declaration: every body-iterating pass
/// and codegen already skip `body.is_none()`, and the type / global / string
/// reachability is filtered by reachable *position* (not body presence), so
/// clearing the body is behavior-preserving versus the old `retain` removal.
/// Returns the live functions the cleared bodies called, whose callers just
/// shrank.
pub fn remove_unreachable_functions(
    project: &mut NirPackage,
    reachable_positions: &IndexSet<usize>,
) -> IndexSet<FuncId> {
    // Dense `Vec<bool>` indexed by original position avoids hashing each
    // index against `reachable_positions` once per step.
    let mut keep = vec![false; project.functions.len()];
    for &pos in reachable_positions {
        if pos < keep.len() {
            keep[pos] = true;
        }
    }
    let mut orphaned = IndexSet::default();
    let mut retired = Vec::new();
    for (i, func_rc) in project.functions.iter().enumerate() {
        // A borrow counts as a write, so one already dead is left unborrowed:
        // the optimizer loop drops the unreachable every round, and a write
        // would make each `BodyMemo` re-derive it every time.
        if keep[i] || func_rc.borrow().is_dead {
            continue;
        }
        let mut func = func_rc.borrow_mut();
        func.is_dead = true;
        let Some(body) = func.body.take() else {
            continue;
        };
        body.for_each_reachable_node(|node| {
            if let NodeRef::Expr(e) = node
                && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
            {
                orphaned.insert(*func_id);
            }
        });
        let method = func
            .method_info
            .as_ref()
            .map(|m| retired_name(&m.method_name, i));
        retired.push((FuncId::new(i), retired_name(&func.name, i), method));
    }
    // A pass that finds a function by its name to reuse it, rather than mint
    // one, must not find a dead one: nothing would emit it. A live function
    // may then take the name.
    let merged = project.rename_functions(retired);
    assert!(
        merged.is_empty(),
        "a retired name is unique by its position"
    );
    orphaned.retain(|id| !project.functions[id.index()].borrow().is_dead);
    orphaned
}

impl DceAnalysis {
    fn empty() -> Self {
        Self {
            functions: IndexSet::default(),
            globals: IndexSet::default(),
            types: IndexSet::default(),
            structs: IndexSet::default(),
            struct_heads: IndexSet::default(),
            nominal_defs: IndexSet::default(),
        }
    }

    /// Rebuild the declaration views from the current `self.types`. Cheap
    /// relative to the alternative of `iter().any()` lookups — see
    /// [`populate_type_reachability`]'s Phase 2 comment.
    fn refresh_indexes(&mut self, type_table: &TypeTable) {
        self.structs.clear();
        self.struct_heads.clear();
        self.nominal_defs.clear();
        for &id in &self.types {
            // A dead local still declares its type as a struct instance, and
            // `wir_build` declares a Wasm local for it, so that spelling keeps
            // the struct too.
            if let Some(instance) = nir::struct_instance(id, type_table) {
                self.struct_heads.insert(instance.0);
                self.structs.insert(instance);
                continue;
            }
            match type_table.get(id) {
                ResolvedType::Variant { def, .. } | ResolvedType::Enum { def } => {
                    self.nominal_defs.insert(*def);
                }
                _ => {}
            }
        }
    }
}

/// Whether variant declaration `def` outlives its uses: `Option` does, whose
/// slots `optimize::sroa_variant_return` mints after the early DCE.
fn kept_past_use(def: DefId, type_table: &TypeTable) -> bool {
    type_table.compiler_item_def(CompilerItem::Option) == Some(def)
}

/// Populate `analysis.types` and the declaration views over it. A type is
/// reachable from any reachable function's signature, locals or expressions, or
/// any reachable global's initializer, closed transitively over struct fields
/// and variant payloads. Reads `analysis.functions` and `analysis.globals`, so
/// both must be populated first.
fn populate_type_reachability(
    project: &NirPackage,
    descriptors: &[FunctionRef],
    graph: &AnalysisGraph,
    analysis: &mut DceAnalysis,
) {
    // Always include the pre-interned builtin scalar types (`I8` .. `UNKNOWN`).
    // Anchored on the `TypeTable` constants rather than a literal `0..18` so
    // adding or removing a primitive can never silently desync the range.
    for id in TypeTable::I8.0..=TypeTable::UNKNOWN.0 {
        analysis.types.insert(TypeId(id));
    }

    // Always include BuiltinArray(U8) as it's fundamental for String operations
    // and used by codegen for internal operations (assert statements, etc.)
    // Find the TypeId for BuiltinArray(U8) in the type table
    {
        let type_table = project.type_table.borrow();
        for type_id in type_table.iter_type_ids() {
            if let ResolvedType::BuiltinArray(elem) = type_table.get(type_id)
                && *elem == TypeTable::U8
            {
                analysis.types.insert(type_id);
                break;
            }
        }
    }

    // Phase 1: Seed `analysis.types` from per-function facts (collected
    // by `DceWalker` during `build_analysis_graph`) and from reachable
    // globals' initializers + closure functor types. No function-body
    // re-walk — the per-function used-types set is already populated.
    {
        let type_table = project.type_table.borrow();
        let functors = &graph.functors;

        // Sum per-function used-types for reachable functions only.
        for &pos in &analysis.functions {
            if let Some(per_func) = graph.analyses.get(pos) {
                for &id in &per_func.used_types {
                    analysis.types.insert(id);
                }
            }
        }
        // The variant every scalarized return came from:
        // `optimize::sroa_variant_return` recognises its earlier work by that
        // type's layout, so the type and every declaration it names survive.
        for func_rc in &project.functions {
            if let Some(t) = func_rc.borrow().scalarized_from {
                analysis.types.insert(t);
            }
        }

        // Reachable globals' declared type + initializer types. At NIR
        // level non-constant initializers have already been extracted
        // into `$initialize_module` (see `lower::plan::globals`), so
        // each surviving `global.initializer` here is a constant
        // expression — DceWalker on it only walks the literal tree.
        for global in &project.globals {
            if !analysis
                .globals
                .contains(&global_key(&global.module_source, &global.name))
            {
                continue;
            }
            collect_type_transitive(global.ty, &type_table, &mut analysis.types);
            let mut walker =
                DceWalker::new(&type_table, &global.module_source, descriptors, functors);
            walker.walk_body(global.init.slot_expr().body());
            for id in walker.analysis.used_types {
                analysis.types.insert(id);
            }
        }

        // A reachable `$call` keeps live every type `register_closure_wrappers`
        // reads: the functor's struct / ref types for the wrapper's `ref.cast`,
        // and the canonical signature for its external type. A pass reshaping
        // `$call` (DAE, `sroa_param`) can drop every other NIR-side mention of
        // each, and specialization can leave no `ClosureToCanonical` naming it.
        // Compare by pointer identity — `functor.call_method` and the matching
        // `project.functions[i]` are the same `Arc`.
        let surviving_ptrs: IndexSet<*const _> = project
            .functions
            .iter()
            .enumerate()
            .filter(|(pos, _)| analysis.functions.contains(pos))
            .map(|(_, rc)| Arc::as_ptr(rc))
            .collect();
        for functor in &project.closure_functors {
            let cm_ptr = Arc::as_ptr(&functor.call_method);
            if surviving_ptrs.contains(&cm_ptr) {
                let params = functor.canonical_user_params.iter().map(|&(_, ty)| ty);
                analysis.types.extend(
                    [functor.struct_type_id, functor.ref_type_id]
                        .into_iter()
                        .chain(params)
                        .chain([functor.canonical_return]),
                );
            }
        }
    }

    // Phase 2: Transitive closure - include struct fields, variant payloads, and type dependencies
    let instance_payloads = variant_instance_payloads(project);

    let mut changed = true;
    while changed {
        changed = false;
        let before_len = analysis.types.len();

        let type_table = project.type_table.borrow();

        // Rebuild the declaration indexes so the struct/variant checks
        // below are O(1) hash probes instead of O(N) `iter().any()`
        // scans. Without this the loop is O(S × N) per iteration —
        // ~2M `type_table.get`s/iter on a 900-struct / 2200-type
        // Gale-generated parser, dominating the whole DCE pass.
        analysis.refresh_indexes(&type_table);

        // A struct that survives the sweep keeps its field types.
        for tir_struct in &project.structs {
            if analysis.keeps_struct(tir_struct) {
                for field in &tir_struct.fields {
                    collect_type_transitive(field.type_id, &type_table, &mut analysis.types);
                }
                // Monomorphization type args are used by WIR for name mangling
                if let Some(info) = &tir_struct.monomorph_info {
                    for &ta in &info.impl_type_args {
                        collect_type_transitive(ta, &type_table, &mut analysis.types);
                    }
                    for &ta in &info.method_type_args {
                        collect_type_transitive(ta, &type_table, &mut analysis.types);
                    }
                }
            }
        }

        // Same predicate as above but for variants: the base type, any
        // instance of the declaration, or a declaration kept past
        // its last use keeps payloads alive. The same predicate gates the
        // `project.variants` retain in `remove_unreachable_types`.
        for variant in &project.variants {
            if analysis.nominal_defs.contains(&variant.def)
                || kept_past_use(variant.def, &type_table)
            {
                for case in &variant.cases {
                    collect_type_transitive(case.payload, &type_table, &mut analysis.types);
                }
            }
        }
        for (instance, payloads) in &instance_payloads {
            if analysis.types.contains(instance) {
                for &payload in payloads {
                    collect_type_transitive(payload, &type_table, &mut analysis.types);
                }
            }
        }

        // Collect type dependencies (array elements, option inner, etc.)
        let current_types: Vec<TypeId> = analysis.types.iter().copied().collect();
        for type_id in current_types {
            collect_type_dependencies(type_id, &type_table, &mut analysis.types);
        }

        drop(type_table);

        if analysis.types.len() > before_len {
            changed = true;
        }
    }

    // Final index refresh so downstream consumers (e.g. the retain
    // calls in `remove_unreachable_types`) see indexes matching the
    // converged `analysis.types` rather than the second-to-last snapshot.
    {
        let type_table = project.type_table.borrow();
        analysis.refresh_indexes(&type_table);
    }
}

/// Each concrete instance of a generic variant, with its case payloads as WIR
/// lowers the instance with them. A reachable instance keeps these, where the
/// declaration's own payloads name only its type parameters.
fn variant_instance_payloads(project: &NirPackage) -> Vec<(TypeId, Vec<TypeId>)> {
    let instances: Vec<(TypeId, DefId, Vec<TypeId>)> = {
        let type_table = project.type_table.borrow();
        type_table
            .iter_type_ids()
            .filter_map(|id| {
                let ResolvedType::Variant { def, type_args } = type_table.get(id) else {
                    return None;
                };
                let concrete = !type_args.is_empty()
                    && !type_args
                        .iter()
                        .any(|&arg| type_table.contains_type_param(arg));
                concrete.then(|| (id, *def, type_args.clone()))
            })
            .collect()
    };
    instances
        .into_iter()
        .filter_map(|(id, def, type_args)| {
            let cases = project.variant_cases(def, &type_args)?;
            Some((id, cases.into_iter().map(|(_, payload)| payload).collect()))
        })
        .collect()
}

/// Add a type and its dependencies to the reachable set
fn collect_type_transitive(
    type_id: TypeId,
    type_table: &TypeTable,
    reachable: &mut IndexSet<TypeId>,
) {
    if reachable.contains(&type_id) {
        return;
    }
    reachable.insert(type_id);
    collect_type_dependencies(type_id, type_table, reachable);
}

/// Collect direct type dependencies (struct fields, array elements, etc.)
fn collect_type_dependencies(
    type_id: TypeId,
    type_table: &TypeTable,
    reachable: &mut IndexSet<TypeId>,
) {
    // A slot of this type holds it in a box, which only WIR names.
    if let Some(wrapper) = type_table.slot_box(type_id) {
        collect_type_transitive(wrapper, type_table, reachable);
    }
    match type_table.get(type_id) {
        ResolvedType::BuiltinArray(inner)
        | ResolvedType::Ref(inner)
        | ResolvedType::MutRef(inner) => {
            collect_type_transitive(*inner, type_table, reachable);
        }
        ResolvedType::Function {
            params,
            return_type,
            ..
        } => {
            for param in params {
                collect_type_transitive(*param, type_table, reachable);
            }
            collect_type_transitive(*return_type, type_table, reachable);
        }
        ResolvedType::Struct { type_args, .. }
        | ResolvedType::Resource { type_args, .. }
        | ResolvedType::Variant { type_args, .. }
        | ResolvedType::Tuple(type_args) => {
            for arg in type_args {
                collect_type_transitive(*arg, type_table, reachable);
            }
        }
        // An associated-type projection (`I::Item`) depends on the
        // parameter it projects from. Without following `param_id`, a
        // surviving projection (e.g. a field type of a retained generic
        // template) would dangle when the parameter type is pruned,
        // crashing later name-mangling.
        ResolvedType::AssocTypeProjection {
            param_id,
            args,
            trait_args,
            ..
        } => {
            collect_type_transitive(*param_id, type_table, reachable);
            for arg in projection_arguments(args, trait_args) {
                collect_type_transitive(arg, type_table, reachable);
            }
        }

        // Leaf types - no dependencies
        ResolvedType::Primitive(_)
        | ResolvedType::Unit
        | ResolvedType::Never
        | ResolvedType::Unknown
        | ResolvedType::Error
        | ResolvedType::Enum { .. }
        | ResolvedType::TypeParam { .. }
        | ResolvedType::AssocParam { .. }
        | ResolvedType::TypePack { .. }
        | ResolvedType::PackElement { .. } => {}
        ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
            panic!("{var} reached DCE")
        }

        // Newtype: collect dependency on base type
        ResolvedType::Newtype { base_type, .. } => {
            collect_type_transitive(*base_type, type_table, reachable);
        }
        // Flags: depends on u32 (always reachable, no-op)
        ResolvedType::Flags { .. } => {}
    }
}

/// Remove unreachable types from the project's `TypeTable` and module definitions.
///
/// `analysis` is precomputed by [`analyze_dce`] — this function only
/// retains entries matching its precomputed indexes.
pub fn remove_unreachable_types(project: &mut NirPackage, analysis: &DceAnalysis) {
    project.structs.retain(|s| analysis.keeps_struct(s));
    let type_table = project.type_table.borrow();
    project
        .variants
        .retain(|v| analysis.nominal_defs.contains(&v.def) || kept_past_use(v.def, &type_table));
    drop(type_table);
    project
        .enums
        .retain(|e| analysis.nominal_defs.contains(&e.def));

    // Remove unreachable entries from the shared TypeTable.
    // This ensures that subsequent phases (WIR type registration, codegen) do not
    // emit types that are no longer referenced by any surviving function.
    project.type_table.borrow_mut().retain(&analysis.types);
}

// ──────────────────────────────────────────────────────────────────────────────
// Global variable DCE
// ──────────────────────────────────────────────────────────────────────────────

/// Every statement id reachable from the body root. The arena keeps the nodes an
/// in-place rewrite displaced, and one nothing refers to never runs.
fn reachable_stmt_ids(body: &Body) -> Vec<StmtId> {
    let mut out = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node {
            out.push(s);
        }
    });
    out
}

/// Locals some reachable node mentions, skeleton and value pool alike. A
/// binding absent here is never read: an assignment target, a reference and a
/// capture all mention their local, so the census over-approximates and only
/// ever keeps a statement alive.
fn mentioned_locals(body: &Body) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    for e in reachable_exprs(body) {
        if let ExprKind::Local { index, .. } = &body.exprs[e].kind {
            out.insert(*index);
        }
    }
    promoted_local_reads(body, &mut out);
    out
}

/// The `GlobalVarGet`s in `expr`'s subtree, and the ids that read them.
fn global_reads_in(body: &Body, expr: ExprId) -> Vec<(ExprId, (String, String))> {
    struct Collect(Vec<(ExprId, (String, String))>);
    impl NirRefVisitor for Collect {
        fn visit_node(&mut self, body: &Body, node: NodeRef) {
            if let NodeRef::Expr(e) = node
                && let ExprKind::GlobalVarGet {
                    module_source,
                    name,
                } = &body.exprs[e].kind
            {
                self.0.push((e, global_key(module_source, name)));
            }
            self.walk_node(body, node);
        }
    }
    let mut collect = Collect(Vec::new());
    NirRefVisitor::visit_node(&mut collect, body, NodeRef::Expr(expr));
    collect.0
}

/// Whether the pass may delete `value` outright — no observable effect, and no
/// trap, since a trap is observable too.
///
/// The expression predicate answers first, with its typed refinement, for a
/// literal aggregate. Failing that the tree is walked: it refuses every call on
/// sight, while the initializer globalization hoists for a reflect member walk
/// *is* a call, so each one is answered by `calls`: its callee's summary, less a
/// trap a proof for that call rules out.
pub(super) fn deletable_value(
    body: &Body,
    value: Operand,
    types: &TypeTable,
    calls: CallFacts,
) -> bool {
    if is_pure_nontrapping_operand_typed(body, value, Some(types)) {
        return true;
    }
    let Some(root) = value.as_expr() else {
        return false;
    };
    body.find_in_nodes_under(NodeRef::Expr(root), |node| match node {
        _ if operand_values_may_trap(body, node) => Some(()),
        NodeRef::Expr(id) => match &body.exprs[id].kind {
            // A hint goes with the code containing it, but `cold_path();` on
            // its own is what it marks.
            ExprKind::Call { func_id, .. } => {
                let effect = calls.call(id, *func_id);
                let deletable = if id == root {
                    effect.is_deletable()
                } else {
                    effect.is_unobservable()
                };
                (!deletable).then_some(())
            }
            ExprKind::GlobalVarSet { .. }
            | ExprKind::Assign { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::CmRawCall { .. } => Some(()),
            _ => expr_node_may_trap(body, id).then_some(()),
        },
        // A block statement that is not a binding or a discarded value
        // leaves the region, and deleting it would take the exit with it.
        NodeRef::Stmt(s) => {
            (!matches!(body.stmts[s].kind, StmtKind::Let { .. } | StmtKind::Expr(_))).then_some(())
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => None,
    })
    .is_none()
}

fn lazy_guard_global(
    body: &Body,
    stmt: StmtId,
    descriptors: &[FunctionRef],
    types: &TypeTable,
    calls: CallFacts,
) -> Option<(ExprId, (String, String), Operand)> {
    let StmtKind::If {
        condition,
        then_block,
        else_block: None,
    } = &body.stmts[stmt].kind
    else {
        return None;
    };
    let ExprKind::Call { func_id, args, .. } = &body.exprs[condition.as_expr()?].kind else {
        return None;
    };
    let callee = callee_descriptor(descriptors, *func_id);
    if !callee.is_builtin_named("is_uninitialized") {
        return None;
    }
    let [arg] = &args[..] else {
        return None;
    };
    let read = arg.expr.as_expr()?;
    let ExprKind::GlobalVarGet {
        module_source,
        name,
    } = &body.exprs[read].kind
    else {
        return None;
    };
    let [only] = body.blocks[*then_block].stmts.as_slice() else {
        return None;
    };
    let StmtKind::Expr(Operand::Expr(set)) = &body.stmts[*only].kind else {
        return None;
    };
    let ExprKind::GlobalVarSet {
        module_source: set_module,
        name: set_name,
        value,
    } = &body.exprs[*set].kind
    else {
        return None;
    };
    if set_module != module_source || set_name != name {
        return None;
    }
    // Dropping the guard drops the value it stores, so a value whose trap the
    // program is entitled to is not a guard this pass may take.
    if !deletable_value(body, *value, types, calls) {
        return None;
    }
    Some((read, global_key(module_source, name), *value))
}

struct GlobalGuards<'a> {
    descriptors: &'a [FunctionRef],
    types: &'a TypeTable,
    inert_functions: IndexSet<FuncId>,
}

impl GlobalGuards<'_> {
    /// Whether `value` does nothing observable: a value this pass may delete,
    /// or a call to a function whose whole body is such work.
    fn inert_value(&self, body: &Body, value: Operand, calls: CallFacts) -> bool {
        if deletable_value(body, value, self.types, calls) {
            return true;
        }
        let Some(expr) = value.as_expr() else {
            return false;
        };
        let ExprKind::Call { func_id, args, .. } = &body.exprs[expr].kind else {
            return false;
        };
        (self.inert_functions.contains(func_id) || calls.call(expr, *func_id).is_unobservable())
            && args
                .iter()
                .all(|arg| deletable_value(body, arg.expr, self.types, calls))
    }

    /// Whether `stmt` binds a local nothing mentions to a value the pass may
    /// delete — a binding that computes something and drops it. A trap is an
    /// observable effect, so a trapping value keeps the binding alive even
    /// though nobody reads it.
    fn dead_binding(
        &self,
        body: &Body,
        stmt: StmtId,
        mentioned: &IndexSet<u32>,
        calls: CallFacts,
    ) -> Option<ExprId> {
        let StmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &body.stmts[stmt].kind
        else {
            return None;
        };
        if mentioned.contains(local_index) {
            return None;
        }
        let expr = value.as_expr()?;
        deletable_value(body, *value, self.types, calls).then_some(expr)
    }

    fn inert_body(&self, body: &Body, calls: CallFacts) -> bool {
        body.blocks[body.root()]
            .stmts
            .iter()
            .all(|s| match body.stmts[*s].kind {
                StmtKind::Expr(value)
                | StmtKind::Let {
                    value: Some(value), ..
                }
                | StmtKind::Return { value: Some(value) } => self.inert_value(body, value, calls),
                StmtKind::Let { value: None, .. } | StmtKind::Return { value: None } => true,
                _ => false,
            })
    }

    fn find(
        &self,
        body: &Body,
        stmt: StmtId,
        calls: CallFacts,
    ) -> Option<(ExprId, (String, String), Operand)> {
        lazy_guard_global(body, stmt, self.descriptors, self.types, calls)
            .or_else(|| self.once_guard(body, stmt, calls))
    }

    /// `L: { if flag { break L; } inert_work(); flag = value; }` observes
    /// nothing when no other read observes the flag. Calls must terminate too.
    fn once_guard(
        &self,
        body: &Body,
        stmt: StmtId,
        calls: CallFacts,
    ) -> Option<(ExprId, (String, String), Operand)> {
        let (label, block) = match &body.stmts[stmt].kind {
            StmtKind::LabeledBlock { label, block, .. } => (label, *block),
            StmtKind::Expr(Operand::Expr(e)) if body.exprs[*e].type_id == TypeTable::UNIT => {
                let ExprKind::LabeledBlock { label, block, .. } = &body.exprs[*e].kind else {
                    return None;
                };
                (label, *block)
            }
            _ => return None,
        };
        let (first, rest) = body.blocks[block].stmts.split_first()?;
        let StmtKind::If {
            condition,
            then_block,
            else_block: None,
        } = body.stmts[*first].kind
        else {
            return None;
        };
        let read = condition.as_expr()?;
        let ExprKind::GlobalVarGet {
            module_source,
            name,
        } = &body.exprs[read].kind
        else {
            return None;
        };
        let [exit] = body.blocks[then_block].stmts.as_slice() else {
            return None;
        };
        if !matches!(&body.stmts[*exit].kind,
            StmtKind::Break { label: Some(target), value: None } if target == label)
        {
            return None;
        }
        let (last, work) = rest.split_last()?;
        let StmtKind::Expr(Operand::Expr(set)) = body.stmts[*last].kind else {
            return None;
        };
        let ExprKind::GlobalVarSet {
            module_source: set_module,
            name: set_name,
            value,
        } = &body.exprs[set].kind
        else {
            return None;
        };
        if set_module != module_source || set_name != name || !self.inert_value(body, *value, calls)
        {
            return None;
        }
        if !work.iter().all(|s| match body.stmts[*s].kind {
            StmtKind::Expr(value)
            | StmtKind::Let {
                value: Some(value), ..
            } => self.inert_value(body, value, calls),
            StmtKind::Let { value: None, .. } => true,
            _ => false,
        }) {
            return None;
        }
        Some((read, global_key(module_source, name), *value))
    }
}

/// The callees `GlobalGuards::inert_body` asks the inert set about: each root
/// statement whose value is a call.
fn root_callees(body: &Body) -> Vec<FuncId> {
    body.blocks[body.root()]
        .stmts
        .iter()
        .filter_map(|s| match body.stmts[*s].kind {
            StmtKind::Expr(value)
            | StmtKind::Let {
                value: Some(value), ..
            }
            | StmtKind::Return { value: Some(value) } => value.as_expr(),
            _ => None,
        })
        .filter_map(|e| match &body.exprs[e].kind {
            ExprKind::Call { func_id, .. } => Some(*func_id),
            _ => None,
        })
        .collect()
}

/// Un-hoist a constant globalization hoisted for nobody: the folds that run
/// after globalization can take every reader with them, leaving a global that
/// holds its whole initializer in the binary for no observer. The
/// `is_uninitialized` guard and a read bound to an unmentioned local do not
/// count as observing, provided the value is a `deletable_value`.
///
/// Answers whether any body changed, so a caller holding `summaries` knows
/// whether they still describe the IR.
pub(super) fn unhoist_unobserved_globals(
    project: &mut NirPackage,
    cache: &mut DescriptorCache,
    summaries: &FnSummaries,
    exec: &Executor,
) -> bool {
    let descriptors = cache.descriptors(project);
    let type_table = project.type_table.clone();
    let types = type_table.borrow();
    let functions = &project.functions;
    let mut guards = GlobalGuards {
        descriptors,
        types: &types,
        inert_functions: IndexSet::default(),
    };
    // `inert_body` only gains answers as the set grows, so adding a round's
    // findings together reaches the same fixed point as adding them one by one.
    // A body's answer waits only on what its root statements call, so a round
    // asks again just the callers of what the last one found.
    let waits_on = exec.map_indices(functions.len(), |i| {
        functions[i]
            .borrow()
            .body
            .as_ref()
            .map(root_callees)
            .unwrap_or_default()
    });
    let mut waiters: IndexMap<FuncId, Vec<usize>> = IndexMap::default();
    for (i, callees) in waits_on.into_iter().enumerate() {
        for callee in callees {
            waiters.entry(callee).or_default().push(i);
        }
    }
    let mut asked: Vec<usize> = (0..functions.len()).collect();
    loop {
        let fresh = exec.filter_map(&asked, |&i| {
            let func = functions[i].borrow();
            let (Some(id), Some(body)) = (func.id, &func.body) else {
                return None;
            };
            (!guards.inert_functions.contains(&id) && guards.inert_body(body, summaries.of_body(i)))
                .then_some(id)
        });
        if fresh.is_empty() {
            break;
        }
        asked = fresh
            .iter()
            .filter_map(|id| waiters.get(id))
            .flatten()
            .copied()
            .collect();
        asked.sort_unstable();
        asked.dedup();
        guards.inert_functions.extend(fresh);
    }
    let census = exec.map_indices(functions.len(), |i| {
        let func = functions[i].borrow();
        let calls = summaries.of_body(i);
        let mut guarded: Vec<(String, String)> = Vec::new();
        let mut observed: Vec<(String, String)> = Vec::new();
        let Some(body) = func.body.as_ref() else {
            return (guarded, observed);
        };
        let mentioned = mentioned_locals(body);
        let mut unobserving: IndexSet<ExprId> = IndexSet::default();
        for stmt in reachable_stmt_ids(body) {
            if let Some((read, key, _)) = guards.find(body, stmt, calls) {
                guarded.push(key);
                unobserving.insert(read);
            }
            if let Some(value) = guards.dead_binding(body, stmt, &mentioned, calls) {
                unobserving.extend(global_reads_in(body, value).into_iter().map(|(e, _)| e));
            }
        }
        for e in reachable_exprs(body) {
            if let ExprKind::GlobalVarGet {
                module_source,
                name,
            } = &body.exprs[e].kind
                && !unobserving.contains(&e)
            {
                observed.push(global_key(module_source, name));
            }
        }
        (guarded, observed)
    });
    let mut guarded: IndexSet<(String, String)> = IndexSet::default();
    let mut observed: IndexSet<(String, String)> = IndexSet::default();
    for (g, o) in census {
        guarded.extend(g);
        observed.extend(o);
    }
    let unobserved: IndexSet<(String, String)> = guarded.difference(&observed).cloned().collect();
    if unobserved.is_empty() {
        return false;
    }
    exec.for_each_index(functions.len(), |i| {
        let mut func = functions[i].borrow_mut();
        let calls = summaries.of_body(i);
        if let Some(body) = func.body.as_mut() {
            let mentioned = mentioned_locals(body);
            for block in reachable_block_ids(body) {
                drop_unobserved_stmts(body, block, &unobserved, &mentioned, &guards, calls);
            }
            debug_assert!(
                !reads_any_global(body, &unobserved),
                "[NIR] unhoist_unobserved_globals: a global lost its store while a \
                 read of it survived"
            );
        }
    });
    true
}

/// Whether a reachable expression still reads one of `globals`. The pass drops
/// each one's guard and store, so a surviving read would see the uninitialized
/// slot.
fn reads_any_global(body: &Body, globals: &IndexSet<(String, String)>) -> bool {
    reachable_exprs(body)
        .into_iter()
        .any(|e| match &body.exprs[e].kind {
            ExprKind::GlobalVarGet {
                module_source,
                name,
            } => globals.contains(&global_key(module_source, name)),
            _ => false,
        })
}

/// Every block reachable from the body root. The drop below must see the same
/// statements the census above classified — an expression-position block among
/// them, which is where inlining leaves a guard — or a read it counted as
/// non-observing outlives the store it was counted against.
fn reachable_block_ids(body: &Body) -> Vec<BlockId> {
    let mut out = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Block(b) = node {
            out.push(b);
        }
    });
    out
}

fn drop_unobserved_stmts(
    body: &mut Body,
    block: BlockId,
    unobserved: &IndexSet<(String, String)>,
    mentioned: &IndexSet<u32>,
    guards: &GlobalGuards,
    calls: CallFacts,
) {
    let old = std::mem::take(&mut body.blocks[block].stmts);
    let mut kept: Vec<StmtId> = Vec::with_capacity(old.len());
    for s in old {
        let is_guard = guards
            .find(body, s, calls)
            .is_some_and(|(_, key, _)| unobserved.contains(&key));
        let is_dead_read = guards
            .dead_binding(body, s, mentioned, calls)
            .is_some_and(|value| {
                global_reads_in(body, value)
                    .iter()
                    .any(|(_, key)| unobserved.contains(key))
            });
        if !is_guard && !is_dead_read {
            kept.push(s);
        }
    }
    body.blocks[block].stmts = kept;
}

/// How DCE names a global: its module path and its name.
fn global_key(module_source: &ModuleSource, name: &str) -> (String, String) {
    (module_source.to_string(), name.to_string())
}

/// Drop a global that only feeds itself. Installing a handler saves the
/// effect's dispatch global, links the saved value into the record it installs
/// over it, and restores it, so where no operation is performed every read of
/// the global flows back into a store to it. Those reads go with the stores
/// they feed and the `let`s carrying them in between, and the analysis that
/// follows drops the global, the record and the handler's methods.
///
/// Answers whether any body changed, as [`unhoist_unobserved_globals`] does.
pub(super) fn drop_self_feeding_globals(
    project: &mut NirPackage,
    summaries: &FnSummaries,
    exec: &Executor,
) -> bool {
    let functions = &project.functions;
    let accesses = exec.map(functions, |func| {
        let func = func.borrow();
        let Some(body) = func.body.as_ref() else {
            return Vec::new();
        };
        reachable_nodes(body)
            .into_iter()
            .filter_map(|node| {
                let NodeRef::Expr(e) = node else {
                    return None;
                };
                match &body.exprs[e].kind {
                    ExprKind::GlobalVarGet {
                        module_source,
                        name,
                    } => Some((global_key(module_source, name), Access::Read)),
                    ExprKind::GlobalVarSet {
                        module_source,
                        name,
                        ..
                    } => Some((global_key(module_source, name), Access::Write)),
                    _ => None,
                }
            })
            .collect()
    });
    let mut readers: IndexMap<(String, String), IndexSet<usize>> = IndexMap::default();
    let mut writers: IndexMap<(String, String), IndexSet<usize>> = IndexMap::default();
    for (i, found) in accesses.into_iter().enumerate() {
        for (key, access) in found {
            let by = match access {
                Access::Read => &mut readers,
                Access::Write => &mut writers,
            };
            by.entry(key).or_default().insert(i);
        }
    }
    let mut candidates: IndexSet<(String, String)> = readers
        .iter()
        .filter(|(key, read_in)| writers.get(*key).is_some_and(|w| read_in.is_subset(w)))
        .map(|(key, _)| key.clone())
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let scope: IndexSet<usize> = candidates
        .iter()
        .flat_map(|key| readers[key].iter().copied())
        .collect();

    let type_table = project.type_table.clone();
    let types = type_table.borrow();
    let scope: Vec<usize> = scope.into_iter().collect();
    let mut carried_by: Vec<(usize, IndexSet<u32>)> = {
        let (types, candidates): (&TypeTable, _) = (&types, &candidates);
        exec.map(&scope, |&i| {
            let func = functions[i].borrow();
            let body = func.body.as_ref().expect("a reader has a body");
            (i, carriers(body, candidates, types, summaries.of_body(i)))
        })
    };
    // Dropping a global drops the stores to it, which shrinks the regions the
    // remaining candidates and carriers were checked against, so both shrink
    // together until neither does.
    loop {
        let observed_by = {
            let (types, candidates): (&TypeTable, _) = (&types, &candidates);
            exec.map_mut(&mut carried_by, |(i, carried)| {
                let func = functions[*i].borrow();
                let body = func.body.as_ref().expect("a reader has a body");
                let calls = summaries.of_body(*i);
                loop {
                    let regions = feeding_regions(body, candidates, carried, types, calls);
                    let outside = mentions_outside(body, NodeRef::Block(body.root()), &regions);
                    let before = carried.len();
                    carried.retain(|local| !outside.locals.contains(local));
                    if carried.len() == before {
                        break outside
                            .reads
                            .intersection(candidates)
                            .cloned()
                            .collect::<Vec<_>>();
                    }
                }
            })
        };
        let observed: IndexSet<(String, String)> = observed_by.into_iter().flatten().collect();
        if observed.is_empty() {
            break;
        }
        candidates.retain(|key| !observed.contains(key));
        if candidates.is_empty() {
            return false;
        }
    }
    let carriers: IndexMap<usize, IndexSet<u32>> = carried_by.into_iter().collect();

    let kept: IndexSet<(String, String)> = project
        .globals
        .iter()
        .map(|g| global_key(&g.module_source, &g.name))
        .filter(|key| !candidates.contains(key))
        .collect();
    let touched: IndexSet<usize> = carriers
        .keys()
        .copied()
        .chain(
            candidates
                .iter()
                .flat_map(|key| writers[key].iter().copied()),
        )
        .collect();
    for i in touched {
        let mut func = project.functions[i].borrow_mut();
        let body = func.body.as_mut().expect("a reader or writer has a body");
        let calls = summaries.of_body(i);
        if let Some(carried) = carriers.get(&i) {
            for block in reachable_block_ids(body) {
                let stmts = std::mem::take(&mut body.blocks[block].stmts);
                body.blocks[block].stmts = stmts
                    .into_iter()
                    .filter(|&s| {
                        !matches!(body.stmts[s].kind,
                        StmtKind::Let { local_index, .. } if carried.contains(&local_index))
                    })
                    .collect();
            }
        }
        let root = body.root();
        remove_dead_global_sets(body, NodeRef::Block(root), &kept, &types, calls);
        debug_assert!(
            !reads_any_global(body, &candidates),
            "[NIR] drop_self_feeding_globals: a read outlived the stores it fed"
        );
    }
    true
}

enum Access {
    Read,
    Write,
}

/// The locals every reachable `let` of which binds a value the pass may delete
/// and reads a candidate, directly or through another such local. A `let`
/// reading none carries no candidate into a store, and seeding one would cost
/// the fixed point a walk of the body per link of its chain.
fn carriers(
    body: &Body,
    candidates: &IndexSet<(String, String)>,
    types: &TypeTable,
    calls: CallFacts,
) -> IndexSet<u32> {
    let no_regions = IndexSet::default();
    let mut deletable: IndexMap<u32, Mentions> = IndexMap::default();
    let mut kept: IndexSet<u32> = IndexSet::default();
    for s in reachable_stmt_ids(body) {
        if let StmtKind::Let {
            local_index, value, ..
        } = body.stmts[s].kind
        {
            if value.is_none_or(|value| deletable_value(body, value, types, calls)) {
                let found = mentions_outside(body, NodeRef::Stmt(s), &no_regions);
                let mentions = deletable.entry(local_index).or_default();
                mentions.locals.extend(found.locals);
                mentions.reads.extend(found.reads);
            } else {
                kept.insert(local_index);
            }
        }
    }
    deletable.retain(|local, _| !kept.contains(local));
    let mut carried: IndexSet<u32> = IndexSet::default();
    loop {
        let before = carried.len();
        for (local, mentions) in &deletable {
            if !mentions.reads.is_disjoint(candidates) || !mentions.locals.is_disjoint(&carried) {
                carried.insert(*local);
            }
        }
        if carried.len() == before {
            return carried;
        }
    }
}

/// The subtrees the pass would delete: each store to a candidate whose value
/// may go with it, and each `let` of a carrier.
fn feeding_regions(
    body: &Body,
    candidates: &IndexSet<(String, String)>,
    carried: &IndexSet<u32>,
    types: &TypeTable,
    calls: CallFacts,
) -> IndexSet<NodeRef> {
    let mut regions: IndexSet<NodeRef> = IndexSet::default();
    for s in reachable_stmt_ids(body) {
        if let StmtKind::Let { local_index, .. } = body.stmts[s].kind
            && carried.contains(&local_index)
        {
            regions.insert(NodeRef::Stmt(s));
        }
    }
    for e in reachable_exprs(body) {
        if let ExprKind::GlobalVarSet {
            module_source,
            name,
            value,
        } = &body.exprs[e].kind
            && candidates.contains(&global_key(module_source, name))
            && deletable_value(body, *value, types, calls)
        {
            regions.insert(NodeRef::Expr(e));
        }
    }
    regions
}

/// The locals and globals `root`'s subtree mentions outside `regions`, skeleton
/// and value pool alike.
#[derive(Default)]
struct Mentions {
    locals: IndexSet<u32>,
    reads: IndexSet<(String, String)>,
}

fn mentions_outside(body: &Body, root: NodeRef, regions: &IndexSet<NodeRef>) -> Mentions {
    struct Outside<'a> {
        regions: &'a IndexSet<NodeRef>,
        mentions: Mentions,
        seen_locals: IndexSet<ValueId>,
    }
    impl NirRefVisitor for Outside<'_> {
        fn visit_node(&mut self, body: &Body, node: NodeRef) {
            if self.regions.contains(&node) {
                return;
            }
            let Self {
                mentions: Mentions { locals, reads },
                seen_locals,
                ..
            } = self;
            if let NodeRef::Expr(e) = node {
                match &body.exprs[e].kind {
                    ExprKind::Local { index, .. } => {
                        locals.insert(*index);
                    }
                    ExprKind::GlobalVarGet {
                        module_source,
                        name,
                    } => {
                        reads.insert(global_key(module_source, name));
                    }
                    _ => {}
                }
            }
            body.for_each_operand(node, |op| {
                if let Some(v) = op.as_value() {
                    body.values.for_each_opaque_local(v, seen_locals, |idx, _| {
                        locals.insert(idx);
                    });
                }
            });
            self.walk_node(body, node);
        }
    }
    let mut outside = Outside {
        regions,
        mentions: Mentions::default(),
        seen_locals: IndexSet::default(),
    };
    outside.visit_node(body, root);
    outside.mentions
}

/// Union every `(module_key, global_name)` pair read by some reachable
/// function. Reads come from the per-function index built once by
/// [`build_analysis_graph`]'s [`DceWalker`] walk; functions not in
/// `reachable_functions` are skipped since they'll be removed by
/// `remove_unreachable_functions`.
fn compute_global_reachability(
    graph: &AnalysisGraph,
    reachable_functions: &IndexSet<usize>,
) -> IndexSet<(String, String)> {
    let mut used_globals: IndexSet<(String, String)> = IndexSet::default();
    for &pos in reachable_functions {
        if let Some(per_func) = graph.analyses.get(pos) {
            for entry in &per_func.used_globals {
                used_globals.insert(entry.clone());
            }
        }
    }
    used_globals
}

/// Retain only globals whose `(module_key, name)` is in
/// `used_globals` (computed by [`analyze_dce`]), then strip every
/// `GlobalVarSet` for a dead global from surviving function bodies
/// (covers both the original `$initialize_module` and any inlined
/// copies).
///
/// Whether a global's initializer runs is unspecified, except that it has run
/// before the global is read. So under `Initializers::DropUnread`, which only
/// the DCE ahead of every rewrite asks for, a dead global's initializer goes
/// whole, effects and traps included, and takes with it the functions and
/// imports only it reached. Later, a global is dead because a rewrite removed
/// the program's reads, and its initializer keeps its effect.
pub(super) fn remove_unreachable_globals(
    project: &mut NirPackage,
    used_globals: &IndexSet<(String, String)>,
    summaries: &FnSummaries,
    initializers: Initializers,
    exec: &Executor,
) {
    project
        .globals
        .retain(|global| used_globals.contains(&global_key(&global.module_source, &global.name)));

    let type_table = &*project.type_table.borrow();
    let functions = &project.functions;
    exec.for_each_index(functions.len(), |i| {
        let mut func = functions[i].borrow_mut();
        let calls = summaries.of_body(i);
        let is_module_init = func.name == MODULE_INIT_FUNCTION;
        if let Some(body) = func.body.as_mut() {
            if is_module_init && initializers == Initializers::DropUnread {
                drop_dead_initializers(body, used_globals);
            }
            let root = body.root();
            remove_dead_global_sets(body, NodeRef::Block(root), used_globals, type_table, calls);
        }
    });
}

/// What becomes of a dead global's initializer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Initializers {
    /// No rewrite has run, so a dead global is one the program never reads,
    /// and its initializer goes whole.
    DropUnread,
    /// A rewrite may have removed a read the program performs, so the
    /// initializer keeps its effect.
    KeepEffects,
}

/// Drop each top-level store of `$initialize_module` to a dead global: before
/// inlining copies it elsewhere, such a store is an initializer, and the
/// program's assignments are elsewhere.
fn drop_dead_initializers(body: &mut Body, used: &IndexSet<(String, String)>) {
    let root = body.root();
    let stmts = std::mem::take(&mut body.blocks[root].stmts);
    body.blocks[root].stmts = stmts
        .into_iter()
        .filter(|&s| match body.stmts[s].kind {
            StmtKind::Expr(Operand::Expr(store)) => dead_store_value(body, store, used).is_none(),
            _ => true,
        })
        .collect();
}

/// Strip every store to a dead global under `node`, keeping a value that is not
/// [`deletable_value`] evaluated where the store was.
fn remove_dead_global_sets(
    body: &mut Body,
    node: NodeRef,
    used: &IndexSet<(String, String)>,
    type_table: &TypeTable,
    calls: CallFacts,
) {
    if let NodeRef::Block(block) = node {
        let old = std::mem::take(&mut body.blocks[block].stmts);
        let mut kept: Vec<StmtId> = Vec::with_capacity(old.len());
        for s in old {
            let StmtKind::Expr(Operand::Expr(store)) = body.stmts[s].kind else {
                kept.push(s);
                continue;
            };
            let Some(value) = dead_store_value(body, store, used) else {
                kept.push(s);
                continue;
            };
            if let Some(effect) = kept_effect(body, value, type_table, calls) {
                body.stmts[s].kind = StmtKind::Expr(effect.into());
                kept.push(s);
            }
        }
        body.blocks[block].stmts = kept;
    }

    let mut stores: Vec<ExprId> = Vec::new();
    body.for_each_operand(node, |op| {
        if let Some(e) = op.as_expr()
            && dead_store_value(body, e, used).is_some()
        {
            stores.push(e);
        }
    });
    for store in stores {
        let value = dead_store_value(body, store, used).expect("collected as a dead store");
        let unit = body.exprs[store].type_id;
        if let Some(effect) = kept_effect(body, value, type_table, calls) {
            let span = body.exprs[store].span;
            let stmt = body.stmts.push(StmtNode {
                kind: StmtKind::Expr(effect.into()),
                span,
            });
            let block = body.blocks.push(BlockNode {
                stmts: vec![stmt],
                span,
            });
            body.exprs[store].kind = ExprKind::plain_block(block, unit, "dead_global_store");
        } else {
            let unit = Operand::Value(body.values.alloc_unshared(ValueKind::Unit, unit));
            body.replace_operand_to(node, store, unit);
        }
    }

    let mut children: Vec<NodeRef> = Vec::new();
    body.for_each_child(node, |c| children.push(c));
    for child in children {
        remove_dead_global_sets(body, child, used, type_table, calls);
    }
}

/// The value `e` stores, when `e` is a store to a global `used` does not hold.
fn dead_store_value(body: &Body, e: ExprId, used: &IndexSet<(String, String)>) -> Option<Operand> {
    let ExprKind::GlobalVarSet {
        module_source,
        name,
        value,
    } = &body.exprs[e].kind
    else {
        return None;
    };
    (!used.contains(&global_key(module_source, name))).then_some(*value)
}

/// The part of a dead store's value that must still run: all of it, unless it
/// is provably pure and cannot trap.
fn kept_effect(
    body: &Body,
    value: Operand,
    type_table: &TypeTable,
    calls: CallFacts,
) -> Option<ExprId> {
    value
        .as_expr()
        .filter(|_| !deletable_value(body, value, type_table, calls))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module_source::ModuleSourceInterner;
    use crate::token::Span;

    fn free_fn(interner: &mut ModuleSourceInterner, name: &str) -> FunctionId {
        FunctionId::Free(FreeFunctionName::new(
            interner.local("test"),
            name.to_string(),
        ))
    }

    /// The graph where the function at position `i` is named `names[i]` and
    /// calls `calls[i]`.
    fn graph(names: &[FunctionId], calls: &[&[FunctionId]]) -> AnalysisGraph<'static> {
        let func_positions: FuncPositions = names.iter().cloned().zip(0..).collect();
        let analyses: Vec<FunctionAnalysis> = calls
            .iter()
            .map(|callees| FunctionAnalysis {
                callees: callees.iter().cloned().collect(),
                ..FunctionAnalysis::default()
            })
            .collect();
        AnalysisGraph {
            inspect_edges: IndexMap::default(),
            resolved: Cow::Owned(
                analyses
                    .iter()
                    .map(|analysis| resolve_callees(analysis, &func_positions))
                    .collect(),
            ),
            func_positions: Cow::Owned(func_positions),
            analyses: Cow::Owned(analyses),
            functors: FunctorMethods::default(),
        }
    }

    #[test]
    fn test_empty_reachable_set() {
        let mut interner = ModuleSourceInterner::new();
        let run = free_fn(&mut interner, "run");
        let reachable = compute_reachable(&graph(&[run], &[&[]]), [Target::Stored(0)]);
        assert_eq!(reachable, Reached::from_iter([Target::Stored(0)]));
    }

    #[test]
    fn test_transitive_reachability() {
        let mut interner = ModuleSourceInterner::new();
        let [run, foo, bar, unused, host] =
            ["run", "foo", "bar", "unused", "host"].map(|name| free_fn(&mut interner, name));
        let graph = graph(
            &[run, foo.clone(), bar.clone(), unused],
            &[&[foo], &[bar.clone(), host.clone()], &[], &[bar]],
        );
        let reachable = compute_reachable(&graph, [Target::Stored(0)]);
        // In the order the walk reached them, which orders what DCE keeps.
        assert_eq!(
            reachable.into_iter().collect::<Vec<_>>(),
            [
                Target::Stored(0),
                Target::Stored(1),
                Target::Extern(Box::new(host)),
                Target::Stored(2),
            ]
        );
    }

    /// A statement whose value is a promoted read of `local_index`, plus the
    /// block holding it.
    fn body_reading_promoted_local(local_index: u32) -> (Body, StmtId) {
        let mut body = Body::empty();
        let value = body.values.canonical_local(local_index, TypeId(0));
        let stmt = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Value(value)),
            span: Span::default(),
        });
        body.push_root(BlockNode {
            stmts: vec![stmt],
            span: Span::default(),
        });
        (body, stmt)
    }

    #[test]
    fn mentioned_locals_sees_a_local_read_through_a_promoted_value() {
        let (body, _) = body_reading_promoted_local(3);
        assert!(
            mentioned_locals(&body).contains(&3),
            "a read living in the value pool is still a read"
        );
    }

    #[test]
    fn mentioned_locals_ignores_a_promoted_value_no_reachable_slot_carries() {
        let (mut body, live) = body_reading_promoted_local(3);
        let stale = body.values.canonical_local(4, TypeId(0));
        body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Value(stale)),
            span: Span::default(),
        });
        let root = body.root();
        body.blocks[root].stmts = vec![live];

        let mentioned = mentioned_locals(&body);
        assert!(mentioned.contains(&3));
        assert!(!mentioned.contains(&4));
    }
}
