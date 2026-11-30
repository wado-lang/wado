//! What `wado query reach` reports: each path-scoped declaration and module
//! bound of the loaded packages, the modules it admits, the paths it names that
//! match none of them, and which of them use it.
//!
//! A reach admits the modules of its package, and the loaded modules are taken
//! as that package: the caller loads every file of it.

use std::path::Path;

use crate::ast::{AstId, Item, Module, Visibility};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::attribute::INTERNAL;
use crate::reach::{PathSet, Reaches};
use crate::semantics::Semantics;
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

/// Every path-scoped declaration and module bound in `sem`'s local modules,
/// by module path and line.
#[must_use]
pub fn reach_report(sem: &Semantics) -> Vec<ReachEntry> {
    let reaches = sem.symbols.reaches();
    let users = Users::collect(sem);
    let mut entries = Vec::new();
    for (source, module) in &sem.modules {
        if !matches!(source, ModuleSource::Local { .. }) {
            continue;
        }
        let Some(path) = reaches.path(source) else {
            continue;
        };
        let report = Reporter {
            sem,
            reaches,
            source,
            path,
            bound: reaches.bound(source),
        };
        if let Some(bound) = report.bound {
            let span = module
                .inner_attributes
                .iter()
                .find(|attr| attr.name == INTERNAL)
                .expect("a bound is written as an attribute")
                .span;
            entries.push(report.entry(
                Subject::Bound,
                span,
                Visibility::Internal,
                vec![bound],
                users.of_module(source),
            ));
        }
        for (name, id, visibility, span) in scoped_declarations(module) {
            let Visibility::Within(scope) = visibility else {
                unreachable!("only path-scoped declarations are listed");
            };
            let mut sets = vec![reaches.scope(scope)];
            sets.extend(report.bound);
            entries.push(report.entry(
                Subject::Declaration { name, def: id },
                span,
                visibility,
                sets,
                users.of_def(id),
            ));
        }
    }
    entries.sort_by(|a, b| (&a.module, a.line).cmp(&(&b.module, b.line)));
    entries
}

/// The modules naming each declaration, and each module's declarations.
struct Users<'s> {
    by_def: IndexMap<AstId, IndexSet<&'s ModuleSource>>,
    by_module: IndexMap<&'s ModuleSource, IndexSet<&'s ModuleSource>>,
}

impl<'s> Users<'s> {
    fn collect(sem: &'s Semantics) -> Self {
        let mut users = Self {
            by_def: IndexMap::default(),
            by_module: IndexMap::default(),
        };
        for (use_id, def) in sem.iter_references() {
            let (Some(from), Some(home)) = (sem.module_of_id(use_id), sem.module_of_id(def)) else {
                continue;
            };
            if from == home || *from == sem.entry_module_source {
                continue;
            }
            users.by_def.entry(def).or_default().insert(from);
            users.by_module.entry(home).or_default().insert(from);
        }
        users
    }

    fn of_def(&self, def: AstId) -> Vec<&'s ModuleSource> {
        self.by_def
            .get(&def)
            .map(|from| from.iter().copied().collect())
            .unwrap_or_default()
    }

    fn of_module(&self, module: &ModuleSource) -> Vec<&'s ModuleSource> {
        self.by_module
            .get(module)
            .map(|from| from.iter().copied().collect())
            .unwrap_or_default()
    }
}

struct Reporter<'s> {
    sem: &'s Semantics,
    reaches: &'s Reaches,
    source: &'s ModuleSource,
    path: &'s str,
    bound: Option<&'s PathSet>,
}

impl Reporter<'_> {
    fn entry(
        &self,
        subject: Subject,
        span: Span,
        visibility: Visibility,
        sets: Vec<&PathSet>,
        users: Vec<&ModuleSource>,
    ) -> ReachEntry {
        let reach = self.reaches.reach(visibility, self.source);
        let package = self.package_paths();
        let reaches = package
            .iter()
            .filter(|(source, _)| *source != self.source && self.reaches.admits(&reach, source))
            .map(|(_, path)| path.to_string())
            .collect();
        let unmatched = sets
            .iter()
            .flat_map(|set| set.named())
            .filter(|(_, pattern)| {
                !package
                    .iter()
                    .any(|(_, path)| pattern.matches(Path::new(path)))
            })
            .map(|(written, _)| written.to_string())
            .collect();
        let mut used_by: Vec<String> = users
            .into_iter()
            .filter_map(|source| self.reaches.path(source))
            .map(ToString::to_string)
            .collect();
        used_by.sort();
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

    /// The loaded modules of the declaring package, by path.
    fn package_paths(&self) -> Vec<(&ModuleSource, &str)> {
        let package = self.source.package_id();
        let mut paths: Vec<(&ModuleSource, &str)> = self
            .sem
            .modules
            .keys()
            .filter(|source| {
                **source != self.sem.entry_module_source && source.package_id() == package
            })
            .filter_map(|source| Some((source, self.reaches.path(source)?)))
            .collect();
        paths.sort_by_key(|(_, path)| *path);
        paths
    }
}

/// Each declaration of `module` whose modifier is `internal("…")`: its name,
/// id, visibility and name span.
fn scoped_declarations(module: &Module) -> Vec<(String, AstId, Visibility, Span)> {
    let mut found = Vec::new();
    let mut take = |name: String, id, visibility, span| {
        if matches!(visibility, Visibility::Within(_)) {
            found.push((name, id, visibility, span));
        }
    };
    for item in &module.items {
        match item {
            Item::Function(f) => take(f.name.clone(), f.id, f.visibility, f.name_span),
            Item::Struct(s) => {
                take(s.name.clone(), s.id, s.visibility, s.name_span);
                for field in &s.fields {
                    let name = format!("{}.{}", s.name, field.name);
                    take(name, field.id, field.visibility, field.name_span);
                }
            }
            Item::Impl(block) => {
                let mut owner = String::new();
                unparse_type_into(&block.ty, &mut owner);
                for method in &block.methods {
                    let name = format!("{owner}::{}", method.name);
                    take(name, method.id, method.visibility, method.name_span);
                }
            }
            Item::Resource(r) => {
                take(r.name.clone(), r.id, r.visibility, r.name_span);
                for method in &r.methods {
                    let name = format!("{}::{}", r.name, method.name);
                    take(name, method.id, method.visibility, method.name_span);
                }
            }
            Item::TupleTypeDecl(d) => {
                let mut head = String::new();
                unparse_type_into(&d.head, &mut head);
                take(head, d.id, d.visibility, d.span);
            }
            other => {
                let Some(visibility) = other.visibility() else {
                    continue;
                };
                let name = declared_name(other).expect("an item with a modifier has a name");
                take(name.to_string(), other.id(), visibility, other.span());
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
