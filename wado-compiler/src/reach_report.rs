//! What `wado query reach` reports: each path-scoped declaration and module
//! bound of the entry's package, the modules it admits, the paths it names that
//! match none of them, and which of them use it.
//!
//! A reach admits the modules of its package, and the loaded modules of the
//! entry's package are taken as that package: the caller loads every file of it.

use std::collections::BTreeSet;
use std::path::Path;

use crate::ast::{AstId, ImplBlock, Item, Module, Visibility};
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::reach::{PathSet, Reach, Reaches, bound_attribute};
use crate::semantics::Semantics;
use crate::signature_reach::head_reach;
use crate::token::Span;
use crate::unparse::unparse_type_into;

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
    pub line: usize,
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
    // A loader error leaves an empty `Semantics`, which answers nothing.
    let Some(entry) = sem.modules.get(&sem.entry_module_source) else {
        return Vec::new();
    };
    assert!(
        entry.items.iter().all(|item| matches!(item, Item::Use(_))),
        "the entry must only import the package's modules"
    );
    let reaches = sem.symbols.reaches();
    let users = Users::collect(sem, reaches);
    let mut entries = Vec::new();
    let package = sem.entry_module_source.package_id();
    let package_paths = package_paths(sem, reaches);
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
            left_out,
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
        for decl in scoped_declarations(module) {
            let Visibility::Within(scope) = decl.visibility else {
                unreachable!("only path-scoped declarations are listed");
            };
            let cap = match decl.enclosing {
                Enclosing::Module => Reach::Everywhere,
                Enclosing::Owner(visibility) => reaches.reach(visibility, source),
                // An analysis that stopped before resolving leaves the head's
                // names unweighed, and the CLI warns its result incomplete.
                Enclosing::Impl(block) => {
                    sem.resolutions().map_or(Reach::Everywhere, |resolutions| {
                        head_reach(resolutions, block)
                    })
                }
            };
            let mut sets = vec![reaches.scope(scope)];
            sets.extend(report.bound);
            entries.push(report.entry(
                Subject::Declaration {
                    name: decl.name,
                    def: decl.id,
                },
                decl.span,
                reaches.meet(&reaches.reach(decl.visibility, source), &cap),
                sets,
                owned(users.by_def.get(&decl.id)),
            ));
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
        .find(|e| e.subject == Subject::Bound && e.module == home)
}

/// The loaded modules of the entry's package but the entry, by path.
fn package_paths<'s>(sem: &'s Semantics, reaches: &'s Reaches) -> Vec<(&'s ModuleSource, &'s str)> {
    let package = sem.entry_module_source.package_id();
    let mut paths: Vec<(&ModuleSource, &str)> = sem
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
            users.by_def.entry(def).or_default().insert(from_path);
            users.by_module.entry(home).or_default().insert(from_path);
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
    path: &'s str,
    bound: Option<&'s PathSet>,
    package: &'s [(&'s ModuleSource, &'s str)],
    left_out: &'s [String],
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
                .chain(self.left_out.iter().map(String::as_str))
                .any(|path| pattern.matches(Path::new(path)));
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

/// What a declaration's reach is capped by.
enum Enclosing<'m> {
    Module,
    /// A struct's or a resource's own modifier.
    Owner(Visibility),
    Impl(&'m ImplBlock),
}

struct ScopedDecl<'m> {
    name: String,
    id: AstId,
    visibility: Visibility,
    span: Span,
    enclosing: Enclosing<'m>,
}

/// Each declaration of `module` whose modifier is `internal("…")`.
fn scoped_declarations(module: &Module) -> Vec<ScopedDecl<'_>> {
    let mut found = Vec::new();
    let mut take = |name: String, id, visibility, span, enclosing| {
        if matches!(visibility, Visibility::Within(_)) {
            found.push(ScopedDecl {
                name,
                id,
                visibility,
                span,
                enclosing,
            });
        }
    };
    for item in &module.items {
        match item {
            Item::Function(f) => take(
                f.name.clone(),
                f.id,
                f.visibility,
                f.name_span,
                Enclosing::Module,
            ),
            Item::Struct(s) => {
                take(
                    s.name.clone(),
                    s.id,
                    s.visibility,
                    s.name_span,
                    Enclosing::Module,
                );
                for field in &s.fields {
                    let name = format!("{}.{}", s.name, field.name);
                    let owner = Enclosing::Owner(s.visibility);
                    take(name, field.id, field.visibility, field.name_span, owner);
                }
            }
            Item::Impl(block) => {
                let mut owner = String::new();
                unparse_type_into(&block.ty, &mut owner);
                for method in &block.methods {
                    let name = format!("{owner}::{}", method.name);
                    let head = Enclosing::Impl(block);
                    take(name, method.id, method.visibility, method.name_span, head);
                }
                for constant in &block.constants {
                    let name = format!("{owner}::{}", constant.name);
                    let head = Enclosing::Impl(block);
                    take(
                        name,
                        constant.id,
                        constant.visibility,
                        constant.name_span,
                        head,
                    );
                }
            }
            Item::Resource(r) => {
                take(
                    r.name.clone(),
                    r.id,
                    r.visibility,
                    r.name_span,
                    Enclosing::Module,
                );
                for method in &r.methods {
                    let name = format!("{}::{}", r.name, method.name);
                    let owner = Enclosing::Owner(r.visibility);
                    take(name, method.id, method.visibility, method.name_span, owner);
                }
            }
            Item::TupleTypeDecl(d) => {
                let mut head = String::new();
                unparse_type_into(&d.head, &mut head);
                take(head, d.id, d.visibility, d.span, Enclosing::Module);
            }
            other => {
                let Some(visibility) = other.visibility() else {
                    continue;
                };
                let name = declared_name(other).expect("an item with a modifier has a name");
                take(
                    name.to_string(),
                    other.id(),
                    visibility,
                    other.span(),
                    Enclosing::Module,
                );
            }
        }
    }
    found
}

fn declared_name(item: &Item) -> Option<&str> {
    match item {
        Item::Interface(d) => Some(&d.name),
        Item::Trait(d) => Some(&d.name),
        Item::Global(d) => Some(&d.name),
        Item::BuiltinTypeDecl(d) => Some(&d.name),
        other => other.type_decl().map(|head| head.name),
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
