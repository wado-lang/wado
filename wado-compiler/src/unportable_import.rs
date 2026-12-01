//! The `unportable_import` lint: a `use` of a module only a `wado` host links,
//! in a component built for a host that does not. See
//! `docs/spec-diagnostics.md`.

use crate::Lints;
use crate::ast::{Item, attrs_allow, inner_attrs_allow, lint};
use crate::attribute::WadoHost;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::semantics::Semantics;

/// Source-level `UnportableImport` warnings, in the modules `lints` names: each
/// `use` naming a module `#![wado_host_bound(…)]` binds to a host beyond
/// `host`, the one the component is built for (`None` for any host).
pub fn unportable_import_diagnostics(
    sem: &Semantics,
    lints: Lints,
    host: Option<WadoHost>,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in lints.modules(&sem.modules) {
        if inner_attrs_allow(&module.inner_attributes, lint::UNPORTABLE_IMPORT) {
            continue;
        }
        for item in &module.items {
            let Item::Use(decl) = item else {
                continue;
            };
            let target = sem.resolve_module_from(src, &decl.source);
            let Some(bound) = sem
                .modules
                .get(&target)
                .and_then(crate::ast::Module::wado_host_bound)
            else {
                continue;
            };
            if host.is_some_and(|host| host >= bound)
                || attrs_allow(&decl.attrs, lint::UNPORTABLE_IMPORT)
            {
                continue;
            }
            out.push(Diagnostic {
                severity: Severity::Warning,
                code: Code::UnportableImport,
                message: format!(
                    "`{}` runs only on {}; `#[allow(unportable_import)]` waives this",
                    decl.source.value,
                    host_phrase(bound),
                ),
                span: Some(DiagnosticSpan::from_span(
                    &decl.source_span,
                    Some(src.source_path().as_str()),
                )),
            });
        }
    }
    out
}

fn host_phrase(host: WadoHost) -> &'static str {
    match host {
        WadoHost::Runtime => {
            "a `wado` runtime host (`wado run`, `wado test`, `wado serve`, `wado build --exe`)"
        }
        WadoHost::Toolchain => "the `wado` toolchain host (`wado run`, `wado test`, `wado serve`)",
    }
}
