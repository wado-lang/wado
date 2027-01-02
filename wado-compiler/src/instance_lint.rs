//! What a lint on the monomorphized functions shares with every other: where it
//! reports, and that the instances of one generic body report once.

use crate::Lints;
use crate::ast::{AstVisitor, Attribute, Expr, attrs_allow, inner_attrs_allow, walk_expr};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::token::Span;

/// Where a lint reports: the modules it reports in, each with the extents of
/// the code an `allow` waives it for. Read off the source before the AST is
/// gone, for the check that runs once the functions are monomorphized.
pub struct InstanceLint {
    code: Code,
    waived: IndexMap<ModuleSource, Vec<(u32, u32)>>,
}

impl InstanceLint {
    /// The lint `name`, which reports as `code`.
    pub fn collect(sem: &Semantics, lints: Lints, name: &'static str, code: Code) -> Self {
        let mut lint = Self {
            code,
            waived: IndexMap::default(),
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
                open: None,
                extents: Vec::new(),
            };
            for item in &module.items {
                waivers.visit_item(item);
            }
            lint.waived.insert(src.clone(), waivers.extents);
        }
        lint
    }

    /// Whether the lint reports nowhere.
    pub fn is_off(&self) -> bool {
        self.waived.is_empty()
    }

    pub fn judges(&self, module: &ModuleSource) -> bool {
        self.waived.contains_key(module)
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
    seen: IndexSet<(ModuleSource, u32, u32)>,
    out: Vec<Diagnostic>,
}

impl Reports<'_> {
    /// Warn at `span` of `module`, which the lint judges, unless an `allow`
    /// waives it there.
    pub fn warn(&mut self, module: &ModuleSource, span: Span, message: impl FnOnce() -> String) {
        let waived = (self.lint.waived[module].iter())
            .any(|&(start, end)| start <= span.start && span.end <= end);
        if waived || !(self.seen).insert((module.clone(), span.start, span.end)) {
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
    open: Option<(u32, u32)>,
    extents: Vec<(u32, u32)>,
}

impl AstVisitor<'_> for Waivers {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        if self.open.is_some() || !attrs_allow(attrs, self.name) {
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
