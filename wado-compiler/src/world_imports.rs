//! What an entry may import: every CM interface a function of its program
//! brings in is one each world the entry targets can import.
//!
//! Judged after monomorphization, before any optimization, over the instances
//! and the templates they were made of: installing a handler builds closures
//! calling the handler's methods. A function reaches what it calls,
//! transitively, through the functions the author did not write. One the author
//! wrote, generic or not, is judged on its own as written, so each interface is
//! reported where it first comes in. A template's bound dispatch brings in
//! nothing; in an instance, where it names the impl a type argument selects,
//! what it brings in beyond the template is handed to the instance's caller.

use crate::canonical::CmCallTarget;
use crate::compiler_host::{Code, CompilerHost, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::monomorphize::Instantiated;
use crate::name::{FreeFunctionName, global_init_target};
use crate::nir_package::AmbientStream;
use crate::prelower_reach::{Callee, callees, function_key};
use crate::tir::{DeclarationLookup, TemplateId, TirExpr, TirExprKind, TirFunction};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::world_conformance::ImportBound;

/// Report each function an entry of `bounds` reaches that brings in a CM
/// interface a world the entry targets cannot import, unless `judged_apart`
/// holds that world for the function's module: another compile judges the
/// function against it. False once one is reported.
pub(crate) fn check_world_imports<H: CompilerHost>(
    flat: &FlatPackage,
    instantiated: &Instantiated,
    bounds: &[ImportBound],
    judged_apart: &IndexMap<ModuleSource, IndexSet<String>>,
    logger: &Logger<'_, H>,
) -> bool {
    let authored = brought_by_authored(flat, instantiated);
    // A declaration's `unchecked` twin is reported at the declaration too.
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

/// Every function of `flat` and every template the author wrote, with what it
/// brings in.
fn brought_by_authored(flat: &FlatPackage, instantiated: &Instantiated) -> Vec<Authored> {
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
    // Two blocks' templates may share a name, so a template is keyed by the
    // identity a call records.
    let borrowed: Vec<_> = (flat.functions.iter())
        .map(|f| (Node::Function(function_key(&f.borrow())), f.borrow()))
        .chain((instantiated.templates()).map(|(id, f)| (Node::Template(id.clone()), f.borrow())))
        .collect();
    let functions: IndexMap<Node, &TirFunction> = borrowed
        .iter()
        .map(|(node, func)| (node.clone(), &**func))
        .collect();
    let templates: IndexMap<TemplateId, &Node> = (functions.keys())
        .filter_map(|node| match node {
            Node::Function(_) => Some((functions[node].template_id()?, node)),
            Node::Template(id) => Some((id.clone(), node)),
        })
        .collect();
    // A call in a template names the template it selects, under a name no
    // function carries; a bound dispatch names neither, and brings in nothing.
    let resolve = |callee: Callee| {
        (functions
            .get_key_value(&Node::Function(callee.key))
            .map(|(key, _)| key))
        .or_else(|| templates.get(callee.template.as_ref()?).copied())
    };
    let type_table = flat.type_table.borrow();
    let mut own: Brought = IndexMap::default();
    let mut calls: IndexMap<&Node, IndexSet<&Node>> = IndexMap::default();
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
            let mut called: IndexSet<&Node> = (callees(body, &type_table).into_iter())
                .filter_map(resolve)
                .collect();
            if let Node::Template(id) = key {
                called.extend(instantiated.closed_selections(id).map(|name| {
                    (functions.get_key_value(&Node::Function(name)))
                        .expect("a closed selection is instantiated")
                        .0
                }));
            }
            calls.insert(key, called);
        }
        own.insert(key, imports);
    }
    let roles: IndexMap<&Node, Role> = (functions.iter())
        .map(|(key, func)| (key, Role::of(func, instantiated, &templates)))
        .collect();
    let reach = Reach { own, calls, roles };
    let handed = reach.settle();
    (functions.iter())
        .filter_map(|(key, func)| match reach.roles[key] {
            Role::Judged(kind) => Some(Authored {
                kind,
                module: func.module_source.clone(),
                span: func.span,
                brought: reach.gather(key, &handed),
            }),
            Role::Instance(_) | Role::Other => None,
        })
        .collect()
}

/// A function of the package, or a template, which has left it.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    Function(FreeFunctionName),
    Template(TemplateId),
}

type Brought<'a> = IndexMap<&'a Node, IndexSet<String>>;

/// How a function's imports reach a report.
#[derive(Clone, Copy)]
enum Role<'a> {
    /// What the author wrote, judged as written and reported where it is.
    Judged(AuthoredKind),
    /// An instance of the template named: it hands its caller what the type
    /// arguments the caller wrote select, which the template does not call.
    Instance(&'a Node),
    /// What the author did not write: it hands its caller all it brings in.
    Other,
}

impl<'a> Role<'a> {
    fn of(
        func: &TirFunction,
        instantiated: &Instantiated,
        templates: &IndexMap<TemplateId, &'a Node>,
    ) -> Self {
        if !func.module_source.is_program() {
            return Self::Other;
        }
        if let Some(template) = instantiated.template_of(func) {
            return Self::Instance(
                templates
                    .get(template)
                    .expect("an instance's template is registered"),
            );
        }
        if func.def_id.is_some() {
            return Self::Judged(AuthoredKind::Function);
        }
        match global_init_target(&func.name) {
            Some(_) => Self::Judged(AuthoredKind::Initializer),
            None => Self::Other,
        }
    }
}

/// Every function's own imports and the functions it calls.
struct Reach<'a> {
    own: Brought<'a>,
    calls: IndexMap<&'a Node, IndexSet<&'a Node>>,
    roles: IndexMap<&'a Node, Role<'a>>,
}

impl<'a> Reach<'a> {
    /// What `key` brings in itself and is handed by what it calls.
    fn gather(&self, key: &Node, handed: &Brought<'a>) -> IndexSet<String> {
        self.gather_beyond(key, None, handed)
    }

    /// What `key` brings in and is handed beyond what `template` brings in
    /// itself and calls.
    fn gather_beyond(
        &self,
        key: &Node,
        template: Option<&Node>,
        handed: &Brought<'a>,
    ) -> IndexSet<String> {
        let template_own = template.map(|template| &self.own[template]);
        let template_calls = template.and_then(|template| self.calls.get(template));
        let own = (self.own[key].iter())
            .filter(|fq| template_own.is_none_or(|own| !own.contains(*fq)));
        let from_callees = (self.calls.get(key).into_iter().flatten())
            .filter(|callee| template_calls.is_none_or(|calls| !calls.contains(*callee)))
            .filter_map(|callee| handed.get(callee))
            .flatten();
        own.chain(from_callees).cloned().collect()
    }

    /// What each function hands its caller, to a fixed point.
    fn settle(&self) -> Brought<'a> {
        let mut callers: IndexMap<&Node, Vec<&'a Node>> = IndexMap::default();
        for (caller, callees) in &self.calls {
            for callee in callees {
                callers.entry(*callee).or_default().push(*caller);
            }
        }
        let mut handed: Brought<'a> = IndexMap::default();
        let mut work: Vec<&'a Node> = self.own.keys().copied().collect();
        while let Some(key) = work.pop() {
            let hands = match self.roles[key] {
                Role::Judged(_) => continue,
                Role::Other => self.gather(key, &handed),
                // What the template brings in is reported where the template
                // is judged, closed selections included; an instance hands on
                // only what its own type arguments select.
                Role::Instance(template) => match self.roles[template] {
                    Role::Judged(_) => self.gather_beyond(key, Some(template), &handed),
                    Role::Instance(_) | Role::Other => self.gather(key, &handed),
                },
            };
            if handed.get(key) != Some(&hands) {
                handed.insert(key, hands);
                work.extend(callers.get(key).into_iter().flatten());
            }
        }
        handed
    }
}

/// What the author wrote that a function holds.
#[derive(Clone, Copy)]
enum AuthoredKind {
    /// A declaration, generic or not.
    Function,
    /// A global's initializer, judged whether or not anything reads it.
    Initializer,
}

impl AuthoredKind {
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
