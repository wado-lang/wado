//! What `wado query reach` reports: each path-scoped declaration and module
//! bound of the entry's package, the modules it admits, the paths it names that
//! match none of them, and which of them use it.
//!
//! A reach admits the modules of its package, and the loaded modules of the
//! entry's package are taken as that package: the caller loads every file of it.

use std::collections::BTreeSet;

use wado_path_pattern::Subpath;

use crate::ast::{AstId, Item, Visibility};
use crate::defs::{DefId, DefKind};
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::reach::{PathSet, Reach, Reaches, bound_attribute};
use crate::resolve::Resolutions;
use crate::semantics::Semantics;
use crate::token::Span;

/// What one entry reports on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// A declaration whose modifier is `internal("…")`.
    Declaration { name: String, def: AstId },
    /// A module's `#![internal(…)]`, over everything the module declares.
    Bound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachEntry {
    pub subject: Subject,
    /// The declaring module's path in its package.
    pub module: String,
    pub line: u32,
    /// The modifier, then the module's bound where it has one.
    pub written: Vec<String>,
    /// The modules it admits beside its own, by path.
    pub reaches: Vec<String>,
    /// Each written path that matches no module of the package.
    pub unmatched: Vec<String>,
    /// The modules beside its own that name it.
    pub used_by: Vec<String>,
}

impl ReachEntry {
    /// The modules it admits that never name it: where it could be narrowed.
    pub fn unused(&self) -> impl Iterator<Item = &str> {
        self.reaches
            .iter()
            .filter(|path| !self.used_by.contains(path))
            .map(String::as_str)
    }
}

/// Every path-scoped declaration and module bound in the modules of the
/// entry's package, by module path and line. Another package's modules, nested
/// or imported, spell their paths from their own root. `left_out` are the
/// paths of the package's modules the caller did not load: a path naming one
/// is not unmatched, though no reach can list it.
#[must_use]
pub fn reach_report(sem: &Semantics, left_out: &[String]) -> Vec<ReachEntry> {
    // A loader error leaves an empty `Semantics`, and one that stopped before
    // resolving weighs no reach: neither answers.
    let (Some(entry), Some(resolutions)) =
        (sem.modules.get(&sem.entry_module_source), sem.resolutions())
    else {
        return Vec::new();
    };
    assert!(
        entry.items.iter().all(|item| matches!(item, Item::Use(_))),
        "the entry must only import the package's modules"
    );
    let defs = resolutions.defs();
    let reaches = sem.symbols.reaches();
    let users = Users::collect(sem, reaches);
    let mut entries = Vec::new();
    let package = sem.entry_module_source.package_id();
    let package_paths = package_paths(sem, reaches);
    let left_out: Vec<Subpath> = left_out
        .iter()
        .map(|path| Subpath::parse(path).expect("a left-out module lies in the package"))
        .collect();
    let mut scoped: IndexMap<&ModuleSource, Vec<DefId>> = IndexMap::default();
    for def in defs.iter() {
        if matches!(defs.visibility(def), Visibility::Within(_)) {
            scoped.entry(defs.module(def)).or_default().push(def);
        }
    }
    for (source, module) in &sem.modules {
        if !matches!(source, ModuleSource::Local { .. }) || source.package_id() != package {
            continue;
        }
        let Some(path) = reaches.path(source) else {
            continue;
        };
        let report = Reporter {
            reaches,
            source,
            path,
            bound: reaches.bound(source),
            package: &package_paths,
            left_out: &left_out,
        };
        if let Some(bound) = report.bound {
            let span = bound_attribute(module)
                .expect("a bound is written as an attribute")
                .span;
            entries.push(report.entry(
                Subject::Bound,
                span,
                reaches.reach(Visibility::Internal, source),
                vec![bound],
                owned(users.by_module.get(source)),
            ));
        }
        for &def in scoped.get(source).into_iter().flatten() {
            let Visibility::Within(scope) = defs.visibility(def) else {
                unreachable!("only path-scoped declarations are listed");
            };
            let mut sets = vec![reaches.scope(scope)];
            sets.extend(report.bound);
            let id = defs.ast_id(def);
            entries.push(
                report.entry(
                    Subject::Declaration {
                        name: rendered_name(resolutions, def),
                        def: id,
                    },
                    defs.span(def)
                        .expect("a path-scoped declaration is written"),
                    resolutions.reach(def),
                    sets,
                    owned(users.by_def.get(&id)),
                ),
            );
        }
    }
    entries.sort_by(|a, b| (&a.module, a.line).cmp(&(&b.module, b.line)));
    entries
}

/// The entry that bounds `def`: its own where its modifier is path-scoped,
/// else its module's bound. `None` when neither limits it, or when it lies
/// outside the entry's package.
#[must_use]
pub fn reach_of(sem: &Semantics, def: AstId, left_out: &[String]) -> Option<ReachEntry> {
    let mut entries = reach_report(sem, left_out);
    let own = entries
        .iter()
        .position(|e| matches!(&e.subject, Subject::Declaration { def: d, .. } if *d == def));
    if let Some(own) = own {
        return Some(entries.swap_remove(own));
    }
    let home = sem.module_of_id(def)?;
    if home.package_id() != sem.entry_module_source.package_id() {
        return None;
    }
    let home = sem.symbols.reaches().path(home)?;
    entries
        .into_iter()
        .find(|e| e.subject == Subject::Bound && e.module == home.as_str())
}

/// The loaded modules of the entry's package but the entry, by path.
fn package_paths<'s>(
    sem: &'s Semantics,
    reaches: &'s Reaches,
) -> Vec<(&'s ModuleSource, &'s Subpath)> {
    let package = sem.entry_module_source.package_id();
    let mut paths: Vec<(&ModuleSource, &Subpath)> = sem
        .modules
        .keys()
        .filter(|module| **module != sem.entry_module_source && module.package_id() == package)
        .filter_map(|module| Some((module, reaches.path(module)?)))
        .collect();
    paths.sort_by_key(|(_, path)| *path);
    paths
}

/// The paths of the modules naming each declaration, and naming anything a
/// module declares.
struct Users<'s> {
    by_def: IndexMap<AstId, BTreeSet<&'s str>>,
    by_module: IndexMap<&'s ModuleSource, BTreeSet<&'s str>>,
}

impl<'s> Users<'s> {
    fn collect(sem: &'s Semantics, reaches: &'s Reaches) -> Self {
        let mut users = Self {
            by_def: IndexMap::default(),
            by_module: IndexMap::default(),
        };
        for (use_id, def) in sem.iter_references() {
            let (Some(from), Some(home)) = (sem.module_of_id(use_id), sem.module_of_id(def)) else {
                continue;
            };
            let Some(from_path) = reaches.path(from) else {
                continue;
            };
            if from == home || *from == sem.entry_module_source {
                continue;
            }
            users
                .by_def
                .entry(def)
                .or_default()
                .insert(from_path.as_str());
            users
                .by_module
                .entry(home)
                .or_default()
                .insert(from_path.as_str());
        }
        users
    }
}

fn owned(paths: Option<&BTreeSet<&str>>) -> Vec<String> {
    paths
        .into_iter()
        .flatten()
        .map(ToString::to_string)
        .collect()
}

struct Reporter<'s> {
    reaches: &'s Reaches,
    source: &'s ModuleSource,
    path: &'s Subpath,
    bound: Option<&'s PathSet>,
    package: &'s [(&'s ModuleSource, &'s Subpath)],
    left_out: &'s [Subpath],
}

impl Reporter<'_> {
    fn entry(
        &self,
        subject: Subject,
        span: Span,
        reach: Reach,
        sets: Vec<&PathSet>,
        used_by: Vec<String>,
    ) -> ReachEntry {
        let reaches = self
            .package
            .iter()
            .filter(|(source, _)| *source != self.source && self.reaches.admits(&reach, source))
            .map(|(_, path)| path.to_string())
            .collect();
        let mut unmatched: Vec<String> = Vec::new();
        for (written, pattern) in sets.iter().flat_map(|set| set.named()) {
            let matches_one = self
                .package
                .iter()
                .map(|(_, path)| *path)
                .chain(self.left_out)
                .any(|path| pattern.matches(path));
            if !matches_one && !unmatched.iter().any(|seen| seen == written) {
                unmatched.push(written.to_string());
            }
        }
        ReachEntry {
            subject,
            module: self.path.to_string(),
            line: span.line,
            written: sets.iter().map(|set| set.written().to_string()).collect(),
            reaches,
            unmatched,
            used_by,
        }
    }
}

/// `def` as a report names it: a field under its struct (`Point.x`), any
/// other member under its owner (`Point::origin`), and an `impl` block's
/// member under the type the block is for.
fn rendered_name(resolutions: &Resolutions, def: DefId) -> String {
    let defs = resolutions.defs();
    let name = defs.name(def);
    let Some(parent) = defs.parent(def) else {
        return name.to_string();
    };
    match defs.kind(parent) {
        DefKind::Struct => format!("{}.{name}", defs.name(parent)),
        DefKind::Impl => match resolutions.impl_self_decl(defs.ast_id(parent)) {
            Some(owner) => format!("{}::{name}", defs.name(owner)),
            None => name.to_string(),
        },
        _ => format!("{}::{name}", defs.name(parent)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_semantics_whose_entry_never_loaded_reports_nothing() {
        assert_eq!(reach_report(&Semantics::empty(), &[]), []);
    }
}
