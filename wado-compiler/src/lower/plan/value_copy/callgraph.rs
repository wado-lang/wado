//! Shared call graph for the value-copy interprocedural analyses.
//!
//! Every summary `plan` computes is a monotone backward one: a function's
//! result depends only on its callees'. So they share one graph, built after
//! synthesis, and the passes running before closure lifting adds functions
//! share a second. Re-scanning every function each round is O(functions ·
//! rounds); a
//! worklist keyed by the reverse edges (a callee's change re-enqueues only its
//! callers) reaches the same least fixpoint touching each function only when a
//! callee it reads actually moves.

use super::funcset::{FuncIndex, FuncKeyMap};
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexMap;
use crate::lower::plan::closure::ClosurePlan;
use crate::module_source::ModuleSource;
use crate::tir::{FunctionRef, TirExpr, TirExprKind};
use crate::tir_visitor::TirRefVisitor;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// The function a call through a function-valued local runs, where closure
/// lifting knows it: a copy of a callee specialized for one functor calls that
/// functor's `$call` through the parameter it took the functor in.
#[derive(Default)]
pub struct SpecializedCalls {
    targets: FuncKeyMap<IndexMap<u32, (ModuleSource, String)>>,
}

impl SpecializedCalls {
    #[must_use]
    pub fn of(closure: &ClosurePlan) -> Self {
        let mut targets = FuncKeyMap::default();
        for ((module, name), locals) in &closure.specialized_locals {
            let by_local = locals
                .iter()
                .map(|local| {
                    let call = closure.functor_infos[local.functor_id as usize]
                        .call_method
                        .borrow();
                    (
                        local.local_index,
                        (call.module_source.clone(), call.name.clone()),
                    )
                })
                .collect();
            targets.insert(module.clone(), name.clone(), by_local);
        }
        Self { targets }
    }

    /// The function a call through each such local in `module`/`name` runs.
    #[must_use]
    pub fn in_function(
        &self,
        module: &ModuleSource,
        name: &str,
    ) -> Option<&IndexMap<u32, (ModuleSource, String)>> {
        self.targets.get(module, name)
    }
}

/// Dense function ids (position in `project.functions`) plus call edges both
/// ways: the reverse edges drive the worklist, the forward ones the components.
/// A function taken by name as a value counts as called: the body minting the
/// value reads its summary as a call does, so its change must reach that body.
pub struct CallGraph {
    index: FuncIndex,
    /// `callers[callee]` lists every function that calls `callee`.
    callers: Vec<Vec<u32>>,
    /// `callees[caller]` lists every function it calls, deduplicated.
    callees: Vec<Vec<u32>>,
    /// Each function's component in [`Self::sccs`] order, so a worklist that
    /// takes the lowest first settles a callee before its callers read it.
    rank: Vec<u32>,
}

pub fn body_ids(project: &FlatPackage) -> impl Iterator<Item = u32> + '_ {
    (0..)
        .zip(&project.functions)
        .filter(|(_, func)| func.borrow().body.is_some())
        .map(|(id, _)| id)
}

impl CallGraph {
    pub fn build(project: &FlatPackage, specialized: &SpecializedCalls) -> Self {
        let n = project.functions.len();
        let mut index = FuncIndex::default();
        for (i, func) in project.functions.iter().enumerate() {
            let func = func.borrow();
            index.insert(func.module_source.clone(), func.name.clone(), i as u32);
        }
        let mut callers: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut callees: Vec<Vec<u32>> = vec![Vec::new(); n];
        for (caller, func) in project.functions.iter().enumerate() {
            let func = func.borrow();
            let Some(body) = &func.body else { continue };
            let mut collector = CalleeCollector {
                index: &index,
                callees: Vec::new(),
            };
            collector.visit_block(body);
            collector.callees.extend(
                specialized
                    .in_function(&func.module_source, &func.name)
                    .into_iter()
                    .flat_map(IndexMap::values)
                    .filter_map(|(module, name)| index.id(module, name)),
            );
            collector.callees.sort_unstable();
            collector.callees.dedup();
            for &callee in &collector.callees {
                callers[callee as usize].push(caller as u32);
            }
            callees[caller] = collector.callees;
        }
        let mut graph = Self {
            index,
            callers,
            callees,
            rank: vec![0; n],
        };
        for (rank, component) in (0..).zip(graph.sccs()) {
            for id in component {
                graph.rank[id as usize] = rank;
            }
        }
        graph
    }

    /// Every function that calls `id`.
    pub fn callers_of(&self, id: u32) -> &[u32] {
        &self.callers[id as usize]
    }

    /// The strongly connected components of the call graph, each callee
    /// component before the components that call it — so an analysis whose
    /// answer for one member depends on another's has the cycle as a unit.
    pub fn sccs(&self) -> Vec<Vec<u32>> {
        let n = self.callees.len();
        const UNVISITED: u32 = u32::MAX;
        let mut index = vec![UNVISITED; n];
        let mut low = vec![0u32; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<u32> = Vec::new();
        let mut next_index = 0u32;
        let mut out: Vec<Vec<u32>> = Vec::new();
        // (node, next child to visit) — an explicit stack, since a call graph
        // is deep enough to overflow a recursive walk.
        let mut work: Vec<(u32, usize)> = Vec::new();
        for root in 0..n as u32 {
            if index[root as usize] != UNVISITED {
                continue;
            }
            work.push((root, 0));
            while let Some((v, child)) = work.pop() {
                if child == 0 {
                    index[v as usize] = next_index;
                    low[v as usize] = next_index;
                    next_index += 1;
                    stack.push(v);
                    on_stack[v as usize] = true;
                }
                if let Some(&w) = self.callees[v as usize].get(child) {
                    work.push((v, child + 1));
                    if index[w as usize] == UNVISITED {
                        work.push((w, 0));
                    } else if on_stack[w as usize] {
                        low[v as usize] = low[v as usize].min(index[w as usize]);
                    }
                    continue;
                }
                if low[v as usize] == index[v as usize] {
                    let mut component = Vec::new();
                    loop {
                        let w = stack.pop().expect("Tarjan stack holds the component");
                        on_stack[w as usize] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(component);
                }
                if let Some(&(parent, _)) = work.last() {
                    low[parent as usize] = low[parent as usize].min(low[v as usize]);
                }
            }
        }
        out
    }

    /// Dense id of `func`, or `None` for a callee outside this package.
    pub fn id_of(&self, func: &FunctionRef) -> Option<u32> {
        self.id(&func.module_source, &func.name)
    }

    /// Dense id of `module`/`name`, or `None` for a callee outside this package.
    pub fn id(&self, module: &ModuleSource, name: &str) -> Option<u32> {
        self.index.id(module, name)
    }

    /// Drive a monotone worklist: seed every body function, and each time
    /// `recompute(id)` reports a change, re-enqueue that function's callers.
    /// `recompute` returns whether the function's summary grew.
    pub fn solve(&self, project: &FlatPackage, recompute: impl FnMut(u32) -> bool) {
        self.solve_from(body_ids(project), recompute);
    }

    /// [`Self::solve`], recomputing first only `seeds` and then their callers.
    pub fn solve_from(
        &self,
        seeds: impl IntoIterator<Item = u32>,
        mut recompute: impl FnMut(u32) -> bool,
    ) {
        let n = self.callers.len();
        let mut in_queue = vec![false; n];
        let mut queue: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::with_capacity(n);
        let push = |queue: &mut BinaryHeap<_>, in_queue: &mut [bool], id: u32| {
            if !in_queue[id as usize] {
                in_queue[id as usize] = true;
                queue.push(Reverse((self.rank[id as usize], id)));
            }
        };
        for seed in seeds {
            push(&mut queue, &mut in_queue, seed);
        }
        while let Some(Reverse((_, u))) = queue.pop() {
            in_queue[u as usize] = false;
            if recompute(u) {
                for &caller in &self.callers[u as usize] {
                    push(&mut queue, &mut in_queue, caller);
                }
            }
        }
    }
}

struct CalleeCollector<'a> {
    index: &'a FuncIndex,
    callees: Vec<u32>,
}

impl TirRefVisitor for CalleeCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        let named = match &expr.kind {
            TirExprKind::Call { func, .. } => Some((&func.module_source, &func.name)),
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => Some((&**module_source, name)),
            _ => None,
        };
        if let Some((module_source, name)) = named
            && let Some(id) = self.index.id(module_source, name)
        {
            self.callees.push(id);
        }
        self.walk_expr(expr);
    }
}
