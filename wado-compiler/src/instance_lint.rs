//! What a lint on the monomorphized functions shares with every other: where it
//! reports, and that the instances of one generic body report once.

use crate::Lints;
use crate::ast::{AstVisitor, Attribute, Expr, attrs_allow, inner_attrs_allow, walk_expr};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::token::Span;

/// Where a lint reports: the modules whose functions it judges, and the extents
/// of the code an `allow` waives it for. Read off the source before the AST is
/// gone, for the check that runs once the functions are monomorphized.
pub struct InstanceLint {
    code: Code,
    judged: IndexSet<ModuleSource>,
    waived: Vec<Span>,
}

impl InstanceLint {
    /// The lint `name`, which reports as `code`.
    pub fn collect(sem: &Semantics, lints: Lints, name: &'static str, code: Code) -> Self {
        let mut lint = Self {
            code,
            judged: IndexSet::default(),
            waived: Vec::new(),
        };
        if lints == Lints::Off {
            return lint;
        }
        for (src, module) in lints.modules(&sem.modules) {
            if inner_attrs_allow(&module.inner_attributes, name) {
                continue;
            }
            let mut waivers = Waivers {
                name,
                covered: false,
                open: None,
                extents: Vec::new(),
            };
            for item in &module.items {
                waivers.visit_item(item);
            }
            lint.judged.insert(src.clone());
            lint.waived.extend(waivers.extents);
        }
        lint
    }

    /// Whether the lint reports nowhere.
    pub fn is_off(&self) -> bool {
        self.judged.is_empty()
    }

    pub fn judges(&self, module: &ModuleSource) -> bool {
        self.judged.contains(module)
    }

    pub fn reports(&self) -> Reports<'_> {
        Reports {
            lint: self,
            seen: IndexSet::default(),
            out: Vec::new(),
        }
    }
}

/// The warnings of one lint, one per span however many instances share it.
pub struct Reports<'a> {
    lint: &'a InstanceLint,
    seen: IndexSet<Span>,
    out: Vec<Diagnostic>,
}

impl Reports<'_> {
    /// Warn at `span` in a function of `module`, unless an `allow` waives it
    /// there.
    pub fn warn(&mut self, module: &ModuleSource, span: Span, message: impl FnOnce() -> String) {
        let waived = (self.lint.waived.iter()).any(|extent| extent.encloses(&span));
        if waived || !self.seen.insert(span) {
            return;
        }
        self.out.push(Diagnostic {
            severity: Severity::Warning,
            code: self.lint.code,
            message: message(),
            span: Some(DiagnosticSpan::from_span(
                &span,
                Some(module.source_path().as_str()),
            )),
        });
    }

    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.out
    }
}

/// The extent of each piece of code an `allow` of the lint `name` covers.
struct Waivers {
    name: &'static str,
    /// Whether an `allow` covers the code being read.
    covered: bool,
    /// What that code spans so far.
    open: Option<Span>,
    extents: Vec<Span>,
}

impl AstVisitor<'_> for Waivers {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        if self.covered || !attrs_allow(attrs, self.name) {
            body(self);
            return;
        }
        self.covered = true;
        body(self);
        self.covered = false;
        self.extents.extend(self.open.take());
    }

    fn visit_expr(&mut self, expr: &Expr) {
        if self.covered {
            let span = expr.span();
            let extent = self.open.get_or_insert(span);
            extent.start = extent.start.min(span.start);
            extent.end = extent.end.max(span.end);
        }
        walk_expr(self, expr);
    }
}
