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
use crate::name::INTERNAL_PREFIX;
use crate::semantics::Semantics;
use crate::tir::{
    TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

/// Where the lint reports: the modules it reports in, each with the extents of
/// the code an `allow` waives it for. Read off the source before the AST is
/// gone, for the check that runs once the functions are monomorphized.
#[derive(Default)]
pub struct StaleReferenceScope {
    waived: IndexMap<ModuleSource, Vec<(usize, usize)>>,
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

    fn waives(&self, module: &ModuleSource, span: &Span) -> Option<bool> {
        let extents = self.waived.get(module)?;
        Some(
            extents
                .iter()
                .any(|&(start, end)| start <= span.start && span.end <= end),
        )
    }
}

/// The extent of each piece of code an `allow(stale_reference)` covers.
#[derive(Default)]
struct Waivers {
    open: Option<(usize, usize)>,
    extents: Vec<(usize, usize)>,
}

impl AstVisitor<'_> for Waivers {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        if self.open.is_some() || !attrs_allow(attrs, lint::STALE_REFERENCE) {
            body(self);
            return;
        }
        self.open = Some((usize::MAX, 0));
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
    let mut seen: IndexSet<(ModuleSource, usize, usize)> = IndexSet::default();
    let mut out = Vec::new();
    for func in &flat.functions {
        let func = func.borrow();
        let Some(body) = &func.body else {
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
            if scope.waives(&func.module_source, &read.span) != Some(false)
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

/// A place a `&` was taken of: a local and the fields under it.
#[derive(Clone, PartialEq, Eq)]
struct Place {
    local: u32,
    fields: Vec<u32>,
}

impl Place {
    /// The place `expr` names, with its spelling.
    fn of(expr: &TirExpr) -> Option<(Self, String)> {
        match &expr.kind {
            TirExprKind::Local { index, name } => Some((
                Self {
                    local: *index,
                    fields: Vec::new(),
                },
                name.clone(),
            )),
            TirExprKind::FieldAccess {
                expr,
                field_index,
                field_name,
            } => {
                let (mut place, spelled) = Self::of(expr)?;
                place.fields.push(*field_index);
                Some((place, format!("{spelled}.{field_name}")))
            }
            _ => None,
        }
    }

    /// Whether an assignment to `self` replaces what `other` names, or a part
    /// of it.
    fn overlaps(&self, other: &Self) -> bool {
        self.local == other.local
            && self
                .fields
                .iter()
                .zip(&other.fields)
                .all(|(a, b)| a == b)
    }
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
        !self.func.locals[index as usize]
            .name
            .starts_with(INTERNAL_PREFIX)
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
        let Some((place, spelled)) = Place::of(inner) else {
            return;
        };
        if self.is_source_local(holder)
            && self.is_source_local(place.local)
            && self.type_table.ref_is_copy(inner.type_id)
        {
            self.refs.insert(
                holder,
                Taken {
                    place,
                    spelled,
                    copied: inner.type_id,
                },
            );
        }
    }

    /// Mark the references an assignment to `target` leaves behind, and take
    /// what a local assigned a `&` now holds.
    fn assign(&mut self, target: &TirExpr, value: &TirExpr, span: Span) {
        let Some((written, _)) = Place::of(target) else {
            return;
        };
        for (&holder, taken) in &self.refs {
            if written.overlaps(&taken.place) {
                self.stale.entry(holder).or_insert(span);
            }
        }
        if written.fields.is_empty() {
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
            TirExprKind::Match { expr: scrutinee, arms } => {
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
