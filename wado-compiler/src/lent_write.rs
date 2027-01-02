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
    BuiltinDeclarations, TirBlock, TirExpr, TirExprKind, TirFunction, TirPattern, TirStmt,
    TirStmtKind, TirUnaryOp, TypeId, capture_source_locals,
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
                names: program.names(|naming| naming.visit_block(body)),
                outer: IndexMap::default(),
                omitted_at: None,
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
    /// The lent name it is reached through, where one is. A write by way of a
    /// name is no write to what lent the name.
    through: Option<u32>,
}

impl Named {
    fn new(place: Place, holder: Option<u32>) -> Self {
        Self {
            place,
            holder,
            through: None,
        }
    }

    fn global(module: &ModuleSource, name: &str) -> Self {
        let storage = Storage::Global(module.clone(), name.to_string());
        let path = Vec::new();
        Self::new(Place { storage, path }, None)
    }

    /// What `path` leads to from here.
    fn under(&self, path: impl IntoIterator<Item = Part>) -> Self {
        let mut named = self.clone();
        named.place.path.extend(path);
        named
    }
}

/// The places each lent name stands for, by the local it is.
type Names = IndexMap<u32, Vec<Named>>;

/// Reads what the names of one body stand for. A closure's numbers its locals
/// apart.
struct Naming<'a> {
    program: &'a Program<'a>,
    names: Names,
}

impl Naming<'_> {
    /// `local` names what `path` leads to in what `lender` lends.
    fn name(&mut self, local: u32, path: &[Part], lender: &TirExpr) {
        let lends = self.program.lends(lender, &self.names).into_iter();
        let named = lends.map(|lend| Named {
            through: Some(local),
            ..lend.named.under(path.iter().copied())
        });
        self.names.insert(local, named.collect());
    }
}

impl TirRefVisitor for Naming<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => {
                self.visit_expr(value);
                self.name(*local_index, &[], value);
            }
            TirStmtKind::WalkLoop { call, lent, body } => {
                self.visit_expr(call);
                self.name(*lent, &[], call);
                self.visit_block(body);
            }
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    for (local, path) in bindings(&arm.pattern) {
                        self.name(local, &path, scrutinee);
                    }
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                }
            }
            TirExprKind::Closure { .. } => {}
            _ => self.walk_expr(expr),
        }
    }
}

/// A place some construct is lent.
#[derive(Clone)]
struct Lend {
    named: Named,
    by_mut: bool,
}

struct Program<'a> {
    table: &'a TypeTable,
    declarations: &'a BuiltinDeclarations,
    /// The places each projection lends besides those it is lent.
    yields: IndexMap<FunctionId, IndexSet<Place>>,
    /// The functions that hand over a cell they make.
    makers: IndexSet<FunctionId>,
}

impl<'a> Program<'a> {
    fn of(flat: &'a FlatPackage, table: &'a TypeTable) -> Self {
        let mut program = Self {
            table,
            declarations: &flat.builtin_declarations,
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
            names: Names,
            places: IndexSet<Place>,
        }
        impl TirRefVisitor for Yielded<'_> {
            fn visit_stmt(&mut self, stmt: &TirStmt) {
                if let TirStmtKind::Yield { value, .. } = &stmt.kind {
                    let lends = self.program.lends(value, &self.names).into_iter();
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
                names: self.names(|naming| naming.visit_block(body)),
                places: IndexSet::default(),
            };
            yielded.visit_block(body);
            if !yielded.places.is_empty() {
                found.insert(id_of(&func), yielded.places);
            }
        }
        found
    }

    /// What the names of the body `read` visits stand for.
    fn names(&self, read: impl FnOnce(&mut Naming<'_>)) -> Names {
        let mut naming = Naming {
            program: self,
            names: Names::default(),
        };
        read(&mut naming);
        naming.names
    }

    /// The places evaluating `expr` itself writes, each with where it says so.
    /// What lends by `&mut` writes too, where the lend begins.
    fn written(&self, expr: &TirExpr, names: &Names) -> Vec<(Named, Span)> {
        match &expr.kind {
            TirExprKind::Assign { target, .. } => (self.places(target, names).into_iter())
                .map(|named| (named, target.span))
                .collect(),
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } => vec![(Named::global(module_source, name), expr.span)],
            _ => Vec::new(),
        }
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
                } => vec![Named::global(module_source, name)],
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
    waits: bool,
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
            if let Some(body) = &func.body {
                scan.visit_block(body);
            }
            let Scan {
                summary, values, ..
            } = scan;
            summaries.insert(Callee::Function(id_of(&func)), summary);
            for (shape, made) in values {
                let known = summaries.entry(Callee::Value(shape)).or_default();
                known.written.extend(made.written);
                known.callees.extend(made.callees);
                known.waits |= made.waits;
            }
        }
        let meanwhile = run_meanwhile(flat);
        let indices = |summary: &Summary| {
            let tasks = if summary.waits { &meanwhile[..] } else { &[] };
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

/// The entries another task may be running where one waits. A command runs once,
/// the test world runs one test at a time, and only an `async` function of the
/// program may wait with its work unfinished.
fn run_meanwhile(flat: &FlatPackage) -> Vec<Callee> {
    if flat.is_test_world() || flat.target_world == COMMAND_WORLD {
        return Vec::new();
    }
    let functions = || flat.functions.iter().map(|func| func.borrow());
    if !functions().any(|func| func.is_async && func.body.is_some()) {
        return Vec::new();
    }
    functions()
        .filter(|func| func.is_cm_export)
        .map(|func| Callee::Function(id_of(&func)))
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
    fn write(&mut self, Named { place, holder, .. }: Named, span: Span) {
        if holder.is_none_or(|local| !self.new_cells.contains(&local)) {
            let written = self.summary.written.entry(place.up_to_inside());
            written.or_insert_with(|| (self.module.clone(), span));
        }
    }
}

impl TirRefVisitor for Scan<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.new_cells.extend(self.program.new_cell(stmt));
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if expr.marks().stores_back {
            return;
        }
        let table = self.program.table;
        self.summary.callees.extend(Callee::of(expr, table));
        self.summary.waits |= self.program.declarations.waits(&expr.kind);
        // A write through a lent name was counted where the lend began.
        let names = Names::default();
        for (named, span) in self.program.written(expr, &names) {
            self.write(named, span);
        }
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: place,
            } => {
                for named in self.program.places(place, &names) {
                    self.write(named, place.span);
                }
            }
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

const WAIVER: &str = "`#[allow(lent_write)]` waives this";

/// Finds where one body lends a place while something may write it.
struct Judge<'a, 'r, 'l> {
    program: &'a Program<'a>,
    effects: &'a Effects,
    func: &'a TirFunction,
    /// What is lent here past the expression that lends it.
    lasting: Vec<Lend>,
    names: Names,
    /// How many of `lasting` each lent name is reached through.
    outer: IndexMap<u32, usize>,
    /// The call an argument being read is left out of, where the callee's
    /// default stands in for it.
    omitted_at: Option<Span>,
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
        let span = self.omitted_at.unwrap_or(span);
        (self.reports).warn(&self.func.module_source, span, || message(table));
    }

    fn lends(&self, expr: &TirExpr) -> Vec<Lend> {
        self.program.lends(expr, &self.names)
    }

    /// Something writes `written` at `span`, while `lasting` is lent.
    fn write(&mut self, written: &Named, span: Span) {
        let outer = written.through.map_or(0, |name| self.outer[&name]);
        let mut others = self.lasting.iter().skip(outer);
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
        let found = (args.iter().flatten().chain(&self.lasting))
            .filter(|lend| !self.is_alone(&lend.named))
            .find_map(|Lend { named, .. }| {
                let sites = (written.iter())
                    .filter(|(written, _)| written.overlaps(&named.place))
                    .map(|(_, site)| site);
                let site = sites.min_by_key(|(_, at)| span.encloses(at))?;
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

    /// `lends`, which `names` are of, last from here on.
    fn last(
        &mut self,
        lends: impl IntoIterator<Item = Lend>,
        names: impl IntoIterator<Item = u32>,
    ) {
        self.lasting.extend(lends);
        let outer = self.lasting.len();
        self.outer
            .extend(names.into_iter().map(|name| (name, outer)));
    }

    /// Run `walk` with `lends` lasting, which `names` are of.
    fn while_lent(
        &mut self,
        lends: impl IntoIterator<Item = Lend>,
        names: impl IntoIterator<Item = u32>,
        walk: impl FnOnce(&mut Self),
    ) {
        let outer = self.lasting.len();
        self.last(lends, names);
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
                self.last(lends, [*local_index]);
            }
            self.alone.extend(self.program.new_cell(stmt));
        }
        self.lasting.truncate(outer);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::WalkLoop { call, lent, body } => {
                self.visit_expr(call);
                let TirExprKind::Call { args, .. } = &call.kind else {
                    unreachable!("a walk is called")
                };
                let walked = args.iter().flat_map(|arg| self.lends(&arg.expr));
                let lends: Vec<Lend> = walked.chain(self.lends(call)).collect();
                self.while_lent(lends, [*lent], |judge| judge.turns(body));
            }
            TirStmtKind::Loop { body } => self.turns(body),
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if HandedOn::is_field_of_local(expr) || expr.marks().stores_back {
            return;
        }
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.alone.shift_remove(index);
            }
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    // A default is spelled at the callee, not in the call.
                    let omitted = !expr.span.encloses(&arg.expr.span);
                    let outer = self.omitted_at;
                    self.omitted_at = outer.or(omitted.then_some(expr.span));
                    self.visit_expr(&arg.expr);
                    self.omitted_at = outer;
                }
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
                    let bound = bindings(&arm.pattern);
                    let held = lends.iter().filter(|_| !bound.is_empty()).cloned();
                    let names = bound.iter().map(|&(local, _)| local);
                    self.while_lent(held, names, |judge| {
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
                let outer = std::mem::take(&mut self.outer);
                let inner = self.program.names(|naming| naming.visit_expr(body));
                let names = std::mem::replace(&mut self.names, inner);
                self.visit_expr(body);
                self.names = names;
                self.outer = outer;
                self.lasting = lasting;
                self.alone = alone;
            }
            _ => {
                self.walk_expr(expr);
                for (written, span) in self.program.written(expr, &self.names) {
                    self.write(&written, span);
                }
            }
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

/// Each local `pattern` declares, with the way to what it binds from what is
/// matched.
fn bindings(pattern: &TirPattern) -> Vec<(u32, Vec<Part>)> {
    let mut bound = Vec::new();
    bindings_under(pattern, &mut Vec::new(), &mut bound);
    bound
}

fn bindings_under(pattern: &TirPattern, path: &mut Vec<Part>, bound: &mut Vec<(u32, Vec<Part>)>) {
    match pattern {
        TirPattern::Binding { local_index, .. } | TirPattern::Narrow { local_index, .. } => {
            bound.push((*local_index, path.clone()));
        }
        TirPattern::Tuple(elements, _) => {
            for (at, element) in (0..).zip(elements) {
                path.push(Part::Field(at));
                bindings_under(element, path, bound);
                path.pop();
            }
        }
        TirPattern::Struct { fields, .. } => {
            for field in fields {
                path.push(Part::Field(field.field_index));
                bindings_under(&field.pattern, path, bound);
                path.pop();
            }
        }
        TirPattern::Variant {
            bindings: payload, ..
        } => {
            path.push(Part::Payload);
            for part in payload {
                bindings_under(part, path, bound);
            }
            path.pop();
        }
        TirPattern::Or(alternatives) => {
            for alternative in alternatives {
                bindings_under(alternative, path, bound);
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
