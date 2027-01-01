//! Call one of the functions that are the same code. Instances of one template
//! at types that hold the same data ([`crate::param_roles`]) have equal bodies
//! once the types are erased, and so do the functions that differ only in which
//! of those they call. The first of each group takes every call, and the prune
//! before `lower` ([`crate::prelower_reach`]) drops the rest.
//!
//! Two functions are the same code when their bodies are equal apart from their
//! callees, and each pair of callees is the same code in turn. So the pass
//! groups functions by their bodies alone, then splits a group whose members
//! call into different groups until none is left to split. That also groups
//! functions that call themselves or one another.
//!
//! A span is part of a body, so only one written function's instances are
//! grouped, and what a panic, a profile or a coverage report names stays right.
//! Where the program may inspect a closure, a closure's callees are part of the
//! body around it too: `Inspect` shows the closure as text, which spells them.

use std::cell::{Ref, RefCell};
use std::hash::{Hash, Hasher};
use std::mem::{discriminant, replace};
use std::rc::Rc;

use rustc_hash::FxHasher;

use crate::compiler_trace;
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::optimize::pass_dump;
use crate::tir::{FunctionRef, TirExpr, TirExprKind, TirFunction};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};

/// Merge the functions of `flat` that are the same code.
pub fn merge_instances(flat: &mut FlatPackage) {
    if !pass_dump::decides("lower/merge_instances") {
        return;
    }
    let closures = Closures::of(&flat.functions);
    let groups = group(&flat.functions, closures);
    let mut merged = 0;
    let mut firsts: IndexMap<ModuleSource, IndexMap<String, FunctionRef>> = IndexMap::default();
    for (index, &first) in groups.iter().enumerate() {
        if first != index {
            let func = flat.functions[index].borrow();
            let to = flat.functions[first].borrow();
            merged += 1;
            firsts
                .entry(func.module_source.clone())
                .or_default()
                .insert(
                    func.name.clone(),
                    FunctionRef::from_resolved(&to, to.module_source.clone()),
                );
        }
    }
    compiler_trace!(
        "merge_instances",
        "{merged} of {} functions merged",
        groups.len()
    );
    if merged == 0 {
        return;
    }
    // A merged function may be kept too, such as a type's bridge, so its body
    // is redirected like any other.
    let mut redirect = Redirect { closures, firsts };
    flat.visit_bodies_mut(&mut redirect);
    for global in &mut flat.globals {
        redirect.walk_global(global);
    }
}

/// Points each call and function value at the first of its group.
struct Redirect {
    closures: Closures,
    firsts: IndexMap<ModuleSource, IndexMap<String, FunctionRef>>,
}

impl TirMutVisitor for Redirect {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if self.closures.shows(expr) {
            return;
        }
        let first = (expr.kind.reached_function())
            .and_then(|(module_source, name)| self.firsts.get(module_source)?.get(name));
        if let Some(first) = first {
            match &mut expr.kind {
                TirExprKind::Call { func, .. } => **func = first.clone(),
                TirExprKind::FuncRef {
                    module_source,
                    name,
                    type_args: _,
                    template,
                } => {
                    (**module_source).clone_from(&first.module_source);
                    name.clone_from(&first.name);
                    *template = first.template.clone().map(Box::new);
                }
                _ => unreachable!("only a call or a function value reaches a function"),
            }
        }
        self.walk_expr(expr);
    }
}

/// Whether the program may inspect a closure.
#[derive(Clone, Copy)]
enum Closures {
    Shown,
    Unseen,
}

impl Closures {
    /// Inspecting a closure calls the `Inspect` stub of its function type.
    fn of(functions: &[Rc<RefCell<TirFunction>>]) -> Self {
        let inspects =
            |func: &Rc<RefCell<TirFunction>>| func.borrow().fn_canonical_dispatch().is_some();
        if functions.iter().any(inspects) {
            Self::Shown
        } else {
            Self::Unseen
        }
    }

    /// Whether `expr` is a closure the program may inspect. A function value
    /// shows as a closure that calls the function.
    fn shows(self, expr: &TirExpr) -> bool {
        matches!(
            (self, &expr.kind),
            (
                Self::Shown,
                TirExprKind::Closure { .. } | TirExprKind::FuncRef { .. }
            )
        )
    }
}

/// The first function that is the same code as each one, by position.
fn group(functions: &[Rc<RefCell<TirFunction>>], closures: Closures) -> Vec<usize> {
    let (buckets, callees) = scan(functions, closures);
    let mut groups: Vec<usize> = (0..functions.len()).collect();
    for bucket in buckets.values().filter(|bucket| bucket.len() > 1) {
        group_bodies(functions, bucket, closures, &mut groups);
    }
    let mut grouped = 0;
    loop {
        // A group of one never splits, but its members' callers may.
        let mut sizes = vec![0_u32; groups.len()];
        for &first in &groups {
            sizes[first] += 1;
        }
        let count = sizes.iter().filter(|&&size| size > 0).count();
        if count == grouped {
            return groups;
        }
        grouped = count;
        let mut split: IndexMap<(usize, Vec<usize>), usize> = IndexMap::default();
        groups = (groups.iter().enumerate())
            .map(|(index, &first)| {
                if sizes[first] == 1 {
                    return first;
                }
                let callees = (callees[index].iter())
                    .map(|&callee| groups.get(callee).copied().unwrap_or(callee))
                    .collect();
                *split.entry((first, callees)).or_insert(index)
            })
            .collect();
    }
}

/// The functions that may be the same code, by a hash of it, and the functions
/// each one calls, in order. Leaves out a function with no body, and one the
/// host calls.
fn scan(
    functions: &[Rc<RefCell<TirFunction>>],
    closures: Closures,
) -> (IndexMap<u64, Vec<usize>>, Vec<Vec<usize>>) {
    let functions: Vec<Ref<'_, TirFunction>> = functions.iter().map(|f| f.borrow()).collect();
    let numbers = (functions.iter().enumerate())
        .map(|(index, func)| ((&func.module_source, func.name.as_str()), index))
        .collect();
    let mut outside = IndexMap::default();
    let mut buckets: IndexMap<u64, Vec<usize>> = IndexMap::default();
    let callees = (functions.iter().enumerate())
        .map(|(index, func)| {
            let hosted = func.is_export
                || func.is_cm_binding
                || func.is_cm_export
                || func.export_name.is_some();
            let Some(body) = func.body.as_ref().filter(|_| !hosted) else {
                return Vec::new();
            };
            let mut scan = Scan {
                closures,
                hasher: FxHasher::default(),
                numbers: &numbers,
                outside: &mut outside,
                callees: Vec::new(),
            };
            func.return_type.hash(&mut scan.hasher);
            scan.walk_block(body);
            let bucket = buckets.entry(scan.hasher.finish()).or_default();
            bucket.push(index);
            scan.callees
        })
        .collect();
    (buckets, callees)
}

/// Reads off a body a hash of its nodes, and the functions it calls.
struct Scan<'a, 'f> {
    closures: Closures,
    hasher: FxHasher,
    numbers: &'a IndexMap<(&'f ModuleSource, &'f str), usize>,
    /// The callees with no function here, numbered past those that have one.
    outside: &'a mut IndexMap<(ModuleSource, String), usize>,
    callees: Vec<usize>,
}

impl TirRefVisitor for Scan<'_, '_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        expr.type_id.hash(&mut self.hasher);
        expr.span.hash(&mut self.hasher);
        discriminant(&expr.kind).hash(&mut self.hasher);
        if let TirExprKind::Call { func, .. } = &expr.kind {
            let known = self.numbers.get(&(&func.module_source, &*func.name));
            let number = known.copied().unwrap_or_else(|| {
                let next = self.numbers.len() + self.outside.len();
                *(self.outside)
                    .entry((func.module_source.clone(), func.name.clone()))
                    .or_insert(next)
            });
            self.callees.push(number);
        }
        if !self.closures.shows(expr) {
            self.walk_expr(expr);
        }
    }
}

/// Point each function of `bucket` at the first whose body is equal apart from
/// its callees, which stand outside the bodies while those are compared.
fn group_bodies(
    functions: &[Rc<RefCell<TirFunction>>],
    bucket: &[usize],
    closures: Closures,
    groups: &mut [usize],
) {
    let vacant = FunctionRef {
        module_source: ModuleSource::builtin(),
        name: String::new(),
        template: None,
        monomorph_info: None,
        method_info: None,
    };
    let taken: Vec<Vec<FunctionRef>> = (bucket.iter())
        .map(|&index| {
            let mut callees = Vec::new();
            visit_callees(&functions[index], closures, |callee| {
                callees.push(replace(callee, vacant.clone()));
            });
            callees
        })
        .collect();
    let mut firsts: Vec<usize> = Vec::new();
    for &index in bucket {
        let func = functions[index].borrow();
        let same = (firsts.iter()).find(|&&first| same_code(&functions[first].borrow(), &func));
        if let Some(&first) = same {
            groups[index] = first;
        } else {
            firsts.push(index);
        }
    }
    for (&index, callees) in bucket.iter().zip(taken) {
        let mut callees = callees.into_iter();
        visit_callees(&functions[index], closures, |callee| {
            *callee = callees.next().expect("a walk meets the calls it took from");
        });
    }
}

fn visit_callees(
    func: &RefCell<TirFunction>,
    closures: Closures,
    visit: impl FnMut(&mut FunctionRef),
) {
    if let Some(body) = &mut func.borrow_mut().body {
        Callees { closures, visit }.visit_block(body);
    }
}

/// Visits the callee of each call outside a closure the program may inspect.
struct Callees<F> {
    closures: Closures,
    visit: F,
}

impl<F: FnMut(&mut FunctionRef)> TirMutVisitor for Callees<F> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Call { func, .. } = &mut expr.kind {
            (self.visit)(func);
        }
        if !self.closures.shows(expr) {
            self.walk_expr(expr);
        }
    }
}

/// Whether `a` and `b` are one function but for what each is called.
fn same_code(a: &TirFunction, b: &TirFunction) -> bool {
    let TirFunction {
        name: _,
        monomorph_info: _,
        method_info: _,
        def_id,
        module_source,
        visibility,
        is_export,
        is_async,
        type_params,
        effect_params,
        impl_type_params,
        impl_effect_params,
        impl_origin,
        params,
        return_type,
        walks,
        task_return_type,
        effects,
        immediates,
        declared,
        body,
        span,
        local_count,
        locals,
        address_taken_locals,
        is_cm_binding,
        is_cm_export,
        inline_hint,
        compiler_item,
        optimizer_callee,
        export_name,
        allocator_tag,
        kind,
    } = a;
    *def_id == b.def_id
        && *module_source == b.module_source
        && *visibility == b.visibility
        && *is_export == b.is_export
        && *is_async == b.is_async
        && *type_params == b.type_params
        && *effect_params == b.effect_params
        && *impl_type_params == b.impl_type_params
        && *impl_effect_params == b.impl_effect_params
        && *impl_origin == b.impl_origin
        && *params == b.params
        && *return_type == b.return_type
        && *walks == b.walks
        && *task_return_type == b.task_return_type
        && *effects == b.effects
        && *immediates == b.immediates
        && *declared == b.declared
        && *span == b.span
        && *local_count == b.local_count
        && *locals == b.locals
        && *address_taken_locals == b.address_taken_locals
        && *is_cm_binding == b.is_cm_binding
        && *is_cm_export == b.is_cm_export
        && *inline_hint == b.inline_hint
        && *compiler_item == b.compiler_item
        && *optimizer_callee == b.optimizer_callee
        && *export_name == b.export_name
        && *allocator_tag == b.allocator_tag
        && *kind == b.kind
        && *body == b.body
}
