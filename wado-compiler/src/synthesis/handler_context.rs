//! Passes the installed handlers from caller to callee as one hidden argument.
//!
//! `effect_dispatch` leaves two nodes: a [`TirExprKind::ContextSlot`] reads the
//! handler installed for an effect, and a [`TirExprKind::WithContext`] runs a
//! body with some of them replaced. This pass finds who needs the handlers,
//! gives those functions and every function value a last parameter holding a
//! `&$Context`, and turns the two nodes into plain field reads and records.
//!
//! Code no Wado function calls starts with the empty context. So does a
//! callback, unless the host makes it during a call of the program's: such a
//! call leaves its context in a global for the callback to read. See WEP
//! 2026-12-26 (Handler Context).

use std::rc::Rc;

use crate::ast::Visibility;
use crate::canonical::CmCallTarget;
use crate::compiler_item::CompilerItem;
use crate::component_model::CmFunctionInfo;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    CONTEXT_LOCAL, CONTEXT_STRUCT, FreeFunctionName, HOST_CONTEXT_GLOBAL, global_init_target,
    is_cm_callback_func_name,
};
use crate::prelower_reach::{function_key, minted_callee};
use crate::reflect_marker::bridge_callee;
use crate::synthesis::common::{
    block, case_arm, expr_stmt, let_stmt, local_ref, option_none, option_some, ref_expr,
    struct_literal, synth_param, synth_span,
};
use crate::tir::{
    CallArg, ContextInstall, DeclarationLookup, FunctionKind, FunctionRef, GlobalInit, StructDef,
    TirBlock, TirExpr, TirExprKind, TirField, TirFunction, TirGlobal, TirLocal, TirStmt, TirStruct,
    TypeId, field_access,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor, remap_block_locals, remap_locals};
use crate::type_table::TypeTable;

/// Give every function that needs it the context of its caller, and expand
/// every context node.
pub fn pass_handlers(flat: &mut FlatPackage) {
    let live = live_slots(flat);
    if live.is_empty() {
        for func in &flat.functions {
            if let Some(body) = &mut func.borrow_mut().body {
                Dissolver.visit_block(body);
            }
        }
        return;
    }
    let crossings = Crossings::of(flat);
    let mut needs = Needs::solve(flat, &live, &crossings);
    let context = Context::mint(flat, &live);
    needs.follow_types(&mut flat.type_table.borrow_mut());
    let table = flat.type_table.borrow();
    let writer = Writer {
        flat,
        table: &table,
        context: &context,
        needs: &needs,
        crossings: &crossings,
    };
    for func in &flat.functions {
        writer.write_function(&mut func.borrow_mut());
    }
}

/// The slots some `with` fills and some surviving operation reads.
fn live_slots(flat: &FlatPackage) -> Vec<u32> {
    struct Installed(IndexSet<u32>);
    impl TirRefVisitor for Installed {
        fn visit_expr(&mut self, expr: &TirExpr) {
            if let TirExprKind::WithContext { installs, .. } = &expr.kind {
                self.0.extend(installs.iter().map(|install| install.slot));
            }
            self.walk_expr(expr);
        }
    }
    let mut read = IndexSet::default();
    let mut installed = Installed(IndexSet::default());
    for func in &flat.functions {
        let func = func.borrow();
        if let Some(slot) = dispatched_slot(flat, &function_key(&func)) {
            read.insert(slot);
        } else if let Some(body) = &func.body {
            installed.visit_block(body);
        }
    }
    let mut live: Vec<u32> = read.intersection(&installed.0).copied().collect();
    live.sort_unstable();
    live
}

/// The slot `func` reads, if it is an operation's dispatcher.
fn dispatched_slot(flat: &FlatPackage, func: &FreeFunctionName) -> Option<u32> {
    (func.module_source == flat.entry_module_source)
        .then(|| flat.handler_slots.read_by(&func.name))
        .flatten()
}

/// Leaves a program no handler answers with the bodies its contexts wrap.
struct Dissolver;

impl TirMutVisitor for Dissolver {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::ContextSlot { .. } => expr.kind = TirExprKind::Null,
            TirExprKind::WithContext { body, .. } => {
                expr.kind = TirExprKind::Block(TirBlock {
                    stmts: std::mem::take(&mut body.stmts),
                    span: body.span,
                });
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// How a raw call lets the host call the program back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Crossing {
    /// The page may run a listener before a web import returns.
    Web,
    /// A dependency may call a handler of the program before it returns.
    Dependency,
    /// The task waits, and a dependency it called may call a handler meanwhile.
    Wait,
}

/// The calls during which the host may call the program back.
struct Crossings {
    /// The imports that may, by identifier.
    imports: IndexMap<String, Crossing>,
    /// Whether a dependency may call back during a wait: only a call of an
    /// `async` function leaves it running then.
    answers_while_waiting: bool,
}

impl Crossings {
    fn of(flat: &FlatPackage) -> Self {
        struct Imports<'a> {
            flat: &'a FlatPackage,
            answered: IndexSet<&'a str>,
            found: Crossings,
        }
        impl Imports<'_> {
            /// Whether a dependency providing `func` imports an interface a
            /// handler of the program answers.
            fn may_call_handler(&self, func: &CmFunctionInfo) -> bool {
                func.interface().is_some_and(|interface| {
                    self.flat
                        .cm_interface_registry
                        .host_leaf_imports_for(&interface.path)
                        .iter()
                        .any(|import| self.answered.contains(import.as_str()))
                })
            }
        }
        impl TirRefVisitor for Imports<'_> {
            fn visit_expr(&mut self, expr: &TirExpr) {
                if let TirExprKind::CmRawCall { target, .. } = &expr.kind
                    && let CmCallTarget::Import(id) = &**target
                {
                    let registry = &self.flat.cm_interface_registry;
                    let func = registry
                        .get_function(id)
                        .expect("an adapter calls a registered import");
                    if registry.is_extern_import(func) {
                        self.found.imports.insert(id.clone(), Crossing::Web);
                    } else if self.may_call_handler(func) {
                        self.found.imports.insert(id.clone(), Crossing::Dependency);
                        self.found.answers_while_waiting |= func.is_async;
                    }
                }
                self.walk_expr(expr);
            }
        }
        let mut imports = Imports {
            flat,
            answered: flat.component_plan.answered_interfaces(),
            found: Crossings {
                imports: IndexMap::default(),
                answers_while_waiting: false,
            },
        };
        for func in &flat.functions {
            if let Some(body) = &func.borrow().body {
                imports.visit_block(body);
            }
        }
        imports.found
    }

    fn of_call(&self, flat: &FlatPackage, kind: &TirExprKind) -> Option<Crossing> {
        let waits = match kind {
            TirExprKind::CmRawCall { target, .. } => match &**target {
                CmCallTarget::Import(id) => return self.imports.get(id).copied(),
                CmCallTarget::Canonical(intrinsic) => intrinsic.suspends(),
            },
            TirExprKind::Call { func, .. } => {
                let declared = DeclarationLookup::from(&**func);
                declared.intrinsic().is_some() && flat.builtin_declarations.may_suspend(declared)
            }
            _ => false,
        };
        (waits && self.answers_while_waiting).then_some(Crossing::Wait)
    }
}

/// Who calls a function, where no Wado code does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostEntry {
    /// A closure's callback, which a web import may run before it returns.
    Web,
    /// A handler's entry for a dependency.
    Dependency,
    /// Anything the host calls on its own account, and a global's initializer.
    Alone,
}

fn host_entry(flat: &FlatPackage, func: &TirFunction) -> Option<HostEntry> {
    let answers_dependency = || {
        flat.component_plan
            .guest_callbacks
            .iter()
            .any(|callback| callback.core_func_name == func.name)
    };
    if is_cm_callback_func_name(&func.name) {
        Some(HostEntry::Web)
    } else if func.is_cm_export && answers_dependency() {
        Some(HostEntry::Dependency)
    } else if func.is_cm_export
        || (func.is_export && flat.wasm_module_sources.contains_key(&func.module_source))
        || global_init_target(&func.name).is_some()
    {
        Some(HostEntry::Alone)
    } else {
        None
    }
}

/// What may read the context of whoever runs it: a function, or any value of a
/// function type.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    Function(FreeFunctionName),
    Value(TypeId),
}

/// Who needs the context.
#[derive(Default)]
struct Needs {
    nodes: IndexSet<Node>,
    /// Whether some entry of the host's reads the context an import call
    /// leaves it, per who calls that entry.
    web: bool,
    dependency: bool,
}

impl Needs {
    fn solve(flat: &FlatPackage, live: &[u32], crossings: &Crossings) -> Self {
        let table = flat.type_table.borrow();
        let mut edges = Edges {
            flat,
            table: &table,
            crossings,
            node: Node::Value(TypeTable::UNIT),
            callers: IndexMap::default(),
            crossing: Vec::new(),
        };
        let mut entries: Vec<(HostEntry, Node)> = Vec::new();
        let mut work: Vec<Node> = Vec::new();
        // What `lower` calls with no context: none performs a handled effect,
        // though one may wait, as a panic does to report itself.
        let mut uncontexted: IndexSet<Node> = IndexSet::default();
        for func in &flat.functions {
            let func = func.borrow();
            let key = function_key(&func);
            let node = Node::Function(key.clone());
            entries.extend(host_entry(flat, &func).map(|entry| (entry, node.clone())));
            if dispatched_slot(flat, &key).is_some_and(|slot| live.contains(&slot)) {
                work.push(node.clone());
            }
            // `lower` writes an `index_assign` only for one a body names, and
            // for elements whose drop runs no code of the program's.
            if minted_callee(&func) && func.compiler_item != Some(CompilerItem::ListIndexAssign) {
                uncontexted.insert(node.clone());
            }
            if let Some(body) = &func.body {
                edges.node = node;
                edges.visit_block(body);
            }
        }
        let Edges {
            callers, crossing, ..
        } = edges;
        let mut needs = Self::default();
        let mut performs = true;
        loop {
            while let Some(node) = work.pop() {
                if uncontexted.contains(&node) {
                    assert!(!performs, "`lower` calls what performs a handled effect");
                } else if needs.nodes.insert(node.clone()) {
                    work.extend(callers.get(&node).into_iter().flatten().cloned());
                }
            }
            performs = false;
            let reads = |by: HostEntry| {
                entries
                    .iter()
                    .any(|(entry, node)| *entry == by && needs.nodes.contains(node))
            };
            (needs.web, needs.dependency) = (reads(HostEntry::Web), reads(HostEntry::Dependency));
            work.extend(
                crossing
                    .iter()
                    .filter(|(crossing, node)| {
                        needs.crossing(*crossing)
                            && !needs.nodes.contains(node)
                            && !uncontexted.contains(node)
                    })
                    .map(|(_, node)| node.clone()),
            );
            if work.is_empty() {
                break;
            }
        }
        needs
    }

    /// Name each function type as it is once it takes the context.
    fn follow_types(&mut self, table: &mut TypeTable) {
        self.nodes = std::mem::take(&mut self.nodes)
            .into_iter()
            .map(|node| match node {
                Node::Value(ty) => Node::Value(table.erase_type(ty)),
                Node::Function(_) => node,
            })
            .collect();
    }

    fn function(&self, key: &FreeFunctionName) -> bool {
        self.nodes.contains(&Node::Function(key.clone()))
    }

    fn value(&self, ty: TypeId) -> bool {
        self.nodes.contains(&Node::Value(ty))
    }

    /// Whether `crossing` leaves its context to the host: only for an entry
    /// that reads it.
    fn crossing(&self, crossing: Crossing) -> bool {
        match crossing {
            Crossing::Web => self.web,
            Crossing::Dependency | Crossing::Wait => self.dependency,
        }
    }

    /// Whether the call `func` names reaches a function that needs it, through
    /// the bridge `lower` turns a marker into where it is one.
    fn callee(&self, table: &TypeTable, func: &FunctionRef, type_args: &[TypeId]) -> bool {
        callees(table, func, type_args).any(|key| self.function(&key))
    }
}

/// The functions a call naming `func` runs.
fn callees<'a>(
    table: &'a TypeTable,
    func: &'a FunctionRef,
    type_args: &'a [TypeId],
) -> impl Iterator<Item = FreeFunctionName> + 'a {
    let bridge = bridge_callee(table, func, type_args)
        .map(|bridge| FreeFunctionName::from_module_source(&bridge.module_source, &bridge.name));
    std::iter::once(FreeFunctionName::from_module_source(
        &func.module_source,
        &func.name,
    ))
    .chain(bridge)
}

/// The function type `ty` is, whatever references hold it.
fn function_type(table: &TypeTable, ty: TypeId) -> TypeId {
    table.peel_spelled_refs(ty)
}

/// The call graph, from each node to those running it.
struct Edges<'a> {
    flat: &'a FlatPackage,
    table: &'a TypeTable,
    crossings: &'a Crossings,
    /// What the walk stands in.
    node: Node,
    callers: IndexMap<Node, Vec<Node>>,
    crossing: Vec<(Crossing, Node)>,
}

impl Edges<'_> {
    fn runs(&mut self, callee: Node) {
        let caller = self.node.clone();
        self.callers.entry(callee).or_default().push(caller);
    }
}

impl TirRefVisitor for Edges<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some(crossing) = self.crossings.of_call(self.flat, &expr.kind) {
            self.crossing.push((crossing, self.node.clone()));
        }
        match &expr.kind {
            TirExprKind::Call {
                func, type_args, ..
            } => {
                for callee in callees(self.table, func, type_args) {
                    self.runs(Node::Function(callee));
                }
            }
            TirExprKind::IndirectCall { callee, .. } => {
                self.runs(Node::Value(function_type(self.table, callee.type_id)));
            }
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => {
                let held =
                    Node::Function(FreeFunctionName::from_module_source(module_source, name));
                let value = Node::Value(function_type(self.table, expr.type_id));
                self.callers.entry(held).or_default().push(value);
            }
            TirExprKind::Closure { .. } => {
                let value = Node::Value(function_type(self.table, expr.type_id));
                let outer = std::mem::replace(&mut self.node, value);
                self.walk_expr(expr);
                self.node = outer;
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// The record type of the installed handlers and the globals holding one.
struct Context {
    /// `$Context`.
    record: TypeId,
    /// `&$Context`, what every context argument is.
    ty: TypeId,
    /// `Option<&$Context>`, the type of the global a host entry reads.
    host: TypeId,
    /// Each live slot, with its field's name and type, in field order.
    fields: IndexMap<u32, (String, TypeId)>,
    /// The fields of a context with no handler installed.
    empty: Vec<(String, TirExpr)>,
    module: ModuleSource,
}

impl Context {
    /// Declare the record and the globals, and give every function type the
    /// context as its last parameter.
    fn mint(flat: &mut FlatPackage, live: &[u32]) -> Self {
        let module = flat.entry_module_source.clone();
        let span = synth_span();
        let (def, record, ty, host) = {
            let mut table = flat.type_table.borrow_mut();
            let def = StructDef::Anon(
                table.intern_synthetic_struct(module.clone(), CONTEXT_STRUCT.to_string()),
            );
            let record = table.make_struct(def);
            let ty = table.make_ref(record);
            (def, record, ty, table.make_option(ty))
        };
        let mut fields: IndexMap<u32, (String, TypeId)> = live
            .iter()
            .map(|&slot| {
                let slot_of = &flat.handler_slots.slots[slot as usize];
                (slot, (slot_of.label.clone(), slot_of.record))
            })
            .collect();
        flat.structs.push(TirStruct {
            def,
            type_args: Vec::new(),
            name: CONTEXT_STRUCT.to_string(),
            module_source: module.clone(),
            visibility: Visibility::Private,
            type_params: Vec::new(),
            monomorph_info: None,
            fields: (0..)
                .zip(fields.values())
                .map(|(index, (name, ty))| {
                    TirField::plain(name.clone(), Visibility::Private, *ty, index, span)
                })
                .collect(),
            span,
            wire_name_policy: None,
            doc: None,
        });
        flat.pass_context(ty);
        let table = Rc::clone(&flat.type_table);
        let mut table = table.borrow_mut();
        for (_, field) in fields.values_mut() {
            *field = table.erase_type(*field);
        }
        let mut context = Self {
            record,
            ty,
            host,
            fields,
            empty: Vec::new(),
            module: module.clone(),
        };

        let none = |(name, ty): &(String, TypeId)| {
            (name.clone(), option_none(*ty, table.compiler_items()))
        };
        context.empty = context.fields.values().map(none).collect();
        flat.globals.push(TirGlobal {
            name: HOST_CONTEXT_GLOBAL.to_string(),
            ty: host,
            init: GlobalInit::Direct(TirExpr::new(TirExprKind::Null, host, span)),
            param: None,
            wado_mutable: true,
            visibility: Visibility::Private,
            module_source: module,
            span,
        });
        context
    }

    /// `&$Context { fields }`.
    fn built(&self, fields: impl IntoIterator<Item = (String, TirExpr)>) -> TirExpr {
        let record = struct_literal(self.record, CONTEXT_STRUCT, fields);
        ref_expr(record, self.ty, synth_span())
    }

    /// A literal rather than a global holding one, so the optimizer sees that
    /// no handler answers.
    fn empty(&self) -> TirExpr {
        self.built(self.empty.iter().cloned())
    }

    fn host(&self) -> TirExpr {
        let kind = TirExprKind::GlobalVarGet {
            module_source: self.module.clone(),
            name: HOST_CONTEXT_GLOBAL.to_string(),
        };
        TirExpr::new(kind, self.host, synth_span())
    }

    fn set_host(&self, value: TirExpr) -> TirStmt {
        expr_stmt(TirExpr::new(
            TirExprKind::GlobalVarSet {
                module_source: self.module.clone(),
                name: HOST_CONTEXT_GLOBAL.to_string(),
                value: Box::new(value),
            },
            TypeTable::UNIT,
            synth_span(),
        ))
    }

    fn param(&self) -> TirLocal {
        TirLocal {
            name: CONTEXT_LOCAL.to_string(),
            type_id: self.ty,
            is_mut: false,
            span: synth_span(),
        }
    }
}

/// The context at a point of a body.
#[derive(Clone, Copy)]
enum Current {
    /// No handler is installed.
    Empty,
    /// What `local` holds.
    Held(u32),
    /// What a `with` around this point makes, in a local once something reads
    /// it.
    Made(Option<u32>),
}

/// A function's locals, or a closure's, while its body is rewritten.
struct Frame {
    current: Current,
    /// The index the next local takes.
    next: u32,
    /// Those added.
    added: Vec<TirLocal>,
}

impl Frame {
    fn add(&mut self, name: &str, type_id: TypeId) -> u32 {
        self.added.push(TirLocal {
            name: name.to_string(),
            type_id,
            is_mut: false,
            span: synth_span(),
        });
        self.next += 1;
        self.next - 1
    }
}

struct Writer<'a> {
    flat: &'a FlatPackage,
    table: &'a TypeTable,
    context: &'a Context,
    needs: &'a Needs,
    crossings: &'a Crossings,
}

impl Writer<'_> {
    fn write_function(&self, func: &mut TirFunction) {
        if let FunctionKind::FnCanonicalDispatch { arity, .. } = &mut func.kind {
            *arity += 1;
        }
        let needed = self.needs.function(&function_key(func));
        let entry = host_entry(self.flat, func);
        let position = u32::try_from(func.params.len()).expect("parameter count");
        if needed && entry.is_none() {
            let param = self.context.param();
            func.params
                .push(synth_param(&param.name, position, param.type_id));
            if let Some(body) = &mut func.body {
                remap_block_locals(body, past(position));
            }
            func.locals.insert(position as usize, param);
            func.local_count += 1;
            shift_indices(position, &mut func.address_taken_locals);
        }
        let Some(body) = &mut func.body else {
            return;
        };
        let mut frame = Frame {
            current: Current::Empty,
            next: func.local_count,
            added: Vec::new(),
        };
        let mut start = None;
        match entry {
            None if needed => frame.current = Current::Held(position),
            Some(HostEntry::Web | HostEntry::Dependency) if needed => {
                let local = frame.add(CONTEXT_LOCAL, self.context.ty);
                frame.current = Current::Held(local);
                start = Some(self.host_context(local, &mut frame));
            }
            _ => {}
        }
        let mut body_writer = BodyWriter {
            shared: self,
            frame,
        };
        body_writer.visit_block(body);
        body.stmts.splice(0..0, start);
        let Frame { next, added, .. } = body_writer.frame;
        if !added.is_empty() {
            assert_eq!(
                func.locals.len(),
                func.local_count as usize,
                "`{}` lists every local",
                func.name
            );
            func.locals.extend(added);
            func.local_count = next;
        }
    }

    /// `let ctx = match $host_context { Some(c) => c, None => &$Context { .. } }`.
    fn host_context(&self, local: u32, frame: &mut Frame) -> TirStmt {
        let (some, none) = {
            let items = self.table.compiler_items();
            let case = |item| {
                let (_, _, name, index) = items.require_variant_case(item);
                (name.to_string(), index)
            };
            (
                case(CompilerItem::OptionSome),
                case(CompilerItem::OptionNone),
            )
        };
        let Context { ty, host, .. } = *self.context;
        let held = frame.add(CONTEXT_LOCAL, ty);
        let value = |expr| vec![expr_stmt(expr)];
        let mut arms = vec![
            case_arm(
                host,
                some.0,
                some.1,
                ty,
                Some((CONTEXT_LOCAL.to_string(), held)),
                value(local_ref(held, CONTEXT_LOCAL, ty)),
            ),
            case_arm(
                host,
                none.0,
                none.1,
                TypeTable::UNIT,
                None,
                value(self.context.empty()),
            ),
        ];
        for arm in &mut arms {
            arm.body.type_id = ty;
        }
        let choice = TirExpr::new(
            TirExprKind::Match {
                expr: Box::new(self.context.host()),
                arms,
            },
            ty,
            synth_span(),
        );
        let_stmt(CONTEXT_LOCAL, local, ty, choice)
    }
}

/// Where each local moves to make room for a parameter at `position`.
fn past(position: u32) -> impl Fn(u32) -> u32 {
    move |local| local + u32::from(local >= position)
}

fn shift_indices(position: u32, indices: &mut IndexSet<u32>) {
    *indices = std::mem::take(indices)
        .into_iter()
        .map(past(position))
        .collect();
}

struct BodyWriter<'a, 'b> {
    shared: &'b Writer<'a>,
    frame: Frame,
}

impl BodyWriter<'_, '_> {
    /// The context at this point, read.
    fn read(&mut self) -> TirExpr {
        let context = self.shared.context;
        let local = match self.frame.current {
            Current::Empty => return context.empty(),
            Current::Held(local) | Current::Made(Some(local)) => local,
            Current::Made(None) => {
                let local = self.frame.add(CONTEXT_LOCAL, context.ty);
                self.frame.current = Current::Made(Some(local));
                local
            }
        };
        local_ref(local, CONTEXT_LOCAL, context.ty)
    }

    /// What the slot `slot` holds at this point, or `None` where no handler of
    /// its effect is ever installed.
    fn read_slot(&mut self, slot: u32) -> Option<TirExpr> {
        let shared = self.shared;
        let (index, _, (name, ty)) = shared.context.fields.get_full(&slot)?;
        let index = u32::try_from(index).expect("a program's effects are few");
        Some(field_access(
            self.read(),
            index,
            name.clone(),
            *ty,
            synth_span(),
            shared.table,
        ))
    }

    /// `body` under the context here with `installs` replaced. Where nothing in
    /// it reads the context, the handlers are not even made.
    fn under(&mut self, installs: Vec<ContextInstall>, mut body: TirBlock) -> TirBlock {
        let outer = std::mem::replace(&mut self.frame.current, Current::Made(None));
        self.visit_block(&mut body);
        let made = std::mem::replace(&mut self.frame.current, outer);
        let Current::Made(Some(local)) = made else {
            return body;
        };
        let context = self.shared.context;
        let mut installed: IndexMap<u32, TirExpr> = installs
            .into_iter()
            .map(|install| (install.slot, install.record))
            .collect();
        let fields: Vec<(String, TirExpr)> = context
            .fields
            .iter()
            .map(|(&slot, (name, _))| {
                let value = match installed.swap_remove(&slot) {
                    Some(mut record) => {
                        self.visit_expr(&mut record);
                        record
                    }
                    None => self.read_slot(slot).expect("a field is a live slot"),
                };
                (name.clone(), value)
            })
            .collect();
        let made = let_stmt(CONTEXT_LOCAL, local, context.ty, context.built(fields));
        body.stmts.insert(0, made);
        body
    }

    /// Leave the context in the global a host entry reads for as long as the
    /// call `expr` lasts.
    fn cross(&mut self, expr: &mut TirExpr, crossing: Crossing) {
        let context = self.shared.context;
        let table = self.shared.table;
        let given = option_some(self.read(), context.host, table.compiler_items());
        let mut stmts = Vec::new();
        // Calls of imports nest. Waits of different tasks overlap, so what was
        // there may be the context of a task that has ended since.
        let after = if crossing == Crossing::Wait {
            option_none(context.host, table.compiler_items())
        } else {
            let saved = self.frame.add("$saved_context", context.host);
            stmts.push(let_stmt(
                "$saved_context",
                saved,
                context.host,
                context.host(),
            ));
            local_ref(saved, "$saved_context", context.host)
        };
        stmts.push(context.set_host(given));
        let (ty, span) = (expr.type_id, expr.span);
        let call = expr.take();
        if ty == TypeTable::UNIT {
            stmts.push(expr_stmt(call));
            stmts.push(context.set_host(after));
        } else {
            let answer = self.frame.add("$answer", ty);
            stmts.push(let_stmt("$answer", answer, ty, call));
            stmts.push(context.set_host(after));
            stmts.push(expr_stmt(local_ref(answer, "$answer", ty)));
        }
        *expr = TirExpr::new(TirExprKind::Block(block(stmts)), ty, span);
    }
}

impl TirMutVisitor for BodyWriter<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        let shared = self.shared;
        match &mut expr.kind {
            TirExprKind::ContextSlot { slot } => {
                let slot = *slot;
                expr.kind = self
                    .read_slot(slot)
                    .map_or(TirExprKind::Null, |held| held.kind);
                return;
            }
            TirExprKind::WithContext { installs, body } => {
                let installs = std::mem::take(installs);
                let body = std::mem::replace(body, block(Vec::new()));
                expr.kind = TirExprKind::Block(self.under(installs, body));
                return;
            }
            TirExprKind::Closure {
                params,
                body,
                address_taken_locals,
                body_locals,
                ..
            } => {
                let position = u32::try_from(params.len()).expect("parameter count");
                remap_locals(body, past(position));
                shift_indices(position, address_taken_locals);
                params.push(shared.context.param());
                let count = params.len() + body_locals.len();
                let frame = Frame {
                    current: Current::Held(position),
                    next: u32::try_from(count).expect("local count"),
                    added: Vec::new(),
                };
                let outer = std::mem::replace(&mut self.frame, frame);
                self.visit_expr(body);
                body_locals.extend(std::mem::replace(&mut self.frame, outer).added);
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
        match &mut expr.kind {
            TirExprKind::Call {
                func,
                type_args,
                args,
            } if shared.needs.callee(shared.table, func, type_args) => {
                args.push(CallArg::new(self.read(), false));
            }
            TirExprKind::IndirectCall { callee, args } => {
                let reads = function_type(shared.table, callee.type_id);
                args.push(if shared.needs.value(reads) {
                    self.read()
                } else {
                    shared.context.empty()
                });
            }
            _ => {}
        }
        let crossed = shared.crossings.of_call(shared.flat, &expr.kind);
        if let Some(crossing) = crossed.filter(|&crossing| shared.needs.crossing(crossing)) {
            self.cross(expr, crossing);
        }
    }
}
