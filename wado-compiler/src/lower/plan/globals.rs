use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::call_args::CallArgs;
use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::Visibility;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::graph::strongly_connected_components;
use crate::logger::{Bail, ErrorSink};
use crate::module_source::ModuleSource;
use crate::name::{
    FunctionId, MODULE_INIT_FUNCTION, MODULES_INIT_FLAG, MODULES_INIT_FUNCTION,
    global_init_function, global_init_target, sole_init_function,
};
use crate::synthesis::common::cold_path_stmt;
use crate::tir::{
    FunctionRef, GlobalInit, LocalFrame, TirBlock, TirExpr, TirExprKind, TirFunction, TirGlobal,
    TirStmt, TirStmtKind, is_constant_initializer,
};
use crate::tir_visitor::{TirRefVisitor, shift_locals};
use crate::token::Span;
use crate::type_table::TypeTable;

/// A global, by the module declaring it and its name: two modules may each
/// declare one of the same name.
type GlobalKey = (ModuleSource, String);

/// One global initializer, taken out of the `$init$` function reify put it in.
/// It lives only in `functions` until here, so no pass between reify and this
/// one can walk the functions and miss an initializer.
struct LazyInit {
    global: String,
    module_source: ModuleSource,
    /// What the global is assigned, in the frame `frame` describes.
    value: TirExpr,
    frame: LocalFrame,
}

/// The error refusing an order, with the module it belongs to.
type Refusal = Box<(ModuleSource, Diagnostic)>;

/// One initializer as the dependency sort reads it.
struct InitSite {
    global: String,
    module_source: ModuleSource,
    /// Where a cycle through this initializer is reported.
    span: Span,
    refs: BodyRefs,
    /// What the initializer's value is, where it is no more than a name: it
    /// runs nothing past reading a global, and whatever reads this one may call
    /// the function it holds.
    held: Option<Held>,
}

/// A value an initializer is no more than.
enum Held {
    /// A function's name.
    Function(Box<FunctionId>),
    /// Another global's name: a copy of what that one holds.
    Global(GlobalKey),
}

/// What an initializer's whole value holds, where it is no more than a name.
fn held_value(value: &TirExpr) -> Option<Held> {
    match &value.kind {
        TirExprKind::FuncRef {
            module_source,
            name,
            ..
        } => Some(Held::Function(Box::new(FunctionId::from_module_source(
            module_source,
            name,
        )))),
        TirExprKind::GlobalVarGet {
            module_source,
            name,
        } => Some(Held::Global((module_source.clone(), name.clone()))),
        _ => None,
    }
}

/// Reject a cycle among the initializers `prelower_reach::before_check` kept,
/// the entry module's whether read or not. [`extract`] sorts what the prune
/// after this leaves of them, knowing they have an order.
pub fn check_init_order(flat: &FlatPackage, errors: &dyn ErrorSink) -> Result<(), Bail> {
    let sites: Vec<InitSite> = flat
        .functions
        .iter()
        .filter_map(|func_rc| {
            let func = func_rc.borrow();
            let global = global_init_target(&func.name)?.to_string();
            let body = func.body.as_ref().expect("$init$ carries a body");
            let Some(TirStmt {
                kind: TirStmtKind::Return { value: Some(value) },
                ..
            }) = body.stmts.last()
            else {
                panic!("a global initializer ends in returning its value");
            };
            let mut refs = BodyRefs::default();
            refs.visit_block(body);
            Some(InitSite {
                global,
                module_source: func.module_source.clone(),
                span: value.span,
                refs,
                // A statement ahead of the return may call what it returns.
                held: if body.stmts.len() == 1 {
                    held_value(value)
                } else {
                    None
                },
            })
        })
        .collect();
    if sites.is_empty() {
        return Ok(());
    }
    let roots = sites
        .iter()
        .flat_map(|site| site.refs.callees.iter().cloned());
    init_order(&sites, &global_refs_by_function(&flat.functions, roots))
        .map(|_| ())
        .map_err(|refusal| {
            let (module_source, diagnostic) = *refusal;
            errors.fatal_in(&module_source, diagnostic)
        })
}

/// The value a `$init$` function returns, as a block ending in it where a pass
/// put statements ahead of the return: `contract_checks` declares the locals
/// it binds a call's earlier arguments to there.
fn returned_value(body: TirBlock) -> TirExpr {
    let span = body.span;
    let mut stmts = body.stmts;
    let Some(TirStmt {
        kind: TirStmtKind::Return { value: Some(value) },
        span: value_span,
        ..
    }) = stmts.pop()
    else {
        panic!("a global initializer ends in returning its value");
    };
    if stmts.is_empty() {
        return value;
    }
    let type_id = value.type_id;
    stmts.push(TirStmt::new(TirStmtKind::Expr(value), value_span));
    TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        type_id,
        span,
    )
}

/// The functions [`extract`] put the initializers in, and which of them each
/// export needs.
#[derive(Default)]
pub struct InitPlan {
    /// In the order to call them.
    steps: Vec<InitStep>,
    /// The steps the tests of each member need, by index, in a compile that
    /// exports the tests of several modules. What only another member's tests
    /// reach is not among them, so a global that traps fails those alone.
    members: IndexMap<ModuleSource, IndexSet<usize>>,
}

struct InitStep {
    module_source: ModuleSource,
    function: String,
}

/// Take each global initializer out of its own function and into the module's
/// `$initialize_module`, in dependency order, or each into a function of its
/// own where members need different ones. Must run before `boxing`, which
/// puts the extracted code's address-taken locals in cells; the top-level
/// aggregator calling these is built later by [`build_initialize_modules`].
pub fn extract(flat: &mut FlatPackage) -> InitPlan {
    // Reify classified these, and nothing since could have changed the answer:
    // the typed IR folds no constant, and turns no literal into code.
    {
        let type_table = flat.type_table.borrow();
        for global in &flat.globals {
            assert!(
                global.init.is_deferred()
                    || is_constant_initializer(global.init.slot_expr(), &type_table),
                "a Direct global stays a Wasm constant: {}",
                global.name
            );
        }
    }

    let mut inits: Vec<LazyInit> = Vec::new();
    flat.functions.retain(|func_rc| {
        let mut func = func_rc.borrow_mut();
        let Some(global) = global_init_target(&func.name).map(str::to_string) else {
            return true;
        };
        inits.push(LazyInit {
            global,
            module_source: func.module_source.clone(),
            value: returned_value(func.body.take().expect("$init$ carries a body")),
            frame: func.take_frame(),
        });
        false
    });
    // In declaration order, which the topological sort keeps wherever no
    // dependency decides. The functions follow the order monomorphization
    // reached them in.
    let declared: IndexMap<(&ModuleSource, &str), usize> = flat
        .globals
        .iter()
        .enumerate()
        .map(|(i, global)| ((&global.module_source, global.name.as_str()), i))
        .collect();
    inits.sort_by_key(|init| declared[&(&init.module_source, init.global.as_str())]);
    let every_function: Vec<FunctionId> = flat
        .functions
        .iter()
        .map(|func_rc| {
            let func = func_rc.borrow();
            FunctionId::from_module_source(&func.module_source, &func.name)
        })
        .collect();
    let refs = global_refs_by_function(&flat.functions, every_function);
    for (module_source, global) in refs.values().flatten() {
        assert!(
            !flat.pruned.contains(&FunctionId::from_module_source(
                module_source,
                &global_init_function(global)
            )),
            "`{global}` is used, but its initializer was pruned as unreached"
        );
    }
    if inits.is_empty() {
        return InitPlan::default();
    }

    let sites: Vec<InitSite> = inits
        .iter()
        .map(|init| {
            let mut refs = BodyRefs::default();
            refs.visit_expr(&init.value);
            InitSite {
                global: init.global.clone(),
                module_source: init.module_source.clone(),
                span: init.value.span,
                refs,
                held: held_value(&init.value),
            }
        })
        .collect();
    // The prune only drops edges from a graph `check_init_order` found acyclic.
    let Ok((order, modules)) = init_order(&sites, &refs) else {
        unreachable!("check_init_order found no cycle among every initializer");
    };
    let needed = needed_by_member(flat, &sites, &refs);

    let mut by_module: IndexMap<ModuleSource, Vec<usize>> =
        modules.into_iter().map(|ms| (ms, Vec::new())).collect();
    for i in order {
        by_module[&sites[i].module_source].push(i);
    }
    let grouped: Vec<(String, Vec<usize>)> = if needed.is_empty() {
        by_module
            .into_values()
            .map(|sorted| (MODULE_INIT_FUNCTION.to_string(), sorted))
            .collect()
    } else {
        by_module
            .into_values()
            .flatten()
            .map(|i| (sole_init_function(&sites[i].global), vec![i]))
            .collect()
    };
    let mut plan = InitPlan::default();
    for (member, sites) in needed {
        let steps = grouped.iter().enumerate();
        let steps = steps.filter(|(_, (_, held))| held.iter().any(|i| sites.contains(i)));
        plan.members
            .insert(member, steps.map(|(step, _)| step).collect());
    }
    let span = Span::new(0, 0, 1, 1);
    let mut inits: Vec<Option<LazyInit>> = inits.into_iter().map(Some).collect();
    for (function, held) in grouped {
        let module_source = sites[held[0]].module_source.clone();
        let sorted = held.into_iter().map(|i| {
            inits[i]
                .take()
                .expect("the order names each initializer once")
        });
        let init_func =
            build_module_init_function(module_source.clone(), function.clone(), sorted, span);
        flat.functions.push(Rc::new(RefCell::new(init_func)));
        plan.steps.push(InitStep {
            module_source,
            function,
        });
    }
    plan
}

/// The adapter of each test a member declares, and the member, in a compile
/// that exports the tests of several modules.
fn member_adapters(flat: &FlatPackage) -> IndexMap<String, ModuleSource> {
    flat.component_plan
        .test_exports
        .iter()
        .filter(|test| test.module != flat.entry_module_source)
        .map(|test| (test.core_func_name.clone(), test.module.clone()))
        .collect()
}

/// The initializers each member's tests need, as indices into `sites`: those of
/// the globals they reach, and of the globals those initializers do.
///
/// Must run before closure lifting, which hides what a closure's body reads.
fn needed_by_member(
    flat: &FlatPackage,
    sites: &[InitSite],
    refs_by_function: &IndexMap<FunctionId, IndexSet<GlobalKey>>,
) -> IndexMap<ModuleSource, IndexSet<usize>> {
    let site_of = site_indices(sites);
    let reached_by = |callee: &FunctionId| refs_by_function.get(callee).into_iter().flatten();
    let mut members: IndexMap<ModuleSource, IndexSet<usize>> = IndexMap::default();
    for (adapter, member) in member_adapters(flat) {
        let adapter = FunctionId::from_module_source(&flat.entry_module_source, &adapter);
        let needed = members.entry(member).or_default();
        let mut pending: Vec<&GlobalKey> = reached_by(&adapter).collect();
        while let Some(global) = pending.pop() {
            // A global with no site is a constant, which nothing initializes.
            let Some(&site) = site_of.get(global) else {
                continue;
            };
            if needed.insert(site) {
                pending.extend(&sites[site].refs.globals);
                pending.extend(sites[site].refs.callees.iter().flat_map(reached_by));
            }
        }
    }
    members
}

/// Where in `sites` each global's initializer is.
fn site_indices(sites: &[InitSite]) -> IndexMap<GlobalKey, usize> {
    sites
        .iter()
        .enumerate()
        .map(|(i, site)| ((site.module_source.clone(), site.global.clone()), i))
        .collect()
}

/// The order to run `sites` in, and the order of their modules; or, where a
/// cycle leaves none, the diagnostic naming it and the module it belongs to.
/// One sort over every module, so a cycle through a module boundary is found
/// like any other.
fn init_order(
    sites: &[InitSite],
    refs_by_function: &IndexMap<FunctionId, IndexSet<GlobalKey>>,
) -> Result<(Vec<usize>, Vec<ModuleSource>), Refusal> {
    let deps = init_dependencies(sites, refs_by_function);
    let order = topological_order(&deps)
        .map_err(|in_degree| Box::new(init_cycle(sites, &deps, &in_degree)))?;
    Ok((order, module_order(sites, &deps)?))
}

/// The function `name`, which assigns every initializer to its global, in the
/// order given, under one frame.
fn build_module_init_function(
    module_source: ModuleSource,
    name: String,
    sorted_inits: impl Iterator<Item = LazyInit>,
    span: Span,
) -> TirFunction {
    let mut init_stmts: Vec<TirStmt> = Vec::new();
    let mut merged = LocalFrame::default();

    for init in sorted_inits {
        let LazyInit {
            global,
            module_source,
            mut value,
            frame,
        } = init;
        shift_locals(&mut value, merged.absorb(frame));
        init_stmts.push(set_global(module_source, global, value, span));
    }

    TirFunction::synthesized(
        module_source,
        name,
        TypeTable::UNIT,
        TirBlock {
            stmts: init_stmts,
            span,
        },
        merged,
        span,
    )
}

fn set_global(module_source: ModuleSource, name: String, value: TirExpr, span: Span) -> TirStmt {
    let global_set = TirExpr::new(
        TirExprKind::GlobalVarSet {
            module_source,
            name,
            value: Box::new(value),
        },
        TypeTable::UNIT,
        span,
    );
    TirStmt::new(TirStmtKind::Expr(global_set), span)
}

/// The globals a function body reads or writes, and what it calls, in one walk.
#[derive(Default)]
struct BodyRefs {
    globals: IndexSet<GlobalKey>,
    callees: IndexSet<FunctionId>,
}

impl TirRefVisitor for BodyRefs {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            // A write is as much a dependency as a read: the global's own
            // initializer, run later, would replace what was stored.
            TirExprKind::GlobalVarGet {
                name,
                module_source,
            }
            | TirExprKind::GlobalVarSet {
                name,
                module_source,
                ..
            } => {
                self.globals.insert((module_source.clone(), name.clone()));
            }
            TirExprKind::Call { func, .. } => {
                self.callees.insert(func.function_id());
            }
            // A function named as a value reaches a call this walk cannot see —
            // `apply(reader)` calls `reader` through a parameter, and a closure
            // body is a function of its own. Counting the mention keeps what it
            // reads on the mentioning side of the graph.
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => {
                self.callees
                    .insert(FunctionId::from_module_source(module_source, name));
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// Every global each function reads or writes, closed over the call graph.
///
/// An initializer's dependency is not always written in it: a call reads
/// globals the caller never names, and ordering on the references the caller
/// names alone leaves such a global still holding its placeholder when the
/// caller runs. Computed as a least fixpoint, so a recursive cycle contributes
/// each member's own references and terminates.
/// Only the functions `roots` reach are walked, and only they are keys.
fn global_refs_by_function(
    functions: &[Rc<RefCell<TirFunction>>],
    roots: impl IntoIterator<Item = FunctionId>,
) -> IndexMap<FunctionId, IndexSet<GlobalKey>> {
    let mut by_id: IndexMap<FunctionId, Vec<&Rc<RefCell<TirFunction>>>> = IndexMap::default();
    for func_rc in functions {
        let func = func_rc.borrow();
        by_id
            .entry(FunctionId::from_module_source(
                &func.module_source,
                &func.name,
            ))
            .or_default()
            .push(func_rc);
    }
    let mut refs: IndexMap<FunctionId, IndexSet<GlobalKey>> = IndexMap::default();
    let mut callees: IndexMap<FunctionId, IndexSet<FunctionId>> = IndexMap::default();
    let mut visited: IndexSet<FunctionId> = IndexSet::default();
    let mut work: Vec<FunctionId> = roots.into_iter().collect();
    while let Some(key) = work.pop() {
        if !visited.insert(key.clone()) {
            continue;
        }
        for func_rc in by_id.get(&key).into_iter().flatten() {
            let func = func_rc.borrow();
            let Some(body) = func.body.as_ref() else {
                continue;
            };
            let mut scan = BodyRefs::default();
            scan.visit_block(body);
            work.extend(scan.callees.iter().cloned());
            refs.entry(key.clone()).or_default().extend(scan.globals);
            callees.entry(key.clone()).or_default().extend(scan.callees);
        }
    }

    assert!(
        refs.keys().eq(callees.keys()),
        "refs and callees index the walked functions alike"
    );
    // Each component after the ones it calls, so one pass closes them all.
    let successors: Vec<Vec<usize>> = callees
        .values()
        .map(|called| {
            called
                .iter()
                .filter_map(|callee| callees.get_index_of(callee))
                .collect()
        })
        .collect();
    for component in strongly_connected_components(&successors) {
        let mut closed: IndexSet<GlobalKey> = IndexSet::default();
        for &member in &component {
            closed.extend(refs[member].iter().cloned());
            for &callee in &successors[member] {
                closed.extend(refs[callee].iter().cloned());
            }
        }
        for &member in &component {
            refs[member].clone_from(&closed);
        }
    }
    refs
}

/// What each initializer depends on, as indices into `sites`.
///
/// An initializer depends on every global it refers to, and every global a
/// function it calls or names refers to, on any path. The rule is
/// path-insensitive, as Go's is: a reference only some executions take orders the
/// initializer the same as one they all take, and a cycle among them is an
/// error even where no execution would close it.
///
/// An initializer that is no more than a function's or a global's name runs
/// nothing past that read, so it depends on nothing through the function the
/// name holds. One that reads such a global may call the function, and depends
/// on what the function reaches instead.
fn init_dependencies(
    sites: &[InitSite],
    refs_by_function: &IndexMap<FunctionId, IndexSet<GlobalKey>>,
) -> Vec<IndexSet<usize>> {
    let key_to_idx = site_indices(sites);
    let indices = |keys: &mut dyn Iterator<Item = &GlobalKey>| -> IndexSet<usize> {
        keys.filter_map(|key| key_to_idx.get(key).copied())
            .collect()
    };
    // What calling the function each global holds may reach.
    let mut reached_by_call: Vec<IndexSet<usize>> = sites
        .iter()
        .map(|site| match &site.held {
            Some(Held::Function(func)) => {
                indices(&mut refs_by_function.get(&**func).into_iter().flatten())
            }
            Some(Held::Global(_)) | None => IndexSet::default(),
        })
        .collect();
    let copied: Vec<(usize, usize)> = sites
        .iter()
        .enumerate()
        .filter_map(|(i, site)| match &site.held {
            Some(Held::Global(key)) => Some((i, *key_to_idx.get(key)?)),
            Some(Held::Function(_)) | None => None,
        })
        .collect();
    close(&mut reached_by_call, |reached| {
        copied
            .iter()
            .map(|&(copy, original)| (copy, reached[original].iter().copied().collect()))
            .collect()
    });

    let mut deps: Vec<IndexSet<usize>> = sites
        .iter()
        .map(|site| {
            let scan = &site.refs;
            let via_calls = scan
                .callees
                .iter()
                .filter(|&callee| {
                    !matches!(&site.held, Some(Held::Function(func)) if **func == *callee)
                })
                .filter_map(|callee| refs_by_function.get(callee))
                .flatten();
            indices(&mut scan.globals.iter().chain(via_calls))
        })
        .collect();
    // Only an initializer that is more than a name may call what it reads.
    let callers: Vec<usize> = (0..sites.len())
        .filter(|&i| sites[i].held.is_none())
        .collect();
    close(&mut deps, |deps| {
        callers
            .iter()
            .map(|&caller| {
                let more = deps[caller]
                    .iter()
                    .flat_map(|&dep| reached_by_call[dep].iter().copied())
                    .collect();
                (caller, more)
            })
            .collect()
    });
    deps
}

/// Add to each set what `step` returns for it until a step adds nothing.
fn close(
    sets: &mut [IndexSet<usize>],
    step: impl Fn(&[IndexSet<usize>]) -> Vec<(usize, Vec<usize>)>,
) {
    loop {
        let mut changed = false;
        for (at, more) in step(sets) {
            for item in more {
                changed |= sets[at].insert(item);
            }
        }
        if !changed {
            return;
        }
    }
}

/// Kahn's algorithm: each node after every one in its `deps`, ties in index
/// order. On a cycle, the in-degrees left, nonzero on every node it could not
/// place.
fn topological_order(deps: &[IndexSet<usize>]) -> Result<Vec<usize>, Vec<usize>> {
    let mut in_degree: Vec<usize> = deps.iter().map(IndexSet::len).collect();
    let mut queue: VecDeque<usize> = (0..deps.len()).filter(|&i| in_degree[i] == 0).collect();
    let mut sorted: Vec<usize> = Vec::with_capacity(deps.len());
    while let Some(node) = queue.pop_front() {
        sorted.push(node);
        for (dependent, dep_set) in deps.iter().enumerate() {
            if dep_set.contains(&node) {
                in_degree[dependent] -= 1;
                if in_degree[dependent] == 0 {
                    queue.push_back(dependent);
                }
            }
        }
    }
    if sorted.len() < deps.len() {
        return Err(in_degree);
    }
    Ok(sorted)
}

fn init_cycle(
    sites: &[InitSite],
    deps: &[IndexSet<usize>],
    in_degree: &[usize],
) -> (ModuleSource, Diagnostic) {
    let cycle = blocking_cycle(deps, in_degree);
    let names: Vec<&str> = cycle.iter().map(|&i| sites[i].global.as_str()).collect();
    let first = &sites[cycle[0]];
    (
        first.module_source.clone(),
        Diagnostic {
            severity: Severity::Error,
            code: Code::CircularDependency,
            message: if let [name] = names[..] {
                format!(
                    "the initializer of `{name}` may use `{name}` before it has been given \
                     a value."
                )
            } else {
                format!(
                    "global initializers form a cycle: {}. Each may use a global another has \
                     not given a value yet, so none can go first.",
                    names.join(", ")
                )
            },
            span: Some(DiagnosticSpan::from_span(&first.span, None)),
        },
    )
}

/// One cycle among the nodes the sort left unplaced, in dependency order,
/// leading with the lowest index. Those include nodes that merely wait on a
/// cycle, so it follows unplaced dependencies until one repeats.
fn blocking_cycle(deps: &[IndexSet<usize>], in_degree: &[usize]) -> Vec<usize> {
    let mut path: Vec<usize> = Vec::new();
    let mut node = in_degree
        .iter()
        .position(|&d| d > 0)
        .expect("a node is unplaced");
    while !path.contains(&node) {
        path.push(node);
        node = *deps[node]
            .iter()
            .find(|&&dep| in_degree[dep] > 0)
            .expect("an unplaced node waits on another unplaced one");
    }
    let mut cycle = path.split_off(path.iter().position(|&n| n == node).expect("node repeats"));
    let lowest = cycle.iter().min().copied().expect("a cycle has a member");
    let first = cycle
        .iter()
        .position(|&n| n == lowest)
        .expect("lowest is a member");
    cycle.rotate_left(first);
    cycle
}

/// The order to call the modules' `$initialize_module` in, each after the
/// modules whose globals its initializers depend on.
///
/// A module's initializers run together, so two modules whose initializers
/// depend on each other's have no order, even where the initializers alone
/// would: `A1` needing `B1` and `B2` needing `A2` puts each module first.
fn module_order(
    sites: &[InitSite],
    deps: &[IndexSet<usize>],
) -> Result<Vec<ModuleSource>, Refusal> {
    let modules: IndexSet<&ModuleSource> = sites.iter().map(|site| &site.module_source).collect();
    let module_of = |i: usize| -> usize {
        modules
            .get_index_of(&sites[i].module_source)
            .expect("every initializer's module is listed")
    };
    // For each module dependency, one initializer edge that makes it.
    let mut witness: IndexMap<(usize, usize), (usize, usize)> = IndexMap::default();
    let mut module_deps: Vec<IndexSet<usize>> = vec![IndexSet::default(); modules.len()];
    for (i, dep_set) in deps.iter().enumerate() {
        for &dep in dep_set {
            let [from, to] = [module_of(i), module_of(dep)];
            if from != to {
                module_deps[from].insert(to);
                witness.entry((from, to)).or_insert((i, dep));
            }
        }
    }
    match topological_order(&module_deps) {
        Ok(order) => Ok(order.into_iter().map(|m| modules[m].clone()).collect()),
        Err(in_degree) => {
            let cycle = blocking_cycle(&module_deps, &in_degree);
            let edges: Vec<(usize, usize)> = cycle
                .iter()
                .zip(cycle.iter().cycle().skip(1))
                .map(|(&from, &to)| witness[&(from, to)])
                .collect();
            let first = &sites[edges[0].0];
            let edges: Vec<String> = edges
                .into_iter()
                .map(|(i, dep)| format!("`{}` needs `{}`", sites[i].global, sites[dep].global))
                .collect();
            Err(Box::new((
                first.module_source.clone(),
                Diagnostic {
                    severity: Severity::Error,
                    code: Code::CircularDependency,
                    message: format!(
                        "the global initializers of these modules depend on each other: {}. \
                         A module's globals are initialized together, so none of these \
                         modules can go first.",
                        edges.join(", ")
                    ),
                    span: Some(DiagnosticSpan::from_span(&first.span, None)),
                },
            )))
        }
    }
}

/// Have each export first run the initializers it needs, through an aggregator
/// calling the steps of `plan` in order. The entry's aggregator calls every
/// step; each member's calls those its tests need.
pub fn build_initialize_modules(flat: &mut FlatPackage, plan: &InitPlan) {
    let entry_source = flat.entry_module_source.clone();
    if plan.steps.is_empty() {
        return;
    }

    let span = Span::new(0, 0, 1, 1);

    flat.globals.push(TirGlobal {
        name: MODULES_INIT_FLAG.to_string(),
        def_id: None,
        ty: TypeTable::BOOL,
        init: GlobalInit::Direct(TirExpr::new(
            TirExprKind::BoolLiteral(false),
            TypeTable::BOOL,
            span,
        )),
        param: None,
        wado_mutable: true,
        visibility: Visibility::Private,
        module_source: entry_source.clone(),
        span,
    });

    let every: IndexSet<usize> = (0..plan.steps.len()).collect();
    for (holder, needed) in plan.members.iter().chain([(&entry_source, &every)]) {
        let steps = needed.iter().map(|&step| &plan.steps[step]);
        let aggregator = build_aggregator(holder, steps, &entry_source, span);
        flat.functions.push(Rc::new(RefCell::new(aggregator)));
    }

    let member_adapters = member_adapters(flat);
    for func_rc in &flat.functions {
        let mut func = func_rc.borrow_mut();
        if func.module_source != entry_source || !func.is_export {
            continue;
        }
        let member = member_adapters.get(&func.name);
        let holder = member.unwrap_or(&entry_source).clone();
        if let Some(ref mut body) = func.body {
            body.stmts
                .insert(0, call_init(holder, MODULES_INIT_FUNCTION, span));
        }
    }
}

/// A call of `module_source`'s `init`, which takes and returns nothing.
fn call_init(module_source: ModuleSource, init: &str, span: Span) -> TirStmt {
    let call = TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source,
                name: init.to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: Vec::new(),
            args: CallArgs::free(Vec::new()),
        },
        TypeTable::UNIT,
        span,
    );
    TirStmt::new(TirStmtKind::Expr(call), span)
}

/// `holder`'s `$initialize_modules`: `steps`, unless an aggregator has run
/// since the program started, by the flag `entry_source` holds.
fn build_aggregator<'a>(
    holder: &ModuleSource,
    steps: impl Iterator<Item = &'a InitStep>,
    entry_source: &ModuleSource,
    span: Span,
) -> TirFunction {
    let mut init_stmts: Vec<TirStmt> = Vec::new();

    let flag_check = TirExpr::new(
        TirExprKind::GlobalVarGet {
            module_source: entry_source.clone(),
            name: MODULES_INIT_FLAG.to_string(),
        },
        TypeTable::BOOL,
        span,
    );
    let early_return_stmt = TirStmt::new(TirStmtKind::Return { value: None }, span);
    let early_return_block = TirBlock {
        stmts: vec![early_return_stmt],
        span,
    };
    let if_already_init = TirStmt::new(
        TirStmtKind::If {
            condition: flag_check,
            then_block: early_return_block,
            else_block: None,
        },
        span,
    );
    init_stmts.push(if_already_init);

    // The fall-through below the guard runs once per program: mark it cold so
    // the guard is hinted likely-taken (`hint_guard_fall_through`), including
    // the copies inlined into each export entry, and the inliner excludes the
    // one-shot init calls from its cost estimate.
    init_stmts.push(cold_path_stmt(span));

    for step in steps {
        init_stmts.push(call_init(
            step.module_source.clone(),
            &step.function,
            span,
        ));
    }

    let initialized = TirExpr::new(TirExprKind::BoolLiteral(true), TypeTable::BOOL, span);
    init_stmts.push(set_global(
        entry_source.clone(),
        MODULES_INIT_FLAG.to_string(),
        initialized,
        span,
    ));

    let init_body = TirBlock {
        stmts: init_stmts,
        span,
    };

    TirFunction::synthesized(
        holder.clone(),
        MODULES_INIT_FUNCTION.to_string(),
        TypeTable::UNIT,
        init_body,
        LocalFrame::default(),
        span,
    )
}
