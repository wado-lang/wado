//! The `stale_reference` lint: a read of a `&` whose place an assignment
//! replaced after the `&` was taken. A `&` of a type replaced on assignment is a
//! copy of the value, so the read sees the old one. It runs on the
//! monomorphized functions, so a generic body is checked per instance, with the
//! type argument the instance made a copy of. See
//! `docs/wep-2026-11-27-writable-references.md`.

use crate::Lints;
use crate::ast::{AstVisitor, Attribute, Expr, attrs_allow, inner_attrs_allow, lint, walk_expr};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name;
use crate::semantics::Semantics;
use crate::tir::{
    TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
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
            refs: IndexMap::default(),
            stale: IndexMap::default(),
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
fn spelling(expr: &TirExpr) -> String {
    match (step(expr), &expr.kind) {
        (None, TirExprKind::Local { name, .. }) => name.clone(),
        (Some((Step::Field, base)), TirExprKind::FieldAccess { field_name, .. }) => {
            format!("{}.{field_name}", spelling(past_deref(base)))
        }
        (Some((Step::Deref, reference)), _) => format!("*{}", spelling(reference)),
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

/// A `&` a local holds: the place it copied and the type it copied.
#[derive(Clone)]
struct Taken {
    place: Place,
    spelled: String,
    copied: TypeId,
}

/// A read of a reference an assignment left behind.
struct StaleRead {
    span: Span,
    holder: String,
    spelled: String,
    copied: TypeId,
    assignment: Span,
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
        format!(
            "`{}` holds a copy of `{}` from before the assignment at {}:{}, \
             since a `&` of `{}` copies the value{instance}; \
             `#[allow(stale_reference)]` waives this",
            self.holder,
            self.spelled,
            self.assignment.line,
            self.assignment.column,
            type_table.name(self.copied),
        )
    }
}

/// One function's walk, in evaluation order. An assignment marks the
/// references it leaves behind only on the path it dominates: a mark made in a
/// branch, a loop body or a labeled block is dropped where that ends.
struct Walk<'a> {
    func: &'a TirFunction,
    type_table: &'a TypeTable,
    refs: IndexMap<u32, Taken>,
    stale: IndexMap<u32, Span>,
    found: Vec<StaleRead>,
}

impl Walk<'_> {
    fn is_source_local(&self, index: u32) -> bool {
        !name::is_compiler_minted(&self.func.locals[index as usize].name)
    }

    fn take(&mut self, holder: u32, value: &TirExpr) {
        self.refs.swap_remove(&holder);
        self.stale.swap_remove(&holder);
        let TirExprKind::Unary {
            op: TirUnaryOp::Ref,
            expr: inner,
        } = &value.kind
        else {
            return;
        };
        let Some(place) = Place::of(inner, self.type_table) else {
            return;
        };
        if self.is_source_local(holder)
            && self.is_source_local(place.local)
            && self.type_table.ref_is_copy(value.type_id)
        {
            self.refs.insert(
                holder,
                Taken {
                    place,
                    spelled: spelling(inner),
                    copied: inner.type_id,
                },
            );
        }
    }

    /// Mark the references an assignment to `target` leaves behind, and take
    /// what a local assigned a `&` now holds.
    fn assign(&mut self, target: &TirExpr, value: &TirExpr, span: Span) {
        let Some(written) = Place::of(target, self.type_table) else {
            return;
        };
        let mut rebound = Vec::new();
        for (&holder, taken) in &self.refs {
            match written.effect_on(&taken.place) {
                Effect::None => {}
                Effect::Replaces => {
                    self.stale.entry(holder).or_insert(span);
                }
                Effect::Rebinds => rebound.push(holder),
            }
        }
        for holder in rebound {
            if !self.stale.contains_key(&holder) {
                self.refs.swap_remove(&holder);
            }
        }
        if written.steps.is_empty() {
            self.take(written.local, value);
        }
    }

    fn read(&mut self, index: u32, span: Span) {
        let Some(assignment) = self.stale.swap_remove(&index) else {
            return;
        };
        let taken = self.refs.swap_remove(&index).unwrap();
        self.found.push(StaleRead {
            span,
            holder: self.func.locals[index as usize].name.clone(),
            spelled: taken.spelled,
            copied: taken.copied,
            assignment,
        });
    }

    /// Walk what may not run, keeping none of the marks it made.
    fn maybe(&mut self, walk: impl FnOnce(&mut Self)) {
        let refs = self.refs.clone();
        let stale = self.stale.clone();
        walk(self);
        self.refs = refs;
        self.stale = stale;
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
            _ => self.walk_expr_in_frame(expr),
        }
    }
}
