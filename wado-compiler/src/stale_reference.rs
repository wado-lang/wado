//! The `stale_reference` lint: a use of a copy after a write to what it copied.
//! A `&` of a type replaced on assignment is a copy of the value, and a closure
//! copies the variables it reads, so either sees the old value. A slice shares
//! its source's storage, and what it reads after a write there is unspecified.
//! It runs on the monomorphized functions, so a generic body is checked per
//! instance, with the type argument the instance made a copy of. See
//! `docs/wep-2026-11-27-writable-references.md`.

use crate::Lints;
use crate::ast::{AstVisitor, Attribute, Expr, attrs_allow, inner_attrs_allow, lint, walk_expr};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::lower::plan::value_copy::funcset::FuncKeyMap;
use crate::lower::plan::value_copy::{mut_ref_params, register_type_templates};
use crate::module_source::ModuleSource;
use crate::name;
use crate::semantics::Semantics;
use crate::tir::{
    CallArg, FunctionRef, TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind,
    TirUnaryOp, TypeId,
};
use crate::tir_place::{Step, local_index, past_deref, step};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

/// Where the lint reports: the modules it reports in, each with the extents of
/// the code an `allow` waives it for. Read off the source before the AST is
/// gone, for the check that runs once the functions are monomorphized.
#[derive(Default)]
pub struct StaleReferenceScope {
    waived: IndexMap<ModuleSource, Vec<(u32, u32)>>,
}

impl StaleReferenceScope {
    pub fn collect(sem: &Semantics, lints: Lints) -> Self {
        let mut scope = Self::default();
        if lints == Lints::Off {
            return scope;
        }
        for (src, module) in lints.modules(&sem.modules) {
            if inner_attrs_allow(&module.inner_attributes, lint::STALE_REFERENCE) {
                continue;
            }
            let mut waivers = Waivers::default();
            for item in &module.items {
                waivers.visit_item(item);
            }
            scope.waived.insert(src.clone(), waivers.extents);
        }
        scope
    }
}

fn waived(extents: &[(u32, u32)], span: &Span) -> bool {
    extents
        .iter()
        .any(|&(start, end)| start <= span.start && span.end <= end)
}

/// The extent of each piece of code an `allow(stale_reference)` covers.
#[derive(Default)]
struct Waivers {
    open: Option<(u32, u32)>,
    extents: Vec<(u32, u32)>,
}

impl AstVisitor<'_> for Waivers {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        if self.open.is_some() || !attrs_allow(attrs, lint::STALE_REFERENCE) {
            body(self);
            return;
        }
        self.open = Some((u32::MAX, 0));
        body(self);
        let (start, end) = self.open.take().unwrap();
        if start <= end {
            self.extents.push((start, end));
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if let Some((start, end)) = &mut self.open {
            let span = expr.span();
            *start = (*start).min(span.start);
            *end = (*end).max(span.end);
        }
        walk_expr(self, expr);
    }
}

/// Every stale read in the functions of `flat` that `scope` reports in, one
/// warning per read however many instances share it.
pub fn stale_reference_diagnostics(
    flat: &FlatPackage,
    scope: &StaleReferenceScope,
) -> Vec<Diagnostic> {
    register_type_templates(flat);
    let mut_ref_params = mut_ref_params(flat);
    let type_table = flat.type_table.borrow();
    let mut seen: IndexSet<(ModuleSource, u32, u32)> = IndexSet::default();
    let mut out = Vec::new();
    for func in &flat.functions {
        let func = func.borrow();
        let (Some(body), Some(extents)) = (&func.body, scope.waived.get(&func.module_source))
        else {
            continue;
        };
        let mut walk = Walk {
            func: &func,
            type_table: &type_table,
            mut_ref_params: &mut_ref_params,
            held: Held::default(),
            found: Vec::new(),
        };
        walk.visit_block(body);
        for read in walk.found {
            if waived(extents, &read.span)
                || !seen.insert((func.module_source.clone(), read.span.start, read.span.end))
            {
                continue;
            }
            out.push(Diagnostic {
                severity: Severity::Warning,
                code: Code::StaleReference,
                message: read.message(&func, &type_table),
                span: Some(DiagnosticSpan::from_span(
                    &read.span,
                    Some(func.module_source.source_path().as_str()),
                )),
            });
        }
    }
    out
}

/// A place a `&` was taken of: a local, the field and dereference steps from
/// it, and the index of each field step among them.
#[derive(Clone, PartialEq, Eq)]
struct Place {
    local: u32,
    steps: Vec<Step>,
    fields: Vec<u32>,
}

impl Place {
    /// The place `expr` names, where it is a local under fields and
    /// dereferences. What a cell holds is behind it, as behind a reference.
    fn of(expr: &TirExpr, type_table: &TypeTable) -> Option<Self> {
        let Some((step, base)) = step(expr) else {
            return local_index(expr).map(|local| Self {
                local,
                steps: Vec::new(),
                fields: Vec::new(),
            });
        };
        let mut place = Self::of(base, type_table)?;
        let step = match (step, &expr.kind) {
            (Step::Field, _) if type_table.is_cell(base.type_id) => Step::Deref,
            (Step::Field, TirExprKind::FieldAccess { field_index, .. }) => {
                place.fields.push(*field_index);
                step
            }
            (Step::Deref, _) => step,
            _ => return None,
        };
        place.steps.push(step);
        Some(place)
    }

    /// What an assignment to `self` does to the storage `other` named when it
    /// was taken. An assignment replaces only what its target holds in itself:
    /// a dereference past the paths' common part leaves that storage.
    fn effect_on(&self, other: &Self) -> Effect {
        if self.local != other.local
            || !one_extends_other(&self.steps, &other.steps)
            || !one_extends_other(&self.fields, &other.fields)
        {
            return Effect::None;
        }
        let common = self.steps.len().min(other.steps.len());
        if other.steps[common..].contains(&Step::Deref) {
            Effect::Rebinds
        } else if self.steps[common..].contains(&Step::Deref) {
            Effect::None
        } else {
            Effect::Replaces
        }
    }
}

fn one_extends_other<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// How the source spells the place `expr` names: a field read through a
/// reference without the `*`.
fn spelling(expr: &TirExpr, type_table: &TypeTable) -> String {
    match (step(expr), &expr.kind) {
        (None, TirExprKind::Local { name, .. }) => name.clone(),
        (Some((Step::Field, base)), TirExprKind::FieldAccess { field_index, .. }) => {
            let name = type_table.field_name(base.type_id, *field_index);
            format!("{}.{name}", spelling(past_deref(base), type_table))
        }
        (Some((Step::Deref, reference)), _) => format!("*{}", spelling(reference, type_table)),
        _ => unreachable!("`Place::of` named the place"),
    }
}

/// What an assignment does to the storage a place named when it was taken.
enum Effect {
    /// It writes no storage the place named, or writes behind a reference the
    /// copy holds too.
    None,
    /// It replaces the storage the assignment's target holds in itself.
    Replaces,
    /// It replaces a reference the place was reached through, which the
    /// target holds: what the reference reached is untouched, and the
    /// place's spelling now names other storage.
    Rebinds,
}

/// What made a copy that a later write leaves behind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copier {
    /// A `&` of a type replaced on assignment. Any other write reaches the
    /// place it names.
    Reference,
    /// A closure, of a variable it reads. Every write leaves it behind.
    Closure,
    /// A slice, or an iterator, of the sequence whose storage it shares. Every
    /// write leaves what it reads unspecified.
    Slice,
}

/// A copy a local holds, or a closure in it: the place copied and its type.
#[derive(Clone)]
struct Taken {
    copier: Copier,
    place: Place,
    spelled: String,
    copied: TypeId,
}

/// What a closure literal holds of the variables around it.
struct Captured {
    copies: Vec<Taken>,
    /// The variables it is lent, which running it writes.
    lent: Vec<Place>,
}

/// A read of a copy a write left behind.
struct StaleRead {
    span: Span,
    /// What holds the copy, as the message calls it.
    holder: String,
    taken: Taken,
    written: Span,
}

impl StaleRead {
    fn message(&self, func: &TirFunction, type_table: &TypeTable) -> String {
        let instance = func
            .monomorph_info
            .as_ref()
            .map(|info| {
                let args: Vec<String> = info
                    .impl_type_args
                    .iter()
                    .chain(&info.method_type_args)
                    .map(|&ty| type_table.name(ty))
                    .collect();
                format!(" in `{}::<{}>`", info.generic_name, args.join(", "))
            })
            .unwrap_or_default();
        let (write, copier) = match self.taken.copier {
            Copier::Reference => (
                "assignment",
                format!("a `&` of `{}`", type_table.name(self.taken.copied)),
            ),
            Copier::Closure => ("write", "a closure that only reads a variable".to_string()),
            Copier::Slice => {
                return format!(
                    "{} shares the storage of `{}`, written at {}:{}, so what it \
                     reads is unspecified{instance}; take it after the write, or \
                     copy its elements before; `#[allow(stale_reference)]` waives \
                     this",
                    self.holder, self.taken.spelled, self.written.line, self.written.column,
                );
            }
        };
        format!(
            "{} holds a copy of `{}` from before the {write} at {}:{}, \
             since {copier} copies the value{instance}; \
             `#[allow(stale_reference)]` waives this",
            self.holder, self.taken.spelled, self.written.line, self.written.column,
        )
    }
}

/// What is known at a point of the walk, each keyed by local.
#[derive(Clone, Default)]
struct Held {
    /// The copies the local holds.
    copies: IndexMap<u32, Vec<Taken>>,
    /// The first of them a write left behind, and that write.
    stale: IndexMap<u32, (Taken, Span)>,
    /// The variables the closure in the local is lent. Using it writes them.
    lent: IndexMap<u32, Vec<Place>>,
}

/// One function's walk, in evaluation order. A write marks the copies it
/// leaves behind only on the path it dominates: a mark made in a branch, a loop
/// body or a labeled block is dropped where that ends.
struct Walk<'a> {
    func: &'a TirFunction,
    type_table: &'a TypeTable,
    mut_ref_params: &'a FuncKeyMap<Vec<bool>>,
    held: Held,
    found: Vec<StaleRead>,
}

impl Walk<'_> {
    fn is_source_local(&self, index: u32) -> bool {
        !name::is_compiler_minted(&self.func.locals[index as usize].name)
    }

    fn take(&mut self, holder: u32, value: &TirExpr) {
        // Read first: `rest = rest.slice(…)` shares what `rest` did.
        let sliced = self.sliced(value);
        self.held.copies.swap_remove(&holder);
        self.held.stale.swap_remove(&holder);
        self.held.lent.swap_remove(&holder);
        if !self.is_source_local(holder) {
            return;
        }
        match &value.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref,
                expr: inner,
            } if self.type_table.ref_is_copy(value.type_id) => {
                let taken = self.taken(Copier::Reference, inner);
                self.held.copies.insert(holder, taken.into_iter().collect());
            }
            _ => {
                if let Some(captured) = self.captured(value) {
                    self.held.copies.insert(holder, captured.copies);
                    self.held.lent.insert(holder, captured.lent);
                } else if let Some(taken) = sliced {
                    self.held.copies.insert(holder, vec![taken]);
                }
            }
        }
    }

    /// The sequence whose storage the value of `expr` shares: the one its method
    /// was called on, or the one a slice it was called on shares. What a free
    /// function returns may share none of its arguments' storage.
    fn sliced(&self, expr: &TirExpr) -> Option<Taken> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                let taken = self.held.copies.get(index)?.first()?;
                (taken.copier == Copier::Slice).then(|| taken.clone())
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
                expr: inner,
            } => self.sliced(inner),
            TirExprKind::Call { func, args, .. } if func.is_method() => {
                let receiver = &args.first()?.expr;
                let taken = self.sliced(receiver).or_else(|| {
                    let source = match &receiver.kind {
                        TirExprKind::Unary {
                            op: TirUnaryOp::Ref,
                            expr: lent,
                        } => lent,
                        _ => receiver,
                    };
                    let mut taken = self.taken(Copier::Slice, source)?;
                    if self.type_table.is_spelled_reference(source.type_id) {
                        taken.place.steps.push(Step::Deref);
                    }
                    Some(taken)
                })?;
                self.type_table
                    .shares_storage(expr.type_id, taken.copied)
                    .then_some(taken)
            }
            _ => None,
        }
    }

    /// What the closure literal `expr` captured, each variable bound by one of
    /// the `let`s ahead of it.
    fn captured(&self, expr: &TirExpr) -> Option<Captured> {
        let TirExprKind::Block(block) = &expr.kind else {
            return None;
        };
        if !matches!(block.tail_expr()?.kind, TirExprKind::Closure { .. }) {
            return None;
        }
        let mut copies = Vec::new();
        let mut lent = Vec::new();
        for stmt in &block.stmts {
            let TirStmtKind::Let {
                value: Some(value), ..
            } = &stmt.kind
            else {
                continue;
            };
            match &value.kind {
                TirExprKind::Unary {
                    op: TirUnaryOp::MutRef,
                    expr: variable,
                } => lent.extend(Place::of(variable, self.type_table)),
                _ => copies.extend(self.taken(Copier::Closure, value)),
            }
        }
        Some(Captured { copies, lent })
    }

    /// Report each closure among the arguments of one call that copied what
    /// another of them writes: the callee runs both, and the copy stays as it
    /// was before the call.
    fn beside<'e>(&mut self, args: impl Iterator<Item = &'e TirExpr>) {
        let closures: Vec<(String, Span, Captured)> =
            args.filter_map(|arg| self.closure_argument(arg)).collect();
        for (at, (holder, span, reader)) in closures.iter().enumerate() {
            let stale = closures
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != at)
                .find_map(|(_, (_, written, writer))| {
                    let taken = reader.copies.iter().find(|taken| {
                        writer
                            .lent
                            .iter()
                            .any(|place| matches!(place.effect_on(&taken.place), Effect::Replaces))
                    })?;
                    Some((taken.clone(), *written))
                });
            if let Some((taken, written)) = stale {
                self.found.push(StaleRead {
                    span: *span,
                    holder: holder.clone(),
                    taken,
                    written,
                });
            }
        }
    }

    /// The closure an argument is, lends or names, as a message calls it.
    fn closure_argument(&self, arg: &TirExpr) -> Option<(String, Span, Captured)> {
        let closure = match &arg.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: lent,
            } => lent,
            _ => arg,
        };
        if let TirExprKind::Local { index, name } = &closure.kind {
            let copies = self.held.copies.get(index).cloned().unwrap_or_default();
            let lent = self.held.lent.get(index)?.clone();
            return Some((format!("`{name}`"), arg.span, Captured { copies, lent }));
        }
        let captured = self.captured(closure)?;
        Some(("this closure".to_string(), arg.span, captured))
    }

    /// Count as written what each `&mut` handed to the call as it stands points
    /// to. One the call takes, `&mut place`, is counted where it is written.
    fn lend_on(&mut self, callee: &FunctionRef, args: &[CallArg], span: Span) {
        let Some(row) = self.mut_ref_params.get(&callee.module_source, &callee.name) else {
            return;
        };
        for (arg, _) in args.iter().zip(row).filter(|(_, is_mut_ref)| **is_mut_ref) {
            if let Some(mut place) = Place::of(&arg.expr, self.type_table) {
                place.steps.push(Step::Deref);
                self.write_place(&place, span);
            }
        }
    }

    fn taken(&self, copier: Copier, copied: &TirExpr) -> Option<Taken> {
        let place = Place::of(copied, self.type_table)?;
        self.is_source_local(place.local).then(|| Taken {
            copier,
            place,
            spelled: spelling(copied, self.type_table),
            copied: copied.type_id,
        })
    }

    /// Mark the copies an assignment to `target` leaves behind, and take what a
    /// local assigned one now holds.
    fn assign(&mut self, target: &TirExpr, value: &TirExpr, span: Span) {
        let Some(written) = Place::of(target, self.type_table) else {
            self.write(target, span);
            return;
        };
        let Held { copies, stale, .. } = &mut self.held;
        for (&holder, taken) in copies {
            taken.retain(|taken| match written.effect_on(&taken.place) {
                Effect::None => true,
                Effect::Replaces => {
                    stale.entry(holder).or_insert_with(|| (taken.clone(), span));
                    true
                }
                Effect::Rebinds => false,
            });
        }
        if written.steps.is_empty() {
            self.take(written.local, value);
        }
    }

    /// Mark the closures and the slices a write in `target` leaves behind.
    fn write(&mut self, target: &TirExpr, span: Span) {
        let mut target = target;
        loop {
            if let Some(place) = Place::of(target, self.type_table) {
                self.write_place(&place, span);
                return;
            }
            match step(target) {
                Some((Step::Field, base)) if self.type_table.is_cell(base.type_id) => return,
                Some((Step::Field | Step::Payload | Step::Index, base)) => target = base,
                Some((Step::Ref | Step::MutRef | Step::Deref, _)) | None => return,
            }
        }
    }

    fn write_place(&mut self, written: &Place, span: Span) {
        let Held { copies, stale, .. } = &mut self.held;
        for (&holder, taken) in copies {
            for taken in taken.iter().filter(|t| t.copier != Copier::Reference) {
                if matches!(written.effect_on(&taken.place), Effect::Replaces) {
                    stale.entry(holder).or_insert_with(|| (taken.clone(), span));
                }
            }
        }
    }

    fn read(&mut self, index: u32, span: Span) {
        if let Some((taken, written)) = self.held.stale.swap_remove(&index) {
            self.held.copies.swap_remove(&index);
            self.found.push(StaleRead {
                span,
                holder: format!("`{}`", self.func.locals[index as usize].name),
                taken,
                written,
            });
        }
        for place in self.held.lent.get(&index).cloned().unwrap_or_default() {
            self.write_place(&place, span);
        }
    }

    /// Walk what may not run, keeping none of the marks it made.
    fn maybe(&mut self, walk: impl FnOnce(&mut Self)) {
        let held = self.held.clone();
        walk(self);
        self.held = held;
    }

    fn maybe_block(&mut self, block: &TirBlock) {
        self.maybe(|walk| walk.visit_block(block));
    }
}

impl TirRefVisitor for Walk<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => {
                self.visit_expr(value);
                self.take(*local_index, value);
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.visit_expr(condition);
                self.maybe_block(then_block);
                if let Some(else_block) = else_block {
                    self.maybe_block(else_block);
                }
            }
            TirStmtKind::Loop { body } | TirStmtKind::LabeledBlock { block: body, .. } => {
                self.maybe_block(body);
            }
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Local { index, .. } => self.read(*index, expr.span),
            TirExprKind::Assign { target, value } => {
                self.visit_expr(value);
                if !matches!(target.kind, TirExprKind::Local { .. }) {
                    self.visit_expr(target);
                }
                self.assign(target, value, expr.span);
            }
            TirExprKind::Binary { op, left, right } if op.is_short_circuit() => {
                self.visit_expr(left);
                self.maybe(|walk| walk.visit_expr(right));
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.maybe_block(then_branch);
                if let Some(else_branch) = else_branch {
                    self.maybe_block(else_branch);
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    self.maybe(|walk| {
                        walk.visit_pattern(&arm.pattern);
                        if let Some(guard) = &arm.guard {
                            walk.visit_expr(guard);
                        }
                        walk.visit_expr(&arm.body);
                    });
                }
            }
            TirExprKind::LabeledBlock { block, .. } => self.maybe_block(block),
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: target,
            } if !expr.marks().capture_box => {
                self.visit_expr(target);
                self.write(target, expr.span);
            }
            TirExprKind::Call { func, args, .. } => {
                self.walk_expr_in_frame(expr);
                self.lend_on(func, args, expr.span);
                self.beside(args.iter().map(|arg| &arg.expr));
            }
            TirExprKind::IndirectCall { args, .. } => {
                self.walk_expr_in_frame(expr);
                self.beside(args.iter());
            }
            _ => self.walk_expr_in_frame(expr),
        }
    }
}
