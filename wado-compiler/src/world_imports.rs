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
use crate::intrinsic::Intrinsic;
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::monomorphize::Instantiated;
use crate::name::{FunctionId, global_init_target};
use crate::nir_package::AmbientStream;
use crate::prelower_reach::{Callee, callees, function_key};
use crate::synthesis::effect_dispatch::unbound_routes;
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
/// brings in. Reads only the bodies those lead to.
fn brought_by_authored(flat: &FlatPackage, instantiated: &Instantiated) -> Vec<Authored> {
    let registry = &flat.cm_interface_registry;
    // A world function of a dependency component is under no interface.
    let interface_of = |identifier: &str| {
        let func = (registry.get_function(identifier))
            .expect("a raw call names a function the registry holds");
        func.interface().map(|interface| interface.path.clone())
    };
    let streams: IndexMap<Intrinsic, String> = AmbientStream::ALL
        .into_iter()
        .map(|stream| {
            let operation = stream.write_operation(registry);
            let interface = interface_of(&operation).expect("a stream write is an interface's");
            (stream.write_intrinsic(), interface)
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
    let made_of = |func: &TirFunction| {
        let template = instantiated.template_of(func)?;
        Some(*(templates.get(template)).expect("an instance's template is registered"))
    };
    let role_of = |key: &Node, func: &TirFunction| match key {
        Node::Template(id) if !instantiated.reached(id) => Role::Other,
        Node::Template(_) | Node::Function(_) => Role::of(func, || made_of(func).is_some()),
    };
    let mut roles: IndexMap<&Node, Role> = IndexMap::default();
    let mut own: Brought = IndexMap::default();
    let mut calls: IndexMap<&Node, IndexSet<&Node>> = IndexMap::default();
    let mut instance_of: IndexMap<&Node, &Node> = IndexMap::default();
    // What the author wrote, and what it leads to: nothing else is asked of.
    let judged: Vec<(&Node, AuthoredKind)> = (functions.iter())
        .filter_map(|(key, func)| match role_of(key, func) {
            Role::Judged(kind) => Some((key, kind)),
            Role::Instance | Role::Other => None,
        })
        .collect();
    let mut work: Vec<&Node> = judged.iter().map(|(key, _)| *key).collect();
    while let Some(key) = work.pop() {
        if own.contains_key(key) {
            continue;
        }
        let func = functions[key];
        roles.insert(key, role_of(key, func));
        if let Some(template) = made_of(func) {
            instance_of.insert(key, template);
            work.push(template);
        }
        let mut imports = IndexSet::default();
        if let Some(stream) = DeclarationLookup::from(func)
            .intrinsic()
            .and_then(|intrinsic| streams.get(&intrinsic))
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
                let mut unbound = UnboundCalls::new(flat);
                unbound.walk_block(body);
                imports.extend(unbound.interfaces);
                called.extend((unbound.functions.into_iter()).filter_map(|name| {
                    let (key, _) = functions.get_key_value(&Node::Function(name))?;
                    Some(key)
                }));
                called.extend(instantiated.closed_selections(id).map(|name| {
                    (functions.get_key_value(&Node::Function(name)))
                        .expect("a closed selection is instantiated")
                        .0
                }));
            }
            work.extend(&called);
            calls.insert(key, called);
        }
        own.insert(key, imports);
    }
    let reach = Reach {
        own,
        calls,
        roles,
        instance_of,
    };
    let handed = reach.settle();
    (judged.into_iter())
        .map(|(key, kind)| Authored {
            kind,
            module: functions[key].module_source.clone(),
            span: functions[key].span,
            brought: reach.gather(key, &handed),
        })
        .collect()
}

/// A function of the package, or a template, which has left it.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    Function(FunctionId),
    Template(TemplateId),
}

type Brought<'a> = IndexMap<&'a Node, IndexSet<String>>;

/// How a function's imports reach a report.
#[derive(Clone, Copy)]
enum Role {
    /// What the author wrote, judged as written and reported where it is.
    Judged(AuthoredKind),
    /// An instance of a template of the program: it hands its caller what the
    /// type arguments the caller wrote select, which the template does not.
    Instance,
    /// What the author did not write, or a template no root reaches: it hands
    /// its caller all it brings in.
    Other,
}

impl Role {
    fn of(func: &TirFunction, is_instance: impl FnOnce() -> bool) -> Self {
        if !func.module_source.is_program() {
            return Self::Other;
        }
        if is_instance() {
            return Self::Instance;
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

/// The own imports of each function the author wrote and of what it leads to,
/// and the functions each calls.
struct Reach<'a> {
    own: Brought<'a>,
    calls: IndexMap<&'a Node, IndexSet<&'a Node>>,
    roles: IndexMap<&'a Node, Role>,
    /// The template each instance was made of.
    instance_of: IndexMap<&'a Node, &'a Node>,
}

impl<'a> Reach<'a> {
    /// What `key` brings in itself and is handed by what it calls.
    fn gather(&self, key: &Node, handed: &Brought<'a>) -> IndexSet<String> {
        let from_callees = (self.calls.get(key).into_iter().flatten())
            .filter_map(|callee| handed.get(callee))
            .flatten();
        self.own[key].iter().chain(from_callees).cloned().collect()
    }

    /// What the instance `key` brings in and is handed beyond what its
    /// template brings in itself and is handed. A call the template makes
    /// selects a template, where the instance's selects an instance of it;
    /// that instance hands beyond what the template it was made of hands.
    fn gather_beyond_template(&self, key: &Node, handed: &Brought<'a>) -> IndexSet<String> {
        let template = self.instance_of[key];
        let template_calls = self.calls.get(template);
        let made_in_template =
            |node: &Node| template_calls.is_some_and(|calls| calls.contains(node));
        let mut brought: IndexSet<String> = (self.own[key].iter())
            .filter(|fq| !self.own[template].contains(*fq))
            .cloned()
            .collect();
        for callee in self.calls.get(key).into_iter().flatten() {
            if made_in_template(callee) {
                continue;
            }
            let Some(hands) = handed.get(callee) else {
                continue;
            };
            let generic = (self.instance_of.get(callee))
                .filter(|of| made_in_template(of))
                .and_then(|of| handed.get(of));
            brought.extend(
                (hands.iter())
                    .filter(|fq| generic.is_none_or(|generic| !generic.contains(*fq)))
                    .cloned(),
            );
        }
        brought
    }

    /// What each function hands its caller, to a fixed point.
    fn settle(&self) -> Brought<'a> {
        let mut callers: IndexMap<&Node, Vec<&'a Node>> = IndexMap::default();
        for (caller, callees) in &self.calls {
            for callee in callees {
                callers.entry(*callee).or_default().push(*caller);
            }
        }
        // A caller of an instance reads what the instance's template hands.
        for (instance, template) in &self.instance_of {
            let of_instance = callers.get(*instance).cloned().unwrap_or_default();
            callers.entry(*template).or_default().extend(of_instance);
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
                Role::Instance => match self.roles[self.instance_of[key]] {
                    Role::Judged(_) => self.gather_beyond_template(key, &handed),
                    Role::Instance | Role::Other => self.gather(key, &handed),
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

/// What the calls of a template reach, which only an instance's are bound to.
struct UnboundCalls<'a> {
    flat: &'a FlatPackage,
    /// The interfaces of the CM imports called.
    interfaces: IndexSet<String>,
    /// The functions an instance's calls may be bound to. An import's adapter
    /// exists only where some call reaches it.
    functions: IndexSet<FunctionId>,
}

impl<'a> UnboundCalls<'a> {
    fn new(flat: &'a FlatPackage) -> Self {
        Self {
            flat,
            interfaces: IndexSet::default(),
            functions: IndexSet::default(),
        }
    }
}

impl TirRefVisitor for UnboundCalls<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        let routes = unbound_routes(expr, self.flat);
        self.functions.extend(routes.functions);
        let call_sites = &self.flat.cm_call_sites;
        if routes.may_bind
            && let Some((key, _, import)) = call_sites.import_of(expr, self.flat)
        {
            let interface = import.interface().map(|interface| interface.path.clone());
            self.interfaces.extend(interface);
            self.functions.insert(call_sites.adapter_id(&key, import));
        }
        self.walk_expr(expr);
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
