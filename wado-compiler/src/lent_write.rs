//! The `lent_write` lint: a write that may reach what is lent of a `Shared` or
//! a `global`, either of which is reached from anywhere.
//!
//! A cell is told from another by the type of what it holds, and two places in
//! one storage by their fields. A call writes what any function it may run
//! does, and lending by `&mut` counts as a write there and then, so a write
//! through a lent name needs no tracking: it was counted where the lend began.
//! It runs on the monomorphized functions, where every call names its callee.
//! What is certain is an error before this runs (`exclusive_lends`). See
//! `docs/wep-2026-12-22-second-class-references.md`.

use crate::compiler_host::Diagnostic;
use crate::flat_package::FlatPackage;
use crate::graph::strongly_connected_components;
use crate::hashmap::{IndexMap, IndexSet};
use crate::instance_lint::{InstanceLint, Reports};
use crate::lower::plan::value_copy::reach::{FnShape, fn_shape};
use crate::module_source::ModuleSource;
use crate::name::FunctionId;
use crate::reflect_marker::bridge_callee;
use crate::tir::{
    TirBlock, TirExpr, TirExprKind, TirFunction, TirPattern, TirStmt, TirStmtKind, TirUnaryOp,
    TypeId, capture_source_locals,
};
use crate::tir_place::{Step, lent_from, local_index, past_reinterprets, step};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::world_registry::COMMAND_WORLD;
use std::rc::Rc;

pub fn lent_write_diagnostics(flat: &FlatPackage, lint: &InstanceLint) -> Vec<Diagnostic> {
    if lint.is_off() {
        return Vec::new();
    }
    let table = flat.type_table.borrow();
    let program = Program::of(flat, &table);
    let effects = Effects::solve(flat, &program);
    let mut reports = lint.reports();
    for func in &flat.functions {
        let func = func.borrow();
        let Some(body) = &func.body else { continue };
        if lint.judges(&func.module_source) {
            Judge {
                program: &program,
                effects: &effects,
                func: &func,
                lasting: Vec::new(),
                names: Names::default(),
                alone: IndexSet::default(),
                reports: &mut reports,
            }
            .visit_block(body);
        }
    }
    reports.into_diagnostics()
}

/// What code that does not name a place may still reach it through.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Storage {
    /// Any cell holding a value of this type.
    Cell(TypeId),
    Global(ModuleSource, String),
}

/// A step from a storage down to a place in it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Field(u32),
    Payload,
    /// Somewhere in what it is under, where the expression at this span, a
    /// subscript or another projection, finds it.
    Inside(Span),
}

/// A storage, and the way from it to a place in it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place {
    storage: Storage,
    path: Vec<Part>,
}

impl Place {
    /// Whether one of the two may be the other or hold it.
    fn overlaps(&self, other: &Self) -> bool {
        let parting = (self.path.iter().zip(&other.path)).find(|(a, b)| a != b);
        // Two fields are apart. Two elements may be one.
        self.storage == other.storage && !matches!(parting, Some((Part::Field(_), Part::Field(_))))
    }

    /// The nearest place around it that means the same in another body, where a
    /// span here says nothing.
    fn up_to_inside(mut self) -> Self {
        let inside = |part: &Part| matches!(part, Part::Inside(_));
        if let Some(at) = self.path.iter().position(inside) {
            self.path.truncate(at);
        }
        self
    }

    fn described(&self, table: &TypeTable) -> String {
        match &self.storage {
            Storage::Cell(held) => format!("a `Shared<{}>`", table.name(*held)),
            Storage::Global(_, name) => format!("the global `{name}`"),
        }
    }
}

/// A place as one body names it.
#[derive(Clone)]
struct Named {
    place: Place,
    /// The local holding the cell, where one does.
    holder: Option<u32>,
    /// How many of the lends lasting there it is reached through. A write by
    /// way of a lent name is no write to what lent the name.
    through: usize,
}

impl Named {
    fn new(place: Place, holder: Option<u32>) -> Self {
        Self {
            place,
            holder,
            through: 0,
        }
    }

    /// What `path` leads to from here.
    fn under(&self, path: impl IntoIterator<Item = Part>) -> Self {
        let mut named = self.clone();
        named.place.path.extend(path);
        named
    }
}

/// The places each lent name stands for.
type Names = IndexMap<u32, Vec<Named>>;

/// A place some construct is lent.
#[derive(Clone)]
struct Lend {
    named: Named,
    by_mut: bool,
}

struct Program<'a> {
    table: &'a TypeTable,
    /// The places each projection lends besides those it is lent.
    yields: IndexMap<FunctionId, IndexSet<Place>>,
    /// The functions that hand over a cell they make.
    makers: IndexSet<FunctionId>,
}

impl<'a> Program<'a> {
    fn of(flat: &FlatPackage, table: &'a TypeTable) -> Self {
        let mut program = Self {
            table,
            yields: IndexMap::default(),
            makers: IndexSet::default(),
        };
        program.makers = (flat.functions.iter())
            .map(|func| func.borrow())
            .filter(|func| program.is_maker(func))
            .map(|func| id_of(&func))
            .collect();
        // One projection may yield what another lends.
        loop {
            let yields = program.yielded(flat);
            if yields == program.yields {
                return program;
            }
            program.yields = yields;
        }
    }

    /// The places each projection yields, as far as `self` knows what the
    /// projections they go through lend.
    fn yielded(&self, flat: &FlatPackage) -> IndexMap<FunctionId, IndexSet<Place>> {
        struct Yielded<'a> {
            program: &'a Program<'a>,
            places: IndexSet<Place>,
        }
        impl TirRefVisitor for Yielded<'_> {
            fn visit_stmt(&mut self, stmt: &TirStmt) {
                if let TirStmtKind::Yield { value, .. } = &stmt.kind {
                    let lends = self.program.lends(value, &Names::default()).into_iter();
                    let places = lends.map(|lend| lend.named.place.up_to_inside());
                    self.places.extend(places);
                }
                self.walk_stmt(stmt);
            }
        }
        let mut found = IndexMap::default();
        for func in &flat.functions {
            let func = func.borrow();
            let Some(body) = &func.body else { continue };
            if !self.table.is_reference(func.return_type) {
                continue;
            }
            let mut yielded = Yielded {
                program: self,
                places: IndexSet::default(),
            };
            yielded.visit_block(body);
            if !yielded.places.is_empty() {
                found.insert(id_of(&func), yielded.places);
            }
        }
        found
    }

    /// The places `expr`, a place or a reference to one, is in, where `names`
    /// are lent.
    fn places(&self, expr: &TirExpr, names: &Names) -> Vec<Named> {
        // From `expr` toward its root.
        let mut path = Vec::new();
        let mut at = past_reinterprets(expr);
        while let Some((taken, base)) = step(at) {
            let base = past_reinterprets(base);
            match taken {
                Step::Field => {
                    let TirExprKind::FieldAccess { field_index, .. } = &at.kind else {
                        unreachable!("a field is accessed")
                    };
                    let holder = self.table.peel_refs(base.type_id);
                    if let Some(held) = self.table.cell_value(holder) {
                        path.reverse();
                        let storage = Storage::Cell(held);
                        return vec![Named::new(Place { storage, path }, local_index(base))];
                    }
                    path.push(Part::Field(*field_index));
                }
                Step::Payload => path.push(Part::Payload),
                Step::Index => path.push(Part::Inside(at.span)),
                Step::Ref | Step::MutRef | Step::Deref => {}
            }
            at = base;
        }
        let roots = if let Some(args) = lent_from(at, self.table) {
            let TirExprKind::Call { func, .. } = &at.kind else {
                unreachable!("a projection is called")
            };
            path.push(Part::Inside(at.span));
            let own = (self.yields.get(&func.function_id()).into_iter().flatten())
                .map(|place| Named::new(place.clone(), None));
            (args.flat_map(|arg| self.places(arg, names)))
                .chain(own)
                .collect()
        } else {
            match &at.kind {
                TirExprKind::GlobalVarGet {
                    module_source,
                    name,
                } => {
                    let storage = Storage::Global(module_source.clone(), name.clone());
                    let path = Vec::new();
                    vec![Named::new(Place { storage, path }, None)]
                }
                TirExprKind::Local { index, .. } => names.get(index).cloned().unwrap_or_default(),
                // What is evaluated ahead of a lend stands in a block around it.
                TirExprKind::Block(block) => match block.stmts.last().map(|stmt| &stmt.kind) {
                    Some(TirStmtKind::Expr(tail)) => self.places(tail, names),
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            }
        };
        (roots.iter())
            .map(|root| root.under(path.iter().rev().copied()))
            .collect()
    }

    /// What a construct given the value of `expr` is lent.
    fn lends(&self, expr: &TirExpr, names: &Names) -> Vec<Lend> {
        if !self.table.is_reference(expr.type_id) {
            return Vec::new();
        }
        let by_mut = self.table.is_mut_ref(expr.type_id);
        let places = self.places(expr, names).into_iter();
        places.map(|named| Lend { named, by_mut }).collect()
    }

    /// Whether `value` makes a cell.
    fn makes_cell(&self, value: &TirExpr) -> bool {
        self.table.is_cell(value.type_id)
            && match &value.kind {
                TirExprKind::StructLiteral { .. } => true,
                TirExprKind::Call { func, .. } => self.makers.contains(&func.function_id()),
                _ => false,
            }
    }

    /// Whether `func` does no more than make a cell and hand it over, as
    /// `Shared::new` does.
    fn is_maker(&self, func: &TirFunction) -> bool {
        match func.body.as_ref().map(|body| body.stmts.as_slice()) {
            Some(
                [
                    TirStmt {
                        kind: TirStmtKind::Return { value: Some(value) },
                        ..
                    },
                ],
            ) => self.makes_cell(value),
            _ => false,
        }
    }

    /// The cell-holding local `stmt` declares for a cell it makes.
    fn new_cell(&self, stmt: &TirStmt) -> Option<u32> {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                is_mut: false,
                value: Some(value),
                ..
            } if self.makes_cell(value) => Some(*local_index),
            _ => None,
        }
    }
}

/// What a call may run.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Callee {
    Function(FunctionId),
    /// A function value: any the program makes of this shape.
    Value(FnShape),
}

impl Callee {
    /// What the call `expr` may run before the code after it. One that never
    /// returns has no such code.
    fn of(expr: &TirExpr, table: &TypeTable) -> Option<Self> {
        if table.is_never(expr.type_id) {
            return None;
        }
        match &expr.kind {
            TirExprKind::Call {
                func, type_args, ..
            } => {
                let bridge = bridge_callee(table, func, type_args);
                Some(Self::Function(bridge.map_or_else(
                    || func.function_id(),
                    |to| FunctionId::from_module_source(&to.module_source, &to.name),
                )))
            }
            TirExprKind::IndirectCall { callee, .. } => {
                let shape = fn_shape(table.peel_refs(callee.type_id), table);
                Some(Self::Value(
                    shape.expect("a called value is of a `fn` type"),
                ))
            }
            _ => None,
        }
    }
}

fn id_of(func: &TirFunction) -> FunctionId {
    FunctionId::from_module_source(&func.module_source, &func.name)
}

/// Each place written, and one write there.
type Written = IndexMap<Place, (ModuleSource, Span)>;

/// What a body does where it runs.
#[derive(Default)]
struct Summary {
    written: Written,
    callees: IndexSet<Callee>,
    /// Whether another task may run while it does.
    suspends: bool,
}

/// What each callee may write, through the calls it makes too.
struct Effects {
    of: IndexMap<Callee, Rc<Written>>,
}

impl Effects {
    fn solve(flat: &FlatPackage, program: &Program<'_>) -> Self {
        let mut summaries: IndexMap<Callee, Summary> = IndexMap::default();
        for func in &flat.functions {
            let func = func.borrow();
            let mut scan = Scan {
                program,
                module: &func.module_source,
                new_cells: IndexSet::default(),
                summary: Summary::default(),
                values: Vec::new(),
            };
            match &func.body {
                Some(body) => scan.visit_block(body),
                None => {
                    scan.summary.suspends = flat.builtin_declarations.may_suspend(&*func);
                }
            }
            let Scan {
                summary, values, ..
            } = scan;
            summaries.insert(Callee::Function(id_of(&func)), summary);
            for (shape, made) in values {
                let known = summaries.entry(Callee::Value(shape)).or_default();
                known.written.extend(made.written);
                known.callees.extend(made.callees);
                known.suspends |= made.suspends;
            }
        }
        let meanwhile = run_meanwhile(flat);
        let indices = |summary: &Summary| {
            let tasks = if summary.suspends {
                &meanwhile[..]
            } else {
                &[]
            };
            (summary.callees.iter().chain(tasks))
                .filter_map(|callee| summaries.get_index_of(callee))
                .collect()
        };
        let successors: Vec<Vec<usize>> = summaries.values().map(indices).collect();
        let mut solved: Vec<Option<Rc<Written>>> = vec![None; summaries.len()];
        for component in strongly_connected_components(&successors) {
            let mut written = Written::default();
            for &node in &component {
                let own = summaries[node].written.iter();
                let called = (successors[node].iter())
                    .filter_map(|&callee| solved[callee].as_deref())
                    .flatten();
                for (place, site) in own.chain(called) {
                    (written.entry(place.clone())).or_insert_with(|| site.clone());
                }
            }
            let written = Rc::new(written);
            for node in component {
                solved[node] = Some(Rc::clone(&written));
            }
        }
        let solved = solved.into_iter().map(|written| written.expect("solved"));
        Self {
            of: summaries.into_keys().zip(solved).collect(),
        }
    }
}

/// The exports another task may be running where one suspends. A command runs
/// once, the test world runs one test at a time, and only an `async` export may
/// block with its work unfinished.
fn run_meanwhile(flat: &FlatPackage) -> Vec<Callee> {
    if flat.is_test_world() || flat.target_world == COMMAND_WORLD {
        return Vec::new();
    }
    let exports = || flat.functions.iter().filter(|func| func.borrow().is_export);
    if !exports().any(|func| func.borrow().is_async) {
        return Vec::new();
    }
    exports()
        .map(|func| Callee::Function(id_of(&func.borrow())))
        .collect()
}

/// Reads a body for its [`Summary`].
struct Scan<'a> {
    program: &'a Program<'a>,
    module: &'a ModuleSource,
    /// The locals holding a cell made here, which no lend around a call of this
    /// body can be of.
    new_cells: IndexSet<u32>,
    summary: Summary,
    /// The function values made, each with what calling it does.
    values: Vec<(FnShape, Summary)>,
}

impl Scan<'_> {
    fn write(&mut self, place: Place, span: Span) {
        (self.summary.written.entry(place)).or_insert_with(|| (self.module.clone(), span));
    }

    fn write_at(&mut self, target: &TirExpr) {
        // A write through a lent name was counted where the lend began.
        for Named { place, holder, .. } in self.program.places(target, &Names::default()) {
            if holder.is_none_or(|local| !self.new_cells.contains(&local)) {
                self.write(place.up_to_inside(), target.span);
            }
        }
    }
}

impl TirRefVisitor for Scan<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.new_cells.extend(self.program.new_cell(stmt));
        match written_back(stmt) {
            Some(value) => self.visit_expr(value),
            None => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        let table = self.program.table;
        self.summary.callees.extend(Callee::of(expr, table));
        match &expr.kind {
            TirExprKind::Assign { target, .. } => self.write_at(target),
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: place,
            } => self.write_at(place),
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } => {
                let storage = Storage::Global(module_source.clone(), name.clone());
                let path = Vec::new();
                self.write(Place { storage, path }, expr.span);
            }
            TirExprKind::CmRawCall { .. } => self.summary.suspends = true,
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => {
                let shape = fn_shape(expr.type_id, table).expect("a function is of a `fn` type");
                let id = FunctionId::from_module_source(module_source, name);
                let mut made = Summary::default();
                made.callees.insert(Callee::Function(id));
                self.values.push((shape, made));
            }
            TirExprKind::Closure { body, .. } => {
                let mut scan = Scan {
                    program: self.program,
                    module: self.module,
                    new_cells: IndexSet::default(),
                    summary: Summary::default(),
                    values: Vec::new(),
                };
                scan.visit_expr(body);
                self.values.append(&mut scan.values);
                let shape = fn_shape(expr.type_id, table).expect("a closure is of a `fn` type");
                self.values.push((shape, scan.summary));
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

/// What `stmt` writes back, where a desugaring has it end a lend of a scalar by
/// storing what the borrower left. The lend was the write.
fn written_back(stmt: &TirStmt) -> Option<&TirExpr> {
    match &stmt.kind {
        TirStmtKind::Expr(TirExpr {
            kind: TirExprKind::Assign { value, .. },
            ..
        }) if !stmt.written => Some(value),
        _ => None,
    }
}

const WAIVER: &str = "`#[allow(lent_write)]` waives this";

/// Finds where one body lends a place while something may write it.
struct Judge<'a, 'r, 'l> {
    program: &'a Program<'a>,
    effects: &'a Effects,
    func: &'a TirFunction,
    /// What is lent here past the expression that lends it.
    lasting: Vec<Lend>,
    names: Names,
    /// The locals holding a cell made here that nothing else holds yet.
    alone: IndexSet<u32>,
    reports: &'r mut Reports<'l>,
}

impl Judge<'_, '_, '_> {
    /// Whether `named` is in a cell nothing but its holder leads to.
    fn is_alone(&self, named: &Named) -> bool {
        (named.holder).is_some_and(|at| self.alone.contains(&at))
    }

    fn overlap(&self, a: &Named, b: &Named) -> bool {
        let apart = a.holder != b.holder && (self.is_alone(a) || self.is_alone(b));
        a.place.overlaps(&b.place) && !apart
    }

    fn warn(&mut self, span: Span, message: impl FnOnce(&TypeTable) -> String) {
        let table = self.program.table;
        (self.reports).warn(&self.func.module_source, span, || message(table));
    }

    fn lends(&self, expr: &TirExpr) -> Vec<Lend> {
        self.program.lends(expr, &self.names)
    }

    /// `local` names what `path` leads to in `lends`, the last of `lasting`.
    fn name(&mut self, local: u32, path: &[Part], lends: &[Lend]) {
        let through = self.lasting.len();
        let named = (lends.iter())
            .map(|lend| Named {
                through,
                ..lend.named.under(path.iter().copied())
            })
            .collect();
        self.names.insert(local, named);
    }

    /// Something writes `written` at `span`, while `lasting` is lent.
    fn write(&mut self, written: &Named, span: Span) {
        let mut others = self.lasting.iter().skip(written.through);
        if others.any(|lend| self.overlap(written, &lend.named)) {
            let place = &written.place;
            self.warn(span, |table| {
                format!(
                    "this may write what is lent of {} here; {WAIVER}",
                    place.described(table)
                )
            });
        }
    }

    /// `lends` start, together, at `span`.
    fn start(&mut self, lends: &[Lend], span: Span) {
        for lend in lends.iter().filter(|lend| lend.by_mut) {
            self.write(&lend.named, span);
        }
    }

    /// The call `expr` is given `args`.
    fn call(&mut self, expr: &TirExpr, args: &[&TirExpr]) {
        let Some(callee) = Callee::of(expr, self.program.table) else {
            return;
        };
        let span = expr.span;
        let args: Vec<Vec<Lend>> = args.iter().map(|arg| self.lends(arg)).collect();
        for (i, lends) in args.iter().enumerate() {
            self.start(lends, span);
            let twice = lends.iter().find(|lend| {
                (args[..i].iter().flatten()).any(|other| {
                    (lend.by_mut || other.by_mut) && self.overlap(&lend.named, &other.named)
                })
            });
            if let Some(lend) = twice {
                self.warn(span, |table| {
                    format!(
                        "this call may be lent one place of {} twice, by `&mut` too; {WAIVER}",
                        lend.named.place.described(table)
                    )
                });
            }
        }
        let effects = self.effects;
        let Some(written) = effects.of.get(&callee) else {
            return;
        };
        // A write in the call itself, which recursion finds, says the least.
        let within = |at: &Span| span.start <= at.start && at.end <= span.end;
        let found = (args.iter().flatten().chain(&self.lasting))
            .filter(|lend| !self.is_alone(&lend.named))
            .find_map(|Lend { named, .. }| {
                let sites = (written.iter())
                    .filter(|(written, _)| written.overlaps(&named.place))
                    .map(|(_, site)| site);
                let site = sites.min_by_key(|(_, at)| within(at))?;
                Some((named.place.clone(), site))
            });
        if let Some((place, (module, at))) = found {
            self.warn(span, |table| {
                format!(
                    "this call may write what is lent of {} here, by a write such as the one at \
                     {}:{}:{}; {WAIVER}",
                    place.described(table),
                    module.source_path(),
                    at.line,
                    at.column
                )
            });
        }
    }

    /// Run `walk` with `lends` lasting.
    fn while_lent(&mut self, lends: Vec<Lend>, walk: impl FnOnce(&mut Self)) {
        let outer = self.lasting.len();
        self.lasting.extend(lends);
        walk(self);
        self.lasting.truncate(outer);
    }

    /// A turn of `body` may find what an earlier one did.
    fn turns(&mut self, body: &TirBlock) {
        let mut handed_on = HandedOn::default();
        handed_on.visit_block(body);
        for local in handed_on.0 {
            self.alone.shift_remove(&local);
        }
        self.visit_block(body);
    }
}

impl TirRefVisitor for Judge<'_, '_, '_> {
    fn visit_block(&mut self, block: &TirBlock) {
        let outer = self.lasting.len();
        for stmt in &block.stmts {
            self.visit_stmt(stmt);
            // A desugaring binds what it is lent, for the rest of the block.
            if let TirStmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } = &stmt.kind
            {
                let lends = self.lends(value);
                self.start(&lends, value.span);
                self.lasting.extend(lends.iter().cloned());
                self.name(*local_index, &[], &lends);
            }
            self.alone.extend(self.program.new_cell(stmt));
        }
        self.lasting.truncate(outer);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let Some(value) = written_back(stmt) {
            self.visit_expr(value);
            return;
        }
        match &stmt.kind {
            TirStmtKind::WalkLoop { call, lent, body } => {
                self.visit_expr(call);
                let TirExprKind::Call { args, .. } = &call.kind else {
                    unreachable!("a walk is called")
                };
                let walked = args.iter().flat_map(|arg| self.lends(&arg.expr)).collect();
                let handed = self.lends(call);
                self.while_lent(walked, |judge| {
                    judge.name(*lent, &[], &handed);
                    judge.turns(body);
                });
            }
            TirStmtKind::Loop { body } => self.turns(body),
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if HandedOn::is_field_of_local(expr) {
            return;
        }
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.alone.shift_remove(index);
            }
            TirExprKind::Assign { target, .. } => {
                self.walk_expr(expr);
                for written in self.program.places(target, &self.names) {
                    self.write(&written, target.span);
                }
            }
            TirExprKind::Call { args, .. } => {
                self.walk_expr(expr);
                let args: Vec<&TirExpr> = args.iter().map(|arg| &arg.expr).collect();
                self.call(expr, &args);
            }
            TirExprKind::IndirectCall { args, .. } => {
                self.walk_expr(expr);
                let args: Vec<&TirExpr> = args.iter().collect();
                self.call(expr, &args);
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                let lends = self.lends(scrutinee);
                self.start(&lends, scrutinee.span);
                for arm in arms {
                    let mut bound = Vec::new();
                    bindings(&arm.pattern, &mut Vec::new(), &mut bound);
                    let held = if bound.is_empty() {
                        Vec::new()
                    } else {
                        lends.clone()
                    };
                    self.while_lent(held, |judge| {
                        for (local, path) in bound {
                            judge.name(local, &path, &lends);
                        }
                        if let Some(guard) = &arm.guard {
                            judge.visit_expr(guard);
                        }
                        judge.visit_expr(&arm.body);
                    });
                }
            }
            TirExprKind::Closure { captures, body, .. } => {
                for local in capture_source_locals(captures) {
                    self.alone.shift_remove(&local);
                }
                // It runs where it is called, and numbers its locals apart.
                let lasting = std::mem::take(&mut self.lasting);
                let alone = std::mem::take(&mut self.alone);
                let names = std::mem::take(&mut self.names);
                self.visit_expr(body);
                self.names = names;
                self.lasting = lasting;
                self.alone = alone;
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// The locals a body hands on as they are, rather than reads a field of.
#[derive(Default)]
struct HandedOn(IndexSet<u32>);

impl HandedOn {
    /// Whether `expr` names a field of a local, which shares no cell the local
    /// is.
    fn is_field_of_local(expr: &TirExpr) -> bool {
        matches!(step(expr), Some((Step::Field, base))
            if local_index(past_reinterprets(base)).is_some())
    }
}

impl TirRefVisitor for HandedOn {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if Self::is_field_of_local(expr) {
            return;
        }
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.0.insert(*index);
            }
            TirExprKind::Closure { captures, .. } => {
                self.0.extend(capture_source_locals(captures));
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// Adds to `bound` each local `pattern` declares, with the way to what it binds
/// from what `path` leads to.
fn bindings(pattern: &TirPattern, path: &mut Vec<Part>, bound: &mut Vec<(u32, Vec<Part>)>) {
    match pattern {
        TirPattern::Binding { local_index, .. } | TirPattern::Narrow { local_index, .. } => {
            bound.push((*local_index, path.clone()));
        }
        TirPattern::Tuple(elements, _) => {
            for (at, element) in (0..).zip(elements) {
                path.push(Part::Field(at));
                bindings(element, path, bound);
                path.pop();
            }
        }
        TirPattern::Struct { fields, .. } => {
            for field in fields {
                path.push(Part::Field(field.field_index));
                bindings(&field.pattern, path, bound);
                path.pop();
            }
        }
        TirPattern::Variant {
            bindings: payload, ..
        } => {
            path.push(Part::Payload);
            for part in payload {
                bindings(part, path, bound);
            }
            path.pop();
        }
        TirPattern::Or(alternatives) => {
            for alternative in alternatives {
                bindings(alternative, path, bound);
            }
        }
        TirPattern::Wildcard
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. } => {}
    }
}
