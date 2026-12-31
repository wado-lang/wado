//! Optimizer remarks (WEP 2026-06-03): the costs that survive optimization and
//! would otherwise be invisible while coding — a value-semantic copy, a branch a
//! build-time parameter still decides, a block or call computing a constant at
//! run time.
//!
//! NIR is the last IR carrying per-expression spans and `wir_build` lowers these
//! one-to-one, so walking optimized NIR yields exact source locations. Detection
//! covers the entry package's code alone: a dependency's internals would drown
//! out the program. Which code that is, a span's own parse says, not the
//! function holding it: a splice moves a callee's body, and its spans with it,
//! into a caller of another module. So a remark stays where its cost was written
//! whatever the inliner chose.

use cranelift_entity::EntityRef;

use crate::ast::AstIdSpace;
use crate::call_args::CallArgs;
use crate::compiler_trace;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::{ModuleSource, ParseModules};
use crate::nir::{FuncId, FunctionKind, FunctionRef, NirFunction, NirUnaryOp};
use crate::nir_arena::{ArenaCallArg, Body, ExprId, ExprKind, NodeRef, Operand, StmtKind};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueId;
use crate::niri::{
    build_callee_map, build_ctfe_builtin_map, is_ctfe_runnable, materializing_globals,
    region_queries,
};
use crate::optimize::arena_query::{MarkerBuiltins, RareRuns, copy_edge};
use crate::optimize::is_constant_arg;
use crate::parallel::Executor;
use crate::rarity::Rarity;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

/// A single optimizer remark: a residual cost with its source span.
pub struct Remark {
    /// The remark text, without the `remark:` prefix the logger adds.
    pub message: String,
    /// The module whose text the span indexes, which names the file where the
    /// span's parse cannot: a synthetic span, or a synthetic entry (`<stdin>`)
    /// with no path.
    pub module: ModuleSource,
    /// Where the cost survives, in the original source.
    pub span: Span,
}

/// The remarks a walk found, each once. A body spliced into several callers
/// carries its spans into each, and one cost written once is one remark.
#[derive(Default)]
struct RemarkSink {
    seen: IndexSet<(ModuleSource, Span, String, usize)>,
    remarks: Vec<Remark>,
}

impl RemarkSink {
    fn push(&mut self, remark: Remark) {
        self.push_nth(remark, 0);
    }

    /// Push the `nth` of the like remarks one instance of their span makes, so
    /// two costs written at one place stay two, while a splice of that place
    /// repeats the same `nth`s.
    fn push_nth(&mut self, remark: Remark, nth: usize) {
        if self.is_new(&remark, nth) {
            self.remarks.push(remark);
        }
    }

    /// Whether the walk meets the `nth` of the remarks like `remark` for the
    /// first time.
    fn is_new(&mut self, remark: &Remark, nth: usize) -> bool {
        self.seen.insert((
            remark.module.clone(),
            remark.span,
            remark.message.clone(),
            nth,
        ))
    }
}

/// Where the entry package's code is: the module each span indexes, and the
/// functions holding any of it, their own or spliced in.
pub struct EntryCode<'a> {
    parses: &'a ParseModules,
    /// By function index; every collector walks only these bodies.
    holders: Vec<bool>,
}

impl<'a> EntryCode<'a> {
    pub fn new(package: &NirPackage, parses: &'a ParseModules) -> Self {
        let mut entry = Self {
            parses,
            holders: Vec::new(),
        };
        entry.holders = package
            .functions
            .iter()
            .map(|f| {
                let func = f.borrow();
                func.body
                    .as_ref()
                    .is_some_and(|body| entry.holds_any(&func, body))
            })
            .collect();
        entry
    }

    /// The entry package's module whose text `span` indexes, or `None` for
    /// another package's. A synthesized span answers with `home`, the module of
    /// the function holding it.
    fn module_of<'s>(&'s self, span: Span, home: &'s ModuleSource) -> Option<&'s ModuleSource> {
        Some(self.parses.module_of_span(span, home)).filter(|module| module.is_entry_package())
    }

    fn holds_any(&self, func: &NirFunction, body: &Body) -> bool {
        func.module_source.is_entry_package()
            || body
                .find_in_nodes_under(NodeRef::Block(body.root()), |node| {
                    self.module_of(body.span_of(node), &func.module_source)
                })
                .is_some()
    }

    /// Visit each function holding any of the entry package's code.
    fn for_each(&self, package: &NirPackage, mut visit: impl FnMut(&NirFunction, &Body)) {
        for (func, _) in package
            .functions
            .iter()
            .zip(&self.holders)
            .filter(|&(_, &holds)| holds)
        {
            let func = func.borrow();
            let body = func.body.as_ref().expect("a holder has a body");
            visit(&func, body);
        }
    }
}

/// Collect remarks for value-semantic copies that survive optimization in the
/// entry package's code.
pub fn collect_value_copy_remarks(package: &NirPackage, entry: &EntryCode) -> Vec<Remark> {
    let value_copy_set = package.value_copy_helper_types();
    let callees: Vec<FunctionRef> = package.callee_descriptors_from(0).collect();

    let type_table_ref = package.type_table.borrow();
    let type_table: &TypeTable = &type_table_ref;
    let mut sink = RemarkSink::default();
    entry.for_each(package, |func, body| {
        // Skipping helper *bodies* keeps the copies inside a value-copy helper
        // from being reported against the helper itself.
        if func.is_value_copy() {
            return;
        }
        let mut collector = Collector {
            value_copy_set: &value_copy_set,
            callees: &callees,
            type_table,
            entry,
            home: &func.module_source,
            sink: &mut sink,
            current_span: body.blocks[body.root()].span,
            copied_here: Vec::new(),
        };
        collector.scan_node(body, NodeRef::Block(body.root()));
    });
    sink.remarks
}

struct Collector<'a> {
    value_copy_set: &'a IndexMap<(ModuleSource, String), TypeId>,
    /// Callee descriptor indexed by `func_id.index()`. See [`collect_value_copy_remarks`].
    callees: &'a [FunctionRef],
    type_table: &'a TypeTable,
    entry: &'a EntryCode<'a>,
    /// The module of the function walked.
    home: &'a ModuleSource,
    sink: &'a mut RemarkSink,
    /// Span of the innermost statement written in source. Synthesized copy
    /// nodes (`array_clone`, demoted spine copies) and the statements lowering
    /// and SROA reconstruction write carry synthetic spans, so the remark
    /// points at the statement that performs the copy (`let mut b = a;`).
    current_span: Span,
    /// The types copied so far under this instance of that statement.
    copied_here: Vec<TypeId>,
}

impl Collector<'_> {
    /// If the expression `id` is a surviving value-copy operation, return the
    /// type whose value is copied.
    fn copied_type(&self, body: &Body, id: ExprId) -> Option<TypeId> {
        let node = &body.exprs[id];
        let ExprKind::Call { func_id, args, .. } = &node.kind else {
            return None;
        };
        let func = self.callees.get(func_id.index())?;
        // Deep `$value_copy$T` helper call.
        if args.len() == 1
            && let Some(&type_id) = self
                .value_copy_set
                .get(&(func.module_source.clone(), func.name.clone()))
        {
            return Some(type_id);
        }
        // Lowered / demoted copies. `array_copy` and `array_move` are excluded
        // on purpose: the stdlib writes them itself, so no remark can move one.
        match func.intrinsic() {
            // `array_clone(&agg.repr)` copies a `List<T>` / `String` backing
            // array; recover the owning aggregate type from the argument.
            Some(
                Intrinsic::ArrayClone | Intrinsic::ArrayClonePrefix | Intrinsic::ArrayCloneShallow,
            ) => args
                .first()
                .and_then(|a| a.expr.as_expr())
                .map(|e| clone_source_type(body, e)),
            // `copy_value(v)` deep-copies a value directly, so the call's result
            // type is the copied type.
            Some(Intrinsic::CopyValue) => Some(node.type_id),
            _ => None,
        }
    }

    /// Walk the arena body parent-before-children: a statement written in
    /// source sets the current span, and a surviving copy expression is
    /// reported against it.
    fn scan_node(&mut self, body: &Body, node: NodeRef) {
        match node {
            NodeRef::Stmt(s) if !body.stmts[s].span.is_synthetic() => {
                let prev = std::mem::replace(&mut self.current_span, body.stmts[s].span);
                let prev_copied = std::mem::take(&mut self.copied_here);
                self.scan_children(body, node);
                self.current_span = prev;
                self.copied_here = prev_copied;
            }
            NodeRef::Expr(e) => {
                if let Some(type_id) = self.copied_type(body, e)
                    && let Some(module) =
                        self.entry.module_of(self.current_span, self.home).cloned()
                {
                    let nth = self.copied_here.iter().filter(|&&t| t == type_id).count();
                    self.copied_here.push(type_id);
                    let type_name = self.type_table.name(type_id);
                    self.sink.push_nth(
                        Remark {
                            message: format!("a copy of `{type_name}` survives optimization"),
                            module,
                            span: self.current_span,
                        },
                        nth,
                    );
                }
                self.scan_children(body, node);
            }
            NodeRef::Stmt(_) | NodeRef::Block(_) | NodeRef::Pat(_) => {
                self.scan_children(body, node);
            }
        }
    }

    fn scan_children(&mut self, body: &Body, node: NodeRef) {
        body.for_each_child(node, |c| self.scan_node(body, c));
    }
}

/// For an `array_clone(&agg.repr)` call, recover the aggregate type (`List<T>`
/// or `String`) that owns the cloned `repr`, peeling the `&`/`&mut` reference
/// and the `.repr` field access. Falls back to the argument's own type.
fn clone_source_type(body: &Body, arg: ExprId) -> TypeId {
    let inner = match &body.exprs[arg].kind {
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr,
        } => *expr,
        _ => arg.into(),
    };
    // A promoted `Operand::Value` has no skeleton place; fall back to the
    // argument's own type (this only feeds a diagnostic remark).
    let Some(inner_e) = inner.as_expr() else {
        return body.exprs[arg].type_id;
    };
    match &body.exprs[inner_e].kind {
        ExprKind::FieldAccess { expr, .. } => expr
            .as_expr()
            .map_or(body.exprs[inner_e].type_id, |e| body.exprs[e].type_id),
        _ => body.exprs[inner_e].type_id,
    }
}

/// Collect remarks for compile-time parameters that still decide a branch in
/// the optimized NIR — a build asked to strip `trace` and `debug` shipping them
/// and consulting the parameter at run time.
///
/// A read outside a scrutinee is an ordinary use of the value, not a gate that
/// failed, and is not reported. Scoped to the entry package's code, like the
/// value-copy remarks.
pub fn collect_param_gate_remarks(package: &NirPackage, entry: &EntryCode) -> Vec<Remark> {
    let params = parameter_decided_globals(package);
    if params.is_empty() {
        return Vec::new();
    }
    let mut sink = RemarkSink::default();
    entry.for_each(package, |func, body| {
        let values = local_values(body);
        ParamGateScan {
            reads: DecidedReads {
                body,
                decided: &params,
                values: &values,
            },
            entry,
            home: &func.module_source,
            sink: &mut sink,
        }
        .walk(body);
    });
    sink.remarks
}

/// Every global a build-time parameter decides the value of, and how: the
/// `#[param]` globals, plus any global assigned from one.
///
/// The second kind is what `core:log` reads at its gate
/// (`global LOG_STATIC_LEVEL: Level = level_from_str(LOG_LEVEL)`).
/// `globals::extract` has moved such an initializer into `$initialize_module`
/// by now, so the assignment is an ordinary `GlobalVarSet` in a body.
fn parameter_decided_globals(package: &NirPackage) -> IndexMap<GlobalKey, ParamOrigin> {
    let mut decided: IndexMap<GlobalKey, ParamOrigin> = package
        .globals
        .iter()
        .filter_map(|g| {
            let param = g.param_name.clone()?;
            let key = (g.module_source.clone(), g.name.clone());
            Some((key, ParamOrigin { param, via: None }))
        })
        .collect();
    if decided.is_empty() {
        return decided;
    }

    // A chain (`A = f(PARAM); B = g(A)`) settles in as many rounds as it is
    // long, and each round only grows the map, so this terminates.
    loop {
        let mut grew = false;
        for func_rc in &package.functions {
            let func = func_rc.borrow();
            let Some(body) = &func.body else {
                continue;
            };
            let assignments = global_assignments(body);
            if assignments.is_empty() {
                continue;
            }
            let values = local_values(body);
            for (assigned, value) in assignments {
                if decided.contains_key(&assigned) {
                    continue;
                }
                let reads = DecidedReads {
                    body,
                    decided: &decided,
                    values: &values,
                };
                let Some(param) = reads.under(value).map(|origin| origin.param.clone()) else {
                    continue;
                };
                let via = Some(assigned.1.clone());
                decided.insert(assigned, ParamOrigin { param, via });
                grew = true;
            }
        }
        if !grew {
            return decided;
        }
    }
}

/// Which parameter decides a global, and the global's own name when the gate
/// will not name the parameter itself.
struct ParamOrigin {
    param: String,
    via: Option<String>,
}

/// Every `GlobalVarSet` reachable from `body`'s root, as the global it writes
/// and the operand it writes there.
fn global_assignments(body: &Body) -> Vec<(GlobalKey, Operand)> {
    let mut out = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(e) = node
            && let ExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } = &body.exprs[e].kind
        {
            out.push(((module_source.clone(), name.clone()), *value));
        }
    });
    out
}

/// Every value `body` binds or assigns to each local, so a read of the local
/// stands for a read of what it was given.
fn local_values(body: &Body) -> IndexMap<u32, Vec<Operand>> {
    let mut values: IndexMap<u32, Vec<Operand>> = IndexMap::default();
    body.for_each_reachable_node(|node| {
        if let Some((local, value)) = copy_edge(body, node) {
            values.entry(local).or_default().push(value);
        }
    });
    values
}

/// Which decided global an expression reads, directly or through the values
/// of the locals it reads: a pass that binds the read to a local first moves
/// it, not the dependence.
struct DecidedReads<'a> {
    body: &'a Body,
    decided: &'a IndexMap<GlobalKey, ParamOrigin>,
    values: &'a IndexMap<u32, Vec<Operand>>,
}

impl<'a> DecidedReads<'a> {
    fn under(&self, op: Operand) -> Option<&'a ParamOrigin> {
        self.under_unseen(op, &mut IndexSet::default())
    }

    fn at(&self, node: NodeRef) -> Option<&'a ParamOrigin> {
        self.at_unseen(node, &mut IndexSet::default())
    }

    /// `seen` holds the locals already followed, so a loop-carried local ends
    /// the search.
    fn under_unseen(&self, op: Operand, seen: &mut IndexSet<u32>) -> Option<&'a ParamOrigin> {
        match op {
            Operand::Value(v) => self.through_value(v, seen),
            Operand::Expr(e) => self
                .body
                .find_in_nodes_under(NodeRef::Expr(e), |node| self.at_unseen(node, seen)),
        }
    }

    /// What the node itself reads: a decided global, or a local, as a node or
    /// inside a promoted operand, which is no node of its own.
    fn at_unseen(&self, node: NodeRef, seen: &mut IndexSet<u32>) -> Option<&'a ParamOrigin> {
        if let NodeRef::Expr(e) = node {
            match &self.body.exprs[e].kind {
                ExprKind::GlobalVarGet {
                    module_source,
                    name,
                } => return self.decided.get(&(module_source.clone(), name.clone())),
                ExprKind::Local { index, .. } => return self.through_local(*index, seen),
                _ => {}
            }
        }
        let mut values = Vec::new();
        self.body
            .for_each_operand(node, |op| values.extend(op.as_value()));
        values.into_iter().find_map(|v| self.through_value(v, seen))
    }

    fn through_value(&self, v: ValueId, seen: &mut IndexSet<u32>) -> Option<&'a ParamOrigin> {
        let mut locals = IndexSet::default();
        self.body.values.collect_opaque_locals(v, &mut locals);
        locals
            .into_iter()
            .find_map(|local| self.through_local(local, seen))
    }

    /// A local given one value reads it wherever it is read. One given several
    /// may be read before a later one, which then decides nothing there.
    fn through_local(&self, local: u32, seen: &mut IndexSet<u32>) -> Option<&'a ParamOrigin> {
        if !seen.insert(local) {
            return None;
        }
        let [value] = self.values.get(&local)?.as_slice() else {
            return None;
        };
        self.under_unseen(*value, seen)
    }
}

type GlobalKey = (ModuleSource, String);

struct ParamGateScan<'a> {
    reads: DecidedReads<'a>,
    entry: &'a EntryCode<'a>,
    /// The module of the function walked.
    home: &'a ModuleSource,
    /// One source gate yields one remark however many times a scrutinee reads
    /// the parameter and however many callers inlining copied it into.
    sink: &'a mut RemarkSink,
}

impl ParamGateScan<'_> {
    /// Walk from the root, not over the arena: `StmtKind` has no tombstone, so
    /// a detached `If` still occupies its slot.
    ///
    /// Each node carries the outermost scrutinee in the entry code it sits
    /// inside, or `None` outside every such scrutinee. A read the passes bound
    /// to a local first reaches the scrutinees nested in it too, such as an
    /// inlined callee's `if`, and the gate the source wrote is the outer one.
    fn walk(&mut self, body: &Body) {
        let mut stack: Vec<(NodeRef, Option<(Span, ModuleSource)>)> =
            vec![(NodeRef::Block(body.root()), None)];
        while let Some((node, gate)) = stack.pop() {
            if let (NodeRef::Expr(e), Some((span, module))) = (node, &gate) {
                self.report(e, *span, module);
            }
            let scrutinee = branch_gate(body, node).filter(|_| gate.is_none());
            let scrutinee = scrutinee.and_then(|(op, span)| {
                let module = self.entry.module_of(span, self.home)?.clone();
                Some((NodeRef::Expr(op.as_expr()?), (span, module)))
            });
            body.for_each_child(node, |c| {
                let child_gate = match &scrutinee {
                    Some((s, entered)) if *s == c => Some(entered.clone()),
                    _ => gate.clone(),
                };
                stack.push((c, child_gate));
            });
        }
    }

    fn report(&mut self, expr: ExprId, span: Span, module: &ModuleSource) {
        let Some(origin) = self.reads.at(NodeRef::Expr(expr)) else {
            return;
        };
        let module = module.clone();
        let param = &origin.param;
        let read = match &origin.via {
            Some(global) => format!("is still read here through global `{global}`"),
            None => "is still read here".to_string(),
        };
        self.sink.push(Remark {
            message: format!(
                "compile-time parameter `{param}` {read}, so this branch is \
                 decided at run time; the code it guards was not stripped"
            ),
            module,
            span,
        });
    }
}

/// The operand whose value picks a branch, with the span a remark about it
/// should point at. `None` for every non-branching node.
fn branch_gate(body: &Body, node: NodeRef) -> Option<(Operand, Span)> {
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::If { condition, .. } => Some((*condition, body.stmts[s].span)),
            _ => None,
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::If { condition, .. } => Some((*condition, body.exprs[e].span)),
            ExprKind::Match { expr, .. } => Some((*expr, body.exprs[e].span)),
            ExprKind::Switch { scrutinee, .. } => Some((*scrutinee, body.exprs[e].span)),
            _ => None,
        },
        NodeRef::Block(_) | NodeRef::Pat(_) => None,
    }
}

/// The developer trace target of the constants [`collect_const_region_remarks`]
/// finds no cause for.
pub const CONST_REGION_TRACE: &str = "const_region";

/// What a remark and a [`CONST_REGION_TRACE`] line each say of a constant
/// computed at run time, right before its cause.
pub const CONST_REGION_CLAIM: &str = "computes a constant at run time: ";

/// Report each block and each call that computes a constant at run time: a
/// compile-time region, or a runnable callee given constants, the fold did not
/// reach. Read off the final IR, never off a refusal a pass recorded, so it
/// retires itself as the fold reaches each shape.
pub fn collect_const_region_remarks(package: &NirPackage, entry: &EntryCode) -> Vec<Remark> {
    let in_order = Executor::default();
    let callees = build_callee_map(package, &in_order, |_| false);
    let ctfe_builtins = build_ctfe_builtin_map(package);
    let materializing = materializing_globals(package, &in_order);
    let names = ctfe_runnable_names(package);
    let effectful: Vec<bool> = package
        .functions
        .iter()
        .map(|f| !f.borrow().effects.is_empty())
        .collect();
    let markers = MarkerBuiltins::of(package);
    let type_table_ref = package.type_table.borrow();
    let type_table: &TypeTable = &type_table_ref;

    let mut sink = RemarkSink::default();
    entry.for_each(package, |func, body| {
        let in_entry = |e: ExprId| {
            let span = body.exprs[e].span;
            Some((entry.module_of(span, &func.module_source)?.clone(), span))
        };
        let cold = RareRuns::of(body, markers, Rarity::Cold).exprs(body);
        for region in region_queries(body, &callees, &ctfe_builtins, &materializing, type_table) {
            // Reading an outer local, or performing an effect, means no
            // constant to miss; writing one means an inner block of a template,
            // reported through its parent.
            if region.reads_outer
                || region.writes_outer
                || region
                    .unrunnable_callees
                    .iter()
                    .any(|callee| effectful[callee.index()])
            {
                continue;
            }
            let Some((module, span)) = in_entry(region.expr) else {
                continue;
            };
            let cause = match region.refusal {
                Some(refusal) => Some(refusal.describe().to_string()),
                None => surviving_cause(body, NodeRef::Expr(region.expr), &names, &cold),
            };
            report_constant(&mut sink, "block", cause, module, span);
        }
        for (call, func_id) in constant_calls(body, &names, &cold, type_table) {
            let Some((module, span)) = in_entry(call) else {
                continue;
            };
            let callee = package.functions[func_id.index()].borrow();
            let callee_body = callee
                .body
                .as_ref()
                .expect("a ctfe-runnable callee has a body");
            let cause = surviving_cause(
                callee_body,
                NodeRef::Block(callee_body.root()),
                &names,
                &RareRuns::of(callee_body, markers, Rarity::Cold).exprs(callee_body),
            );
            report_constant(&mut sink, "call", cause, module, span);
        }
    });
    sink.remarks
}

/// Report that the `what` at `span` computes a constant at run time. Without a
/// `cause` its author has nothing to change: the fold waits on a value the
/// engine cannot represent rather than a body it cannot run. So that is a
/// developer trace, and the `ctfe_stmt` one locates the value.
fn report_constant(
    sink: &mut RemarkSink,
    what: &str,
    cause: Option<String>,
    module: ModuleSource,
    span: Span,
) {
    let explained = cause.is_some();
    let cause = cause.unwrap_or_else(|| "no call on its path explains it".to_string());
    let remark = Remark {
        message: format!("this {what} {CONST_REGION_CLAIM}{cause}"),
        module,
        span,
    };
    if explained {
        sink.push(remark);
    } else if sink.is_new(&remark, 0) {
        compiler_trace!(
            CONST_REGION_TRACE,
            "{}:{}:{}: {}",
            remark.module.source_path(),
            span.line,
            span.column,
            remark.message
        );
    }
}

/// Each call `vouched` marks whose check the optimizer removed anyway, and
/// its module: under `-f contract-checks` no report its contract copied
/// survives, while the call's own code does. `marked` holds the spans
/// `lower::contract_checks` gave those reports.
pub fn needless_vouched_calls(
    package: &NirPackage,
    entry: &EntryCode,
    marked: &IndexSet<Span>,
) -> IndexMap<Span, ModuleSource> {
    if marked.is_empty() {
        return IndexMap::default();
    }
    // Lowering spans what a call becomes as the statement around it as often
    // as the call itself, so a node starting on the call's line keeps the
    // call where either span encloses the other.
    let mut by_line: IndexMap<(AstIdSpace, u32), Vec<Span>> = IndexMap::default();
    for call in marked {
        by_line
            .entry((call.space, call.line))
            .or_default()
            .push(*call);
    }
    let mut alive: IndexMap<Span, ModuleSource> = IndexMap::default();
    let mut reported: IndexSet<Span> = IndexSet::default();
    entry.for_each(package, |func, body| {
        body.for_each_node_under(NodeRef::Block(body.root()), |node| {
            let span = body.span_of(node);
            if span.is_synthetic() {
                return;
            }
            if let NodeRef::Expr(e) = node
                && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
                && package.functions[func_id.index()].borrow().kind == FunctionKind::ContractReport
                && marked.contains(&span)
            {
                reported.insert(span);
            }
            let Some(calls) = by_line.get(&(span.space, span.line)) else {
                return;
            };
            for call in calls
                .iter()
                .filter(|call| call.encloses(&span) || span.encloses(call))
            {
                if !alive.contains_key(call)
                    && let Some(module) = entry.module_of(*call, &func.module_source)
                {
                    alive.insert(*call, module.clone());
                }
            }
        });
    });
    alive.retain(|span, _| !reported.contains(span));
    alive
}

/// Report each call of `needless`, which [`needless_vouched_calls`] found
/// and a compile checking only such calls confirmed: the marker removes
/// nothing a build without `-f contract-checks` would not.
pub fn needless_vouched_remarks(needless: IndexMap<Span, ModuleSource>) -> Vec<Remark> {
    let mut sink = RemarkSink::default();
    for (span, module) in needless {
        sink.push(Remark {
            message: "`vouched` removes no check here: the optimizer removes this call's \
                      contract check without it"
                .to_string(),
            module,
            span,
        });
    }
    sink.remarks
}

/// The value-producing calls on `body`'s own path that the engine was free to
/// run, every argument a constant, and did not fold.
fn constant_calls(
    body: &Body,
    names: &[Option<String>],
    cold: &IndexSet<ExprId>,
    type_table: &TypeTable,
) -> Vec<(ExprId, FuncId)> {
    let mut out = Vec::new();
    walk_hot_calls(
        body,
        NodeRef::Block(body.root()),
        cold,
        |e, func_id, args| {
            if names[func_id.index()].is_some()
                && !type_table.is_stackless(body.exprs[e].type_id)
                && args
                    .iter()
                    .all(|a| is_constant_arg(body, a.expr, &IndexSet::default()))
            {
                out.push((e, func_id));
            }
        },
    );
    out
}

/// What the remark blames for the constant `root` computes at run time: the
/// functions on its path the engine was free to run and did not, under the
/// names their authors wrote. `None` where there is no such function.
fn surviving_cause(
    body: &Body,
    root: NodeRef,
    names: &[Option<String>],
    cold: &IndexSet<ExprId>,
) -> Option<String> {
    let mut surviving: Vec<&str> = Vec::new();
    walk_hot_calls(body, root, cold, |_, func_id, _| {
        if let Some(name) = &names[func_id.index()]
            && !surviving.contains(&name.as_str())
        {
            surviving.push(name);
        }
    });
    if surviving.is_empty() {
        return None;
    }
    let listed: Vec<String> = surviving.iter().map(|n| format!("`{n}`")).collect();
    Some(format!("{} still runs here", listed.join(", ")))
}

/// Each call under `root` on its own path. A call under a `cold_path` marker is
/// in the code but not on the path, and naming it buries the callee that is.
fn walk_hot_calls(
    body: &Body,
    root: NodeRef,
    cold: &IndexSet<ExprId>,
    mut visit: impl FnMut(ExprId, FuncId, &CallArgs<ArenaCallArg>),
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let NodeRef::Expr(e) = node
            && !cold.contains(&e)
            && let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind
        {
            visit(e, *func_id, args);
        }
        body.for_each_child(node, |c| stack.push(c));
    }
}

/// Display name per `func_id`, for the functions a compile-time frame can run.
/// `None` for every other id — a builtin, an impure callee — so a call to one is
/// not named as work the engine declined.
fn ctfe_runnable_names(package: &NirPackage) -> Vec<Option<String>> {
    package
        .functions
        .iter()
        .map(|f| {
            let f = f.borrow();
            is_ctfe_runnable(&f).then(|| f.diagnostic_name())
        })
        .collect()
}
