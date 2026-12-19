//! What an entry may import: every CM interface a function of its program
//! brings in is one each world the entry targets can import.
//!
//! Judged over the monomorphized TIR, before any optimization, where every
//! call names the instance it runs: a bound dispatch names the impl its type
//! argument selects, and installing a handler builds closures calling the
//! handler's methods. A function reaches what it calls, transitively, through
//! the functions the author did not write. One the author wrote is judged on
//! its own, so each interface is reported where it first comes in.

use crate::canonical::CmCallTarget;
use crate::compiler_host::{Code, CompilerHost, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::name::{FreeFunctionName, global_init_target};
use crate::nir_package::AmbientStream;
use crate::prelower_reach::{callees, function_key};
use crate::tir::{DeclarationLookup, TirExpr, TirExprKind, TirFunction};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::world_conformance::ImportBound;

/// Report each function an entry of `bounds` reaches that brings in a CM
/// interface a world the entry targets cannot import, unless `judged_apart`
/// holds that world for the function's module: another compile judges the
/// function against it. False once one is reported.
pub(crate) fn check_world_imports<H: CompilerHost>(
    flat: &FlatPackage,
    bounds: &[ImportBound],
    judged_apart: &IndexMap<ModuleSource, IndexSet<String>>,
    logger: &Logger<'_, H>,
) -> bool {
    let authored = brought_by_authored(flat);
    // An instance of a generic function is reported at its declaration once.
    let mut reported: IndexSet<(&ModuleSource, Span, &str, &str)> = IndexSet::default();
    let _judged_here = logger.judged_here();
    for bound in bounds {
        for func in authored
            .iter()
            .filter(|func| bound.reach.contains(&func.module))
        {
            let judged_elsewhere = judged_apart.get(&func.module);
            let worlds = (bound.worlds.iter())
                .filter(|world| !judged_elsewhere.is_some_and(|apart| apart.contains(*world)));
            for world in worlds {
                for fq in &func.brought {
                    if flat.world_registry.admits_import(world, fq)
                        || !reported.insert((&func.module, func.span, world, fq))
                    {
                        continue;
                    }
                    let file = func.module.source_path();
                    let _ = logger.error(Diagnostic {
                        severity: Severity::Error,
                        code: Code::WorldImport,
                        message: format!(
                            "this {} reaches `{fq}`, which a component of the `{world}` \
                             world cannot import",
                            func.kind.noun(),
                        ),
                        span: Some(DiagnosticSpan::from_span(&func.span, Some(&file))),
                    });
                }
            }
        }
    }
    reported.is_empty()
}

/// A function or initializer the author wrote, and the CM interfaces it brings
/// in.
struct Authored {
    kind: AuthoredKind,
    module: ModuleSource,
    span: Span,
    brought: IndexSet<String>,
}

/// Every function of `flat` the author wrote, with what it brings in.
fn brought_by_authored(flat: &FlatPackage) -> Vec<Authored> {
    let registry = &flat.cm_interface_registry;
    // A world function of a dependency component is under no interface.
    let interface_of = |identifier: &str| {
        let func = (registry.get_function(identifier))
            .expect("a raw call names a function the registry holds");
        func.interface().map(|interface| interface.path.clone())
    };
    let streams: IndexMap<&str, String> = AmbientStream::ALL
        .into_iter()
        .map(|stream| {
            let operation = stream.write_operation(registry);
            let interface = interface_of(&operation).expect("a stream write is an interface's");
            (stream.write_builtin(), interface)
        })
        .collect();
    let borrowed: Vec<_> = flat.functions.iter().map(|f| f.borrow()).collect();
    let functions: IndexMap<FreeFunctionName, &TirFunction> = borrowed
        .iter()
        .map(|func| (function_key(func), &**func))
        .collect();
    let type_table = flat.type_table.borrow();
    let mut own: IndexMap<&FreeFunctionName, IndexSet<String>> = IndexMap::default();
    let mut calls: IndexMap<&FreeFunctionName, Vec<FreeFunctionName>> = IndexMap::default();
    for (key, func) in &functions {
        let mut imports = IndexSet::default();
        if let Some(stream) = DeclarationLookup::from(*func)
            .intrinsic()
            .and_then(|name| streams.get(name))
        {
            imports.insert(stream.clone());
        }
        if let Some(body) = &func.body {
            let mut raw = RawImports(Vec::new());
            raw.walk_block(body);
            imports.extend(
                raw.0
                    .iter()
                    .filter_map(|identifier| interface_of(identifier)),
            );
            calls.insert(
                key,
                callees(body, &type_table)
                    .into_iter()
                    .map(|c| c.key)
                    .collect(),
            );
        }
        own.insert(key, imports);
    }
    let authored_key = |key: &FreeFunctionName| {
        (functions.get(key)).is_some_and(|f| AuthoredKind::of(f).is_some())
    };
    // What each function the author did not write brings in, through what
    // it calls, up to the first function the author wrote.
    let mut through = own.clone();
    let mut callers: IndexMap<&FreeFunctionName, Vec<&FreeFunctionName>> = IndexMap::default();
    for (caller, callees) in &calls {
        if authored_key(caller) {
            continue;
        }
        for callee in callees.iter().filter(|callee| !authored_key(callee)) {
            callers.entry(callee).or_default().push(caller);
        }
    }
    let mut work: Vec<&FreeFunctionName> = through.keys().copied().collect();
    while let Some(callee) = work.pop() {
        let brought = through[callee].clone();
        for caller in callers.get(callee).into_iter().flatten() {
            let caller_brings = through.entry(caller).or_default();
            let before = caller_brings.len();
            caller_brings.extend(brought.iter().cloned());
            if caller_brings.len() != before {
                work.push(caller);
            }
        }
    }
    (functions.iter())
        .filter_map(|(key, func)| Some((key, func, AuthoredKind::of(func)?)))
        .map(|(key, func, kind)| {
            let reached = (calls.get(key).into_iter().flatten())
                .filter(|callee| !authored_key(callee))
                .filter_map(|callee| through.get(callee))
                .flatten();
            Authored {
                kind,
                module: func.module_source.clone(),
                span: func.span,
                brought: own[key].iter().chain(reached).cloned().collect(),
            }
        })
        .collect()
}

/// What the author wrote that a function holds.
enum AuthoredKind {
    /// A declaration, or an instance of one.
    Function,
    /// A global's initializer, judged whether or not anything reads it.
    Initializer,
}

impl AuthoredKind {
    fn of(func: &TirFunction) -> Option<Self> {
        if !func.module_source.is_program() || func.is_template() {
            return None;
        }
        if func.def_id.is_some() {
            return Some(Self::Function);
        }
        global_init_target(&func.name).map(|_| Self::Initializer)
    }

    fn noun(&self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Initializer => "initializer",
        }
    }
}

/// The CM imports a body calls directly, by identifier.
struct RawImports(Vec<String>);

impl TirRefVisitor for RawImports {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::CmRawCall { target, .. } = &expr.kind
            && let CmCallTarget::Import(identifier) = &**target
        {
            self.0.push(identifier.clone());
        }
        self.walk_expr(expr);
    }
}
