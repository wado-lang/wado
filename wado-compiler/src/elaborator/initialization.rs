//! A name declared by `let x: T;` is read only where every path has assigned
//! it, and without `mut` no path assigns it twice.

use super::flow::{Check, Fact};
use crate::ast::{AstId, IdentExpr, LetStmt, Pattern};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::token::Span;

/// What is known at one point about the names declared without an initializer.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Assigned {
    /// Those that some path reaching here leaves unassigned.
    unassigned: IndexSet<AstId>,
    /// Those that some path reaching here has assigned.
    assigned: IndexSet<AstId>,
}

impl Fact for Assigned {
    fn join(mut self, other: Self) -> Self {
        self.unassigned.extend(other.unassigned);
        self.assigned.extend(other.assigned);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Fault {
    /// A read a path reaches with the name unassigned.
    Unassigned,
    /// A closure naming it where a path leaves it unassigned.
    CapturedUnassigned,
    /// A second assignment without `mut`.
    AssignedTwice,
}

/// A use of a name declared without an initializer that the rule refuses.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct InitError {
    fault: Fault,
    name: String,
    span: Span,
}

impl From<InitError> for Diagnostic {
    fn from(InitError { fault, name, span }: InitError) -> Self {
        let (code, message) = match fault {
            Fault::Unassigned => (
                Code::UninitializedVariable,
                format!("'{name}' is used before initialization"),
            ),
            Fault::CapturedUnassigned => (
                Code::UninitializedVariable,
                format!("'{name}' is captured by a closure before initialization"),
            ),
            Fault::AssignedTwice => (
                Code::ImmutableAssignment,
                format!("cannot assign twice to immutable variable '{name}'"),
            ),
        };
        Diagnostic {
            severity: Severity::Error,
            code,
            message,
            span: Some(DiagnosticSpan::from_span(&span, None)),
        }
    }
}

pub(super) struct Initialization<'r> {
    /// The declaration each name refers to.
    references: &'r IndexMap<AstId, AstId>,
    /// The names declared so far, and whether each is `mut`.
    declared: IndexMap<AstId, bool>,
    /// What held where each enclosing closure was made. It knows the names
    /// declared outside the closure.
    closures: Vec<Assigned>,
    errors: Vec<InitError>,
}

impl<'r> Initialization<'r> {
    pub(super) fn new(references: &'r IndexMap<AstId, AstId>) -> Self {
        Self {
            references,
            declared: IndexMap::default(),
            closures: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// The refused uses, in source order.
    pub(super) fn into_errors(mut self) -> Vec<InitError> {
        self.errors.sort_by_key(|e| (e.span.line, e.span.column));
        self.errors
    }

    /// The name's declaration, where that has no initializer, and whether it
    /// is `mut`.
    fn declaration(&self, ident: &IdentExpr) -> Option<(AstId, bool)> {
        let id = self.references.get(&ident.id)?;
        let is_mut = self.declared.get(id)?;
        Some((*id, *is_mut))
    }

    fn captured(&self, declaration: AstId) -> bool {
        self.closures.last().is_some_and(|made| {
            made.unassigned.contains(&declaration) || made.assigned.contains(&declaration)
        })
    }

    /// A loop's body is walked more than once, and each error counts once.
    fn report(&mut self, fault: Fault, ident: &IdentExpr, span: Span) {
        let error = InitError {
            fault,
            name: ident.name.clone(),
            span,
        };
        if !self.errors.contains(&error) {
            self.errors.push(error);
        }
    }
}

impl Check for Initialization<'_> {
    type Fact = Assigned;

    fn declare(&mut self, let_stmt: &LetStmt, at: &mut Assigned) {
        let (id, is_mut) = match &let_stmt.pattern {
            Pattern::Ident { id, .. } => (*id, let_stmt.is_mut),
            Pattern::MutIdent { id, .. } => (*id, true),
            pattern => unreachable!("the parser refuses a `let` of {pattern:?} without a value"),
        };
        self.declared.insert(id, is_mut);
        // A loop declares it again on each turn.
        at.assigned.shift_remove(&id);
        at.unassigned.insert(id);
    }

    fn read(&mut self, ident: &IdentExpr, at: &Assigned) {
        let Some((id, _)) = self.declaration(ident) else {
            return;
        };
        if at.unassigned.contains(&id) {
            let fault = if self.captured(id) {
                Fault::CapturedUnassigned
            } else {
                Fault::Unassigned
            };
            self.report(fault, ident, ident.span);
        }
    }

    /// A name declared with an initializer is the write check's to judge.
    fn assign(&mut self, ident: &IdentExpr, span: Span, at: &mut Assigned) {
        let Some((id, is_mut)) = self.declaration(ident) else {
            return;
        };
        if self.captured(id) && at.unassigned.contains(&id) {
            self.report(Fault::CapturedUnassigned, ident, span);
            return;
        }
        if !is_mut && at.assigned.contains(&id) {
            self.report(Fault::AssignedTwice, ident, span);
        }
        at.unassigned.shift_remove(&id);
        at.assigned.insert(id);
    }

    fn enter_closure(&mut self, at: &Assigned) -> bool {
        self.closures.push(at.clone());
        true
    }

    fn leave_closure(&mut self) {
        self.closures.pop();
    }
}
