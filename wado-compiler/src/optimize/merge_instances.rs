//! Call one of the functions that are the same code. Instances of one template
//! at types that hold the same data ([`crate::param_roles`]) lower to equal
//! bodies, and so do the functions that differ only in which of those they
//! call. The first of each group takes every call, and DCE drops the rest.
//!
//! Two functions are the same code when their bodies are equal apart from their
//! callees, and each pair of callees is the same code in turn. So the pass
//! groups functions by their bodies alone, then splits a group whose members
//! call into different groups until none is left to split. That also groups
//! functions that call themselves or one another.
//!
//! A span is part of a body, so only one written function's instances are
//! grouped, and what a panic, a profile or a coverage report names stays right.

use std::hash::{Hash, Hasher};

use cranelift_entity::EntityRef;

use crate::compiler_trace;
use crate::hashmap::IndexMap;
use crate::nir::{FuncId, NirFunction};
use crate::nir_arena::{Body, ExprKind, ExprNode};
use crate::nir_package::NirPackage;

/// Merge the functions of `project` that are the same code, returning whether
/// any call moved.
pub fn merge_instances(project: &mut NirPackage) -> bool {
    let groups = group(project);
    let merged = (groups.iter().enumerate())
        .filter(|&(index, &first)| first.index() != index)
        .count();
    compiler_trace!(
        "merge_instances",
        "{merged} of {} functions merged",
        groups.len()
    );
    if merged == 0 {
        return false;
    }
    for func in &project.functions {
        let moves = (func.borrow().body.as_ref()).is_some_and(|body| calls_merged(body, &groups));
        if moves && let Some(body) = &mut func.borrow_mut().body {
            redirect(body, &groups);
        }
    }
    for global in &mut project.globals {
        let init = global.init.slot_expr_mut().body_mut();
        if calls_merged(init, &groups) {
            redirect(init, &groups);
        }
    }
    true
}

/// The first function that is the same code as each one, by position.
fn group(project: &NirPackage) -> Vec<FuncId> {
    let functions: Vec<_> = (project.functions.iter()).map(|f| f.borrow()).collect();
    let mut firsts: IndexMap<Code<'_>, FuncId> = IndexMap::default();
    let mut groups: Vec<FuncId> = (functions.iter().enumerate())
        .map(|(index, func)| {
            let id = FuncId::new(index);
            Code::of(func).map_or(id, |code| *firsts.entry(code).or_insert(id))
        })
        .collect();
    let mut grouped = 0;
    loop {
        // A group of one never splits, but its members' callers may.
        let mut sizes = vec![0_u32; groups.len()];
        for first in &groups {
            sizes[first.index()] += 1;
        }
        let count = sizes.iter().filter(|&&size| size > 0).count();
        if count == grouped {
            return groups;
        }
        grouped = count;
        let mut split: IndexMap<(FuncId, Vec<FuncId>), FuncId> = IndexMap::default();
        groups = (groups.iter().enumerate())
            .map(|(index, &first)| {
                if sizes[first.index()] == 1 {
                    return first;
                }
                let body = functions[index].body.as_ref().expect("grouped by its body");
                let callees = callees(body).map(|callee| groups[callee.index()]).collect();
                *split
                    .entry((first, callees))
                    .or_insert_with(|| FuncId::new(index))
            })
            .collect();
    }
}

fn callees(body: &Body) -> impl Iterator<Item = FuncId> {
    (body.exprs.iter_with_orphans()).filter_map(|(_, node)| match &node.kind {
        ExprKind::Call { func_id, .. } => Some(*func_id),
        _ => None,
    })
}

fn calls_merged(body: &Body, groups: &[FuncId]) -> bool {
    callees(body).any(|callee| groups[callee.index()] != callee)
}

fn redirect(body: &mut Body, groups: &[FuncId]) {
    for id in body.exprs.keys_with_orphans() {
        if let ExprKind::Call { func_id, .. } = &mut body.exprs[id].kind {
            *func_id = groups[func_id.index()];
        }
    }
}

/// What a function does, apart from which functions it calls.
struct Code<'a> {
    func: &'a NirFunction,
    body: &'a Body,
}

impl<'a> Code<'a> {
    /// `None` for a function with no body, and for one something other than a
    /// call finds: the host, or a pass that adds calls to it.
    fn of(func: &'a NirFunction) -> Option<Self> {
        let found = func.is_export
            || func.is_cm_binding
            || func.is_cm_export
            || func.export_name.is_some()
            || func.optimizer_callee.is_some();
        let body = func.body.as_ref().filter(|_| !found)?;
        Some(Self { func, body })
    }
}

impl PartialEq for Code<'_> {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.func, other.func);
        a.module_source == b.module_source
            && a.params == b.params
            && a.return_type == b.return_type
            && a.task_return_type == b.task_return_type
            && a.is_async == b.is_async
            && a.retains == b.retains
            && a.inline_hint == b.inline_hint
            && a.allocator_tag == b.allocator_tag
            && a.compiler_item == b.compiler_item
            && a.kind == b.kind
            && a.return_abi == b.return_abi
            && *a.locals == *b.locals
            && a.address_taken_locals == b.address_taken_locals
            && same_nodes(self.body, other.body)
    }
}

impl Eq for Code<'_> {}

impl Hash for Code<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.func.module_source.hash(state);
        self.func.params.hash(state);
        self.func.return_type.hash(state);
        for (_, node) in self.body.exprs.iter_with_orphans() {
            node.type_id.hash(state);
            node.span.hash(state);
            std::mem::discriminant(&node.kind).hash(state);
        }
        self.body.values.denotations().hash(state);
    }
}

fn same_nodes(a: &Body, b: &Body) -> bool {
    a.root() == b.root()
        && a.exprs.len() == b.exprs.len()
        && (a.exprs.iter_with_orphans().zip(b.exprs.iter_with_orphans()))
            .all(|((_, a), (_, b))| same_expr(a, b))
        && *a.stmts == *b.stmts
        && *a.blocks == *b.blocks
        && *a.pats == *b.pats
        && a.values.denotations() == b.values.denotations()
}

fn same_expr(a: &ExprNode, b: &ExprNode) -> bool {
    let (
        ExprKind::Call {
            func_id: _,
            type_args: a_types,
            args: a_args,
            ceiling: a_ceiling,
        },
        ExprKind::Call {
            func_id: _,
            type_args: b_types,
            args: b_args,
            ceiling: b_ceiling,
        },
    ) = (&a.kind, &b.kind)
    else {
        return a == b;
    };
    a_types == b_types
        && a_args == b_args
        && a_ceiling == b_ceiling
        && a.type_id == b.type_id
        && a.span == b.span
}
