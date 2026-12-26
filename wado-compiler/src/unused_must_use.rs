//! The `unused_must_use` lint: a statement that discards a value of a type
//! declared `#[must_use]`, such as a `Result` whose error is lost. See
//! `docs/wep-2026-12-26-must-use-types.md`.

use crate::Lints;
use crate::ast::{
    AstId, AstVisitor, Attribute, Block, Expr, IfExpr, Item, MatchExpr, Stmt, attrs_allow,
    inner_attrs_allow, lint, walk_block, walk_expr, walk_item, walk_stmt,
};
use crate::attribute::MUST_USE;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::IndexSet;
use crate::semantics::Semantics;
use crate::source_place::step;
use crate::tir::TypeId;
use crate::token::Span;

/// Source-level `UnusedMustUse` warnings: every expression whose value nothing
/// takes and whose type, or a type its newtype is over, is `#[must_use]`.
pub fn unused_must_use_diagnostics(sem: &Semantics, lints: Lints) -> Vec<Diagnostic> {
    let mut marked = MarkedTypes(IndexSet::default());
    for module in sem.modules.values() {
        for item in &module.items {
            marked.note(item);
        }
    }
    // A block's own types are reached only from the module that writes them.
    for (_, module) in lints.modules(&sem.modules) {
        for item in &module.items {
            marked.visit_item(item);
        }
    }

    let mut out = Vec::new();
    for (src, module) in lints.modules(&sem.modules) {
        if inner_attrs_allow(&module.inner_attributes, lint::UNUSED_MUST_USE) {
            continue;
        }
        let mut discards = Discards {
            sem,
            marked: &marked,
            discarded: IndexSet::default(),
            valued: IndexSet::default(),
            labels: Vec::new(),
            found: Vec::new(),
        };
        for item in &module.items {
            discards.visit_item(item);
        }
        out.extend(discards.found.into_iter().map(|(ty, span)| Diagnostic {
            severity: Severity::Warning,
            code: Code::UnusedMustUse,
            message: format!(
                "this `{}` is never used; handle it, or discard it with `let _ = …`",
                sem.types.name(ty)
            ),
            span: Some(DiagnosticSpan::from_span(
                &span,
                Some(src.source_path().as_str()),
            )),
        }));
    }
    out
}

/// The declarations marked `#[must_use]`.
struct MarkedTypes(IndexSet<AstId>);

impl MarkedTypes {
    fn note(&mut self, item: &Item) {
        if item.attrs().iter().any(|attr| attr.name == MUST_USE) {
            self.0.insert(item.id());
        }
    }

    /// Whether `ty`, or a type down its newtype chain, is marked. A reference
    /// to one is not: dropping it loses nothing.
    fn holds(&self, sem: &Semantics, ty: TypeId) -> bool {
        let mut at = Some(ty);
        while let Some(ty) = at {
            if sem.types.peel_spelled_refs(ty) != ty {
                return false;
            }
            if sem
                .types
                .decl_of_type(ty)
                .is_some_and(|decl| self.0.contains(&decl))
            {
                return true;
            }
            at = sem.types.get_newtype_base(ty);
        }
        false
    }
}

impl AstVisitor<'_> for MarkedTypes {
    fn visit_item(&mut self, item: &Item) {
        self.note(item);
        walk_item(self, item);
    }
}

/// Whether something takes the value of an expression or a block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    Taken,
    Discarded,
}

/// The discarded `#[must_use]` values of one module outside the code that
/// waives the lint. A parent settles its children before it is walked.
struct Discards<'a> {
    sem: &'a Semantics,
    marked: &'a MarkedTypes,
    /// Expressions yet to be visited whose value nothing takes. Any other is
    /// taken.
    discarded: IndexSet<AstId>,
    /// Blocks yet to be visited whose last statement is a value something
    /// takes. Any other block, such as a function's body, discards it.
    valued: IndexSet<AstId>,
    /// The labeled blocks around this point, innermost last.
    labels: Vec<(String, Value)>,
    found: Vec<(TypeId, Span)>,
}

impl Discards<'_> {
    /// Whether the value of `expr` stays where it was read from, so that
    /// discarding it loses nothing.
    fn reads_a_place(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Ident(_))
            || step(expr).is_some()
            || self.sem.call_lends(expr).is_some()
    }

    fn settle_expr(&mut self, expr: &Expr, value: Value) {
        if value == Value::Discarded {
            self.discarded.insert(expr.id());
        }
    }

    fn settle_block(&mut self, block: &Block, value: Value) {
        if value == Value::Taken {
            self.valued.insert(block.id);
        }
    }

    fn settle_if(&mut self, branch: &IfExpr, value: Value) {
        // Without an `else` the whole is `()`, whatever the branch leaves.
        if let Some(else_block) = &branch.else_block {
            self.settle_block(&branch.then_block, value);
            self.settle_block(else_block, value);
        }
    }

    fn settle_match(&mut self, m: &MatchExpr, value: Value) {
        for arm in &m.arms {
            self.settle_expr(&arm.body, value);
        }
    }

    fn walk_statement(&mut self, stmt: &Stmt, value: Value) {
        match stmt {
            Stmt::Expr(s) => self.settle_expr(&s.expr, value),
            Stmt::If(s) => self.settle_if(s, value),
            Stmt::Match(m) => self.settle_match(m, value),
            Stmt::LabeledBlock(s) => {
                self.settle_block(&s.block, value);
                self.labels.push((s.label.clone(), value));
                walk_stmt(self, stmt);
                self.labels.pop();
                return;
            }
            Stmt::For(s) => {
                if let Some(update) = &s.update {
                    self.settle_expr(update, Value::Discarded);
                }
            }
            Stmt::Break(s) => {
                if let (Some(label), Some(given)) = (&s.label, &s.value)
                    && let Some((_, value)) =
                        self.labels.iter().rev().find(|(name, _)| name == label)
                {
                    self.settle_expr(given, *value);
                }
            }
            Stmt::Let(_)
            | Stmt::Return(_)
            | Stmt::TaskReturn(_)
            | Stmt::While(_)
            | Stmt::ForOf(_)
            | Stmt::Loop(_)
            | Stmt::Continue(_)
            | Stmt::Assert(_)
            | Stmt::Item(_)
            | Stmt::Error(_) => {}
        }
        walk_stmt(self, stmt);
    }
}

impl AstVisitor<'_> for Discards<'_> {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        if !attrs_allow(attrs, lint::UNUSED_MUST_USE) {
            body(self);
        }
    }

    fn visit_block(&mut self, block: &Block) {
        if !self.valued.swap_remove(&block.id) {
            walk_block(self, block);
            return;
        }
        let Some((last, rest)) = block.stmts.split_last() else {
            return;
        };
        for stmt in rest {
            self.visit_stmt(stmt);
        }
        self.walk_statement(last, Value::Taken);
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        self.walk_statement(stmt, Value::Discarded);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        let value = if self.discarded.swap_remove(&expr.id()) {
            Value::Discarded
        } else {
            Value::Taken
        };
        match expr {
            Expr::Block(block) => self.settle_block(block, value),
            Expr::If(branch) => self.settle_if(branch, value),
            Expr::Match(m) => self.settle_match(m, value),
            Expr::WithHandler(w) => self.settle_block(&w.body, value),
            Expr::LabeledBlock(labeled) => {
                self.settle_block(&labeled.block, value);
                self.labels.push((labeled.label.clone(), value));
                walk_expr(self, expr);
                self.labels.pop();
                return;
            }
            Expr::Closure(closure) => {
                // A block here is a function's body, which only `return`
                // gives a value.
                if matches!(closure.body, Expr::Block(_)) {
                    self.settle_expr(&closure.body, Value::Discarded);
                }
            }
            _ => {
                if value == Value::Discarded
                    && !self.reads_a_place(expr)
                    && let Some(ty) = self
                        .sem
                        .expression_types(expr.id())
                        .find(|ty| self.marked.holds(self.sem, *ty))
                {
                    self.found.push((ty, expr.span()));
                }
            }
        }
        walk_expr(self, expr);
    }
}
