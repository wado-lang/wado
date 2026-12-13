//! The `unportable_import` lint: a component importing a module only a `wado`
//! host links, built for a host that does not. See `docs/spec-diagnostics.md`.

use crate::ast::{Item, attrs_allow, inner_attrs_allow, lint};
use crate::attribute::WadoHost;
use crate::compiler_host::DiagnosticSpan;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::{Lints, reach};

/// The warnings a component owes if it imports the package each names. Only
/// the import plan says what it imports: a dependency may reach the package,
/// and a `use` nothing calls through may not.
#[derive(Default)]
pub struct UnportableSites {
    sites: Vec<Site>,
}

struct Site {
    package: String,
    message: String,
    span: DiagnosticSpan,
}

impl UnportableSites {
    /// The warnings for the packages `imported` says the component imports,
    /// each with the `use` it sits at.
    pub fn warnings(
        self,
        imported: impl Fn(&str) -> bool,
    ) -> impl Iterator<Item = (String, DiagnosticSpan)> {
        self.sites
            .into_iter()
            .filter(move |site| imported(&site.package))
            .map(|site| (site.message, site.span))
    }
}

/// Each `use` in the modules `lints` names that leaves them for a module
/// reaching a package whose modules `#![wado_host_bound(…)]` binds to a host
/// beyond `host`, the one the component is built for (`None` for any host). A
/// `use` between two of those modules is no site: the inner one leaving them
/// is.
pub fn unportable_import_sites(
    sem: &Semantics,
    lints: Lints,
    host: Option<WadoHost>,
) -> UnportableSites {
    let mut packages: IndexMap<String, (WadoHost, Vec<&ModuleSource>)> = IndexMap::default();
    for (source, module) in &sem.modules {
        let Some(bound) = module.wado_host_bound() else {
            continue;
        };
        let (package_bound, modules) = packages
            .entry(package_of(source))
            .or_insert((bound, Vec::new()));
        assert_eq!(
            *package_bound, bound,
            "the modules of `{source}`'s package name one host"
        );
        modules.push(source);
    }
    packages.retain(|_, (bound, _)| host.is_none_or(|host| host < *bound));
    if packages.is_empty() {
        return UnportableSites::default();
    }
    let linted: IndexSet<&ModuleSource> = lints.modules(&sem.modules).map(|(s, _)| s).collect();
    let reaching: Vec<IndexSet<ModuleSource>> = {
        let importers = importers(sem);
        packages
            .values()
            .map(|(_, modules)| {
                reach(modules.iter().copied(), |s| {
                    importers.get(s).cloned().unwrap_or_default()
                })
            })
            .collect()
    };
    let mut sites = Vec::new();
    for (src, module) in lints.modules(&sem.modules) {
        if inner_attrs_allow(&module.inner_attributes, lint::UNPORTABLE_IMPORT) {
            continue;
        }
        for item in &module.items {
            let Item::Use(decl) = item else {
                continue;
            };
            // A malformed asset path is analysis's to report.
            let Some(target) = sem.resolve_use(src, decl) else {
                continue;
            };
            if linted.contains(&target) || attrs_allow(&decl.attrs, lint::UNPORTABLE_IMPORT) {
                continue;
            }
            for ((package, &(bound, _)), reaching) in packages.iter().zip(&reaching) {
                if !reaching.contains(&target) {
                    continue;
                }
                let message = if package_of(&target) == *package {
                    format!(
                        "`{}` runs only on {}",
                        decl.source.value,
                        host_phrase(bound)
                    )
                } else {
                    format!(
                        "`{}` reaches `{package}`, which runs only on {}",
                        decl.source.value,
                        host_phrase(bound),
                    )
                };
                sites.push(Site {
                    package: package.clone(),
                    message: format!("{message}; `#[allow(unportable_import)]` waives this"),
                    span: DiagnosticSpan::from_span(
                        &decl.source_span,
                        Some(src.source_path().as_str()),
                    ),
                });
            }
        }
    }
    UnportableSites { sites }
}

/// The package `source` belongs to, as an import plan names it: `core:eval` for
/// `core:eval/eval_host.wado`.
fn package_of(source: &ModuleSource) -> String {
    let mut name = source.to_string();
    if let Some(slash) = name.find('/') {
        name.truncate(slash);
    }
    name
}

/// Each module, and the modules whose `use`s name it.
fn importers(sem: &Semantics) -> IndexMap<ModuleSource, Vec<&ModuleSource>> {
    let mut importers: IndexMap<ModuleSource, Vec<&ModuleSource>> = IndexMap::default();
    for (src, module) in &sem.modules {
        for item in &module.items {
            if let Item::Use(decl) = item
                && let Some(target) = sem.resolve_use(src, decl)
            {
                importers.entry(target).or_default().push(src);
            }
        }
    }
    importers
}

fn host_phrase(host: WadoHost) -> &'static str {
    match host {
        WadoHost::Runtime => {
            "a `wado` runtime host (`wado run`, `wado test`, `wado serve`, `wado exe`)"
        }
        WadoHost::Toolchain => "the `wado` toolchain host (`wado run`, `wado test`, `wado serve`)",
    }
}
