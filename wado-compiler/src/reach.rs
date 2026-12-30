//! How far a declaration reaches: the set of modules that may name it.
//!
//! A path-scoped `internal("./p", …)` reaches its own file and the modules its
//! paths match, and a `#![internal(…)]` bounds every item of its module, so two
//! reaches need not nest. Every comparison here is one of sets, and a pattern
//! stands for each path it would match, whether or not a file lies there.
//!
//! See `docs/spec-modules.md` § Path-Scoped Reach.

use std::sync::{Arc, Mutex};

use wado_path_pattern::{PathPattern, Subpath, path_outside};

use crate::ast::{AstId, AttrArg, InnerAttribute, Item, Module, PathScope, StrLit, Visibility};
use crate::attribute::INTERNAL;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::IndexMap;
use crate::layered::LayeredMap;
use crate::module_source::{ModuleSource, ModuleSourceInterner, PackageId};
use crate::token::Span;

/// The most names a path may hold after its first `**`. Comparing two sets
/// costs time exponential in them, and a layout needs one or two.
const NAMES_AFTER_ANY_DEPTH: usize = 4;

/// What one `internal(…)` list, or one module bound, admits: the declaring
/// file and the paths its patterns match.
#[derive(Debug)]
pub struct PathSet {
    /// The declaring file's own path, then one pattern per path in `named`.
    patterns: Vec<PathPattern>,
    /// Each path that resolved, as written.
    named: Vec<String>,
    /// `internal("./a.wado")`, as source writes it.
    written: String,
}

impl PathSet {
    /// Whether the set admits the module at `path` in its package.
    #[must_use]
    pub fn matches(&self, path: &Subpath) -> bool {
        self.patterns.iter().any(|pattern| pattern.matches(path))
    }

    #[must_use]
    pub fn written(&self) -> &str {
        &self.written
    }

    /// Each path the set names, as written, beside the pattern it resolved to.
    pub fn named(&self) -> impl Iterator<Item = (&str, &PathPattern)> {
        let resolved = self.patterns.get(1..).unwrap_or_default();
        assert_eq!(resolved.len(), self.named.len());
        self.named.iter().map(String::as_str).zip(resolved)
    }
}

/// The modules a declaration reaches.
#[derive(Debug, Clone)]
pub enum Reach {
    /// No module: what two reaches sharing none meet in.
    Nowhere,
    /// Its own module alone.
    File(ModuleSource),
    /// The modules of `package` that every one of `sets` admits; with no set,
    /// the whole package.
    Within {
        package: PackageId,
        sets: Vec<Arc<PathSet>>,
    },
    /// Every module, in any package.
    Everywhere,
}

impl Reach {
    /// The reach as a diagnostic words it: "`x` is {phrase}".
    #[must_use]
    pub fn phrase(&self) -> String {
        match self {
            Reach::Nowhere => "reached by no module".to_string(),
            Reach::File(_) => "private to its defining file".to_string(),
            Reach::Within { sets, .. } if sets.is_empty() => {
                "`internal` to its package".to_string()
            }
            Reach::Within { sets, .. } => {
                let written: Vec<String> =
                    sets.iter().map(|s| format!("`{}`", s.written)).collect();
                format!(
                    "reached only from its own file and the modules {} names",
                    written.join(" and ")
                )
            }
            Reach::Everywhere => "`pub`".to_string(),
        }
    }
}

/// The path of each module inside its package, and what each `internal(…)`
/// and `#![internal(…)]` resolved to.
#[derive(Debug, Default)]
pub struct Reaches {
    paths: LayeredMap<ModuleSource, Subpath>,
    scopes: LayeredMap<AstId, Arc<PathSet>>,
    bounds: LayeredMap<ModuleSource, Arc<PathSet>>,
    /// Each comparison of sets already made: every item's signature asks the
    /// same few again. Keyed by the sets' addresses; an entry holds the sets,
    /// so no address is reused while it is a key.
    within: Mutex<IndexMap<(Vec<usize>, usize), Within>>,
}

impl Reaches {
    /// Resolve the `internal(…)` paths and bound of each of `modules`, over
    /// what `beneath` resolved for the rest, with a diagnostic for each one
    /// that names no module in a package.
    pub fn build(
        beneath: &Self,
        modules: &[(&ModuleSource, &Module)],
        interner: &ModuleSourceInterner,
    ) -> (Self, Vec<(ModuleSource, Diagnostic)>) {
        let mut reaches = Self {
            paths: LayeredMap::over(&beneath.paths),
            scopes: LayeredMap::over(&beneath.scopes),
            bounds: LayeredMap::over(&beneath.bounds),
            within: Mutex::default(),
        };
        let mut diagnostics = Vec::new();
        for &(source, module) in modules {
            // A snapshot's entry is empty, and a program's compares equal to it.
            if source.is_entry_point() && module.items.is_empty() {
                continue;
            }
            if let Some(path) = interner.package_path(source) {
                reaches.paths.insert(source.clone(), path);
            }
        }
        // Each written reach whose paths all resolved. Whether it admits more
        // than its own file is known only once every bound is.
        let mut sound: Vec<(ModuleSource, Visibility, Span)> = Vec::new();
        for &(source, module) in modules {
            let path = reaches.paths.get(source).cloned();
            let mut report = |diagnostic| diagnostics.push((source.clone(), diagnostic));
            for (id, scope) in module.path_scopes() {
                let (set, complete) = resolve(
                    path.as_ref(),
                    scope.written(),
                    scope_paths(scope),
                    &mut report,
                );
                reaches.scopes.insert(*id, Arc::new(set));
                if complete {
                    sound.push((source.clone(), Visibility::Within(*id), scope.span));
                }
            }
            if let Some(attr) = bound_attribute(module) {
                let (set, complete) = resolve(
                    path.as_ref(),
                    bound_written(attr),
                    bound_paths(attr),
                    &mut report,
                );
                reaches.bounds.insert(source.clone(), Arc::new(set));
                if complete {
                    sound.push((source.clone(), Visibility::Internal, attr.span));
                }
                for (span, claim) in claims_beyond_bound(module) {
                    report(Diagnostic {
                        severity: Severity::Error,
                        code: Code::PrivateSymbol,
                        message: format!(
                            "a `{claim}` item claims a reach this module's `#![internal(…)]` \
                             never gives it; mark it `internal`"
                        ),
                        span: Some(DiagnosticSpan::from_span(&span, None)),
                    });
                }
            }
        }
        for (source, visibility, span) in sound {
            let own = Reach::File(source.clone());
            if reaches.lies_within(&reaches.reach(visibility, &source), &own) {
                diagnostics.push((
                    source,
                    Diagnostic {
                        severity: Severity::Warning,
                        code: Code::ReachNoFurtherThanFile,
                        message: "this reach admits no module but its own file, so the item is \
                                  private; name a module it should reach, or drop the modifier"
                            .to_string(),
                        span: Some(DiagnosticSpan::from_span(&span, None)),
                    },
                ));
            }
        }
        (reaches, diagnostics)
    }

    /// `module`'s path inside its package, if it is a file of one.
    #[must_use]
    pub fn path(&self, module: &ModuleSource) -> Option<&Subpath> {
        self.paths.get(module)
    }

    /// What the `internal(…)` keyed `id` resolved to.
    #[must_use]
    pub fn scope(&self, id: AstId) -> &PathSet {
        self.written_scope(id)
    }

    fn written_scope(&self, id: AstId) -> &Arc<PathSet> {
        self.scopes
            .get(&id)
            .expect("every `internal(…)` is resolved")
    }

    /// What `module`'s `#![internal(…)]` resolved to, if it has one.
    #[must_use]
    pub fn bound(&self, module: &ModuleSource) -> Option<&PathSet> {
        self.bounds.get(module).map(Arc::as_ref)
    }

    /// How far an item of `visibility`, declared in `declaring`, reaches.
    #[must_use]
    pub fn reach(&self, visibility: Visibility, declaring: &ModuleSource) -> Reach {
        let package = declaring.package_id();
        let declared = match visibility {
            Visibility::Private => return Reach::File(declaring.clone()),
            Visibility::Within(id) => Reach::Within {
                package: package.clone(),
                sets: vec![Arc::clone(self.written_scope(id))],
            },
            Visibility::Internal => Reach::Within {
                package: package.clone(),
                sets: Vec::new(),
            },
            Visibility::Public => Reach::Everywhere,
        };
        match self.bounds.get(declaring) {
            Some(bound) => self.meet(
                &declared,
                &Reach::Within {
                    package,
                    sets: vec![Arc::clone(bound)],
                },
            ),
            None => declared,
        }
    }

    /// The first of `fields` reaching less far than a struct `declaring`
    /// declares with `visibility`. A struct with none is open: wherever it is
    /// named, its fields are too, so building one from them bypasses nothing
    /// (spec-reflection.md § Visibility).
    pub fn first_hidden_field(
        &self,
        visibility: Visibility,
        declaring: &ModuleSource,
        fields: impl IntoIterator<Item = Visibility>,
    ) -> Option<usize> {
        let whole = self.reach(visibility, declaring);
        fields
            .into_iter()
            .position(|field| !self.lies_within(&whole, &self.reach(field, declaring)))
    }

    /// Whether code in `from` may name what `reach` reaches.
    #[must_use]
    pub fn admits(&self, reach: &Reach, from: &ModuleSource) -> bool {
        match reach {
            Reach::Nowhere => false,
            Reach::File(module) => module == from,
            Reach::Within { package, sets } => {
                from.package_id() == *package
                    && (sets.is_empty()
                        || self
                            .paths
                            .get(from)
                            .is_some_and(|path| sets.iter().all(|set| set.matches(path))))
            }
            Reach::Everywhere => true,
        }
    }

    /// Whether every module `inner` admits, `outer` admits too.
    #[must_use]
    pub fn lies_within(&self, inner: &Reach, outer: &Reach) -> bool {
        match (inner, outer) {
            (Reach::Nowhere, _) | (_, Reach::Everywhere) => true,
            (Reach::Everywhere, _) => false,
            (Reach::File(module), _) => self.admits(outer, module),
            (Reach::Within { sets, .. }, Reach::Nowhere) => {
                !sets.is_empty() && path_outside(&patterns(sets), &[]).is_none()
            }
            (Reach::Within { package, sets }, Reach::File(module)) => {
                module.package_id() == *package
                    && !sets.is_empty()
                    && self.paths.get(module).is_some_and(|path| {
                        let only = [literal(path)];
                        path_outside(&patterns(sets), &only).is_none()
                    })
            }
            (
                Reach::Within {
                    package: inner_package,
                    sets: inner_sets,
                },
                Reach::Within {
                    package: outer_package,
                    sets: outer_sets,
                },
            ) => {
                inner_package == outer_package
                    && outer_sets
                        .iter()
                        .all(|outer| self.sets_within(inner_sets, outer))
            }
        }
    }

    /// Whether every path all of `inner` admit, `outer` admits too.
    fn sets_within(&self, inner: &[Arc<PathSet>], outer: &Arc<PathSet>) -> bool {
        // The meet lies within each of its own sets.
        if inner.iter().any(|set| Arc::ptr_eq(set, outer)) {
            return true;
        }
        let key = (
            inner.iter().map(|set| Arc::as_ptr(set) as usize).collect(),
            Arc::as_ptr(outer) as usize,
        );
        self.within
            .lock()
            .unwrap()
            .entry(key)
            .or_insert_with(|| Within {
                answer: path_outside(&patterns(inner), &outer.patterns).is_none(),
                _held: (inner.to_vec(), Arc::clone(outer)),
            })
            .answer
    }

    /// The modules both reaches admit.
    #[must_use]
    pub fn meet(&self, a: &Reach, b: &Reach) -> Reach {
        match (a, b) {
            (Reach::Nowhere, _) | (_, Reach::Nowhere) => Reach::Nowhere,
            (Reach::Everywhere, other) | (other, Reach::Everywhere) => other.clone(),
            (Reach::File(module), other) | (other, Reach::File(module)) => {
                if self.admits(other, module) {
                    Reach::File(module.clone())
                } else {
                    Reach::Nowhere
                }
            }
            (
                Reach::Within {
                    package: a_package,
                    sets: a_sets,
                },
                Reach::Within {
                    package: b_package,
                    sets: b_sets,
                },
            ) => {
                if a_package != b_package {
                    return Reach::Nowhere;
                }
                let mut sets = a_sets.clone();
                for set in b_sets {
                    if !sets.iter().any(|held| Arc::ptr_eq(held, set)) {
                        sets.push(Arc::clone(set));
                    }
                }
                Reach::Within {
                    package: a_package.clone(),
                    sets,
                }
            }
        }
    }
}

/// One answer of [`Reaches::sets_within`], with the sets its key addresses.
#[derive(Debug)]
struct Within {
    answer: bool,
    _held: (Vec<Arc<PathSet>>, Arc<PathSet>),
}

fn patterns(sets: &[Arc<PathSet>]) -> Vec<&[PathPattern]> {
    sets.iter().map(|set| set.patterns.as_slice()).collect()
}

fn literal(path: &Subpath) -> PathPattern {
    PathPattern::literal(&path.names())
}

fn scope_paths(scope: &PathScope) -> Vec<(&str, Span)> {
    scope
        .paths
        .iter()
        .map(|p| (p.path.as_str(), p.span))
        .collect()
}

/// A module's `#![internal(…)]`.
#[must_use]
pub fn bound_attribute(module: &Module) -> Option<&InnerAttribute> {
    module
        .inner_attributes
        .iter()
        .find(|attr| attr.name == INTERNAL)
}

/// Every path a module's `internal(…)` lists and its `#![internal(…)]` write,
/// each where it is written.
#[must_use]
pub fn written_paths(module: &Module) -> Vec<(&str, Span)> {
    let mut paths: Vec<(&str, Span)> = module
        .path_scopes()
        .values()
        .flat_map(scope_paths)
        .collect();
    if let Some(attr) = bound_attribute(module) {
        paths.extend(bound_paths(attr));
    }
    paths
}

fn bound_written(attr: &InnerAttribute) -> String {
    let paths: Vec<String> = bound_strings(attr).map(StrLit::as_written).collect();
    format!("#![internal({})]", paths.join(", "))
}

fn bound_strings(attr: &InnerAttribute) -> impl Iterator<Item = &StrLit> {
    attr.args.iter().filter_map(|arg| {
        let AttrArg::Str(lit) = arg else {
            return None;
        };
        Some(lit)
    })
}

/// The attribute schema checks that every argument is a string, and it does
/// not record where each one lies, so each is reported at the attribute.
fn bound_paths(attr: &InnerAttribute) -> Vec<(&str, Span)> {
    bound_strings(attr)
        .map(|lit| (lit.as_str(), attr.span))
        .collect()
}

/// The set the declaring file at `declaring` and `paths` admit, each path
/// resolved against the file's directory, and whether every path resolved. A
/// path that resolves to nothing is reported and left out, so the set still
/// admits the file.
fn resolve(
    declaring: Option<&Subpath>,
    written: String,
    paths: Vec<(&str, Span)>,
    report: &mut impl FnMut(Diagnostic),
) -> (PathSet, bool) {
    let error = |span: &Span, message: String| Diagnostic {
        severity: Severity::Error,
        code: Code::InvalidReachPath,
        message,
        span: Some(DiagnosticSpan::from_span(span, None)),
    };
    let Some(declaring) = declaring else {
        if let Some((_, span)) = paths.first() {
            report(error(
                span,
                "`internal(…)` names modules by their paths in the package, and this module \
                 is no file of a package"
                    .to_string(),
            ));
        }
        let set = PathSet {
            patterns: Vec::new(),
            named: Vec::new(),
            written,
        };
        return (set, false);
    };
    let mut patterns = vec![literal(declaring)];
    let mut named = Vec::new();
    let mut complete = true;
    for (path, span) in paths {
        match resolve_path(declaring, path) {
            Ok(pattern) => {
                patterns.push(pattern);
                named.push(path.to_string());
            }
            Err(message) => {
                report(error(&span, message));
                complete = false;
            }
        }
    }
    let set = PathSet {
        patterns,
        named,
        written,
    };
    (set, complete)
}

/// `written`, relative to the module at `declaring`, as a pattern over the
/// paths of the package's modules: its leading `./` and `../` name the
/// directory it starts from, and the rest is a path pattern below it.
fn resolve_path(declaring: &Subpath, written: &str) -> Result<PathPattern, String> {
    let mut dir = declaring.names();
    dir.pop();
    let mut rest = written;
    let mut anchored = false;
    loop {
        if let Some(after) = rest.strip_prefix("./") {
            rest = after;
        } else if let Some(after) = rest.strip_prefix("../") {
            if dir.pop().is_none() {
                return Err(format!(
                    "`{written}` climbs out of the package, and names nothing in it"
                ));
            }
            rest = after;
        } else {
            break;
        }
        anchored = true;
    }
    if !anchored {
        return Err(format!(
            "`{written}` must start with `./` or `../`: a path in `internal(…)` is relative \
             to its file, as a `use` path is"
        ));
    }
    let after_any_depth = rest.split('/').skip_while(|name| *name != "**").skip(1);
    if after_any_depth.count() > NAMES_AFTER_ANY_DEPTH {
        return Err(format!(
            "`{written}` holds more than {NAMES_AFTER_ANY_DEPTH} names after its first `**`"
        ));
    }
    PathPattern::parse(rest)
        .map(|pattern| pattern.under(&dir))
        .map_err(|e| format!("`{written}`: {e}"))
}

/// Each item of a bounded module claiming more than the bound gives: `pub`,
/// `export`, or a `pub use`.
fn claims_beyond_bound(module: &Module) -> Vec<(Span, &'static str)> {
    module
        .items
        .iter()
        .filter_map(|item| {
            let (visibility, is_export) = match item {
                Item::Use(decl) => (decl.visibility, decl.is_export),
                Item::Function(d) => (d.visibility, d.is_export),
                Item::World(d) => (d.visibility, false),
                other => (
                    other.visibility()?,
                    other.type_decl().is_some_and(|head| head.is_export),
                ),
            };
            let claim = if is_export {
                "export"
            } else if visibility.is_public() {
                "pub"
            } else {
                return None;
            };
            Some((item.span(), claim))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(path: &str) -> Subpath {
        Subpath::parse(path).unwrap()
    }

    #[test]
    fn a_path_starts_from_its_file_s_directory() {
        let p = resolve_path(&sub("src/lower.wado"), "./g4/**").unwrap();
        assert!(p.matches(&sub("src/g4/a.wado")));
        assert!(!p.matches(&sub("g4/a.wado")));
        let up = resolve_path(&sub("src/emit/x.wado"), "../ir.wado").unwrap();
        assert!(up.matches(&sub("src/ir.wado")));
        let tests = resolve_path(&sub("src/ir.wado"), "../tests/**").unwrap();
        assert!(tests.matches(&sub("tests/a/b_test.wado")));
    }

    /// `a.wado`, `src/b.wado` and `src/c.wado` of one package, and the sets
    /// `a.wado` writes.
    struct Package {
        reaches: Reaches,
        a: ModuleSource,
        b: ModuleSource,
        c: ModuleSource,
    }

    impl Package {
        fn new() -> Self {
            let mut interner = ModuleSourceInterner::new();
            let [a, b, c] = ["./a.wado", "./src/b.wado", "./src/c.wado"].map(|p| interner.local(p));
            let mut reaches = Reaches::default();
            for (source, path) in [(&a, "a.wado"), (&b, "src/b.wado"), (&c, "src/c.wado")] {
                reaches.paths.insert(source.clone(), sub(path));
            }
            Self { reaches, a, b, c }
        }

        /// What `a.wado`'s `internal(paths…)` admits.
        fn within(&self, paths: &[&str]) -> Reach {
            let mut patterns = vec![literal(&sub("a.wado"))];
            patterns.extend(
                paths
                    .iter()
                    .map(|p| resolve_path(&sub("a.wado"), p).unwrap()),
            );
            Reach::Within {
                package: self.a.package_id(),
                sets: vec![Arc::new(PathSet {
                    patterns,
                    named: paths.iter().map(ToString::to_string).collect(),
                    written: format!("internal({paths:?})"),
                })],
            }
        }

        fn package(&self) -> Reach {
            Reach::Within {
                package: self.a.package_id(),
                sets: Vec::new(),
            }
        }
    }

    #[test]
    fn a_path_set_admits_its_file_and_the_modules_it_matches() {
        let p = Package::new();
        let src = p.within(&["./src/*.wado"]);
        assert!(p.reaches.admits(&src, &p.a));
        assert!(p.reaches.admits(&src, &p.b));
        let only_b = p.within(&["./src/b.wado"]);
        assert!(!p.reaches.admits(&only_b, &p.c));
        assert!(
            !p.reaches.admits(&src, &ModuleSource::rt()),
            "another package"
        );
    }

    #[test]
    fn a_reach_lies_within_another_by_the_paths_it_could_admit() {
        let p = Package::new();
        let (b, src) = (p.within(&["./src/b.wado"]), p.within(&["./src/*.wado"]));
        assert!(p.reaches.lies_within(&b, &src));
        assert!(!p.reaches.lies_within(&src, &b), "a later src/d.wado");
        assert!(p.reaches.lies_within(&src, &p.package()));
        assert!(!p.reaches.lies_within(&p.package(), &src));
        let own = Reach::File(p.a.clone());
        assert!(p.reaches.lies_within(&p.within(&[]), &own));
        assert!(!p.reaches.lies_within(&b, &own));
        assert!(!p.reaches.lies_within(&p.package(), &own));
        assert!(p.reaches.lies_within(&own, &b));
        assert!(!p.reaches.lies_within(&Reach::File(p.c.clone()), &b));
    }

    #[test]
    fn a_meet_admits_what_both_reaches_do() {
        let p = Package::new();
        let (b, c) = (p.within(&["./src/b.wado"]), p.within(&["./src/c.wado"]));
        let both = p.reaches.meet(&b, &c);
        assert!(!p.reaches.admits(&both, &p.b) && !p.reaches.admits(&both, &p.c));
        assert!(p.reaches.admits(&both, &p.a), "each set holds its own file");
        let core = Reach::Within {
            package: PackageId::Core,
            sets: Vec::new(),
        };
        assert!(matches!(p.reaches.meet(&b, &core), Reach::Nowhere));
        let Reach::Within { sets, .. } = p.reaches.meet(&b, &b) else {
            unreachable!("a reach meets itself in itself")
        };
        assert_eq!(sets.len(), 1, "a set met with itself is listed once");
        assert!(matches!(
            p.reaches.meet(&b, &Reach::File(p.c.clone())),
            Reach::Nowhere
        ));
    }

    #[test]
    fn a_path_must_be_relative_and_stay_in_the_package() {
        let refused = |declaring, written| resolve_path(&sub(declaring), written).unwrap_err();
        assert!(refused("ir.wado", "g4/**").contains("must start with"));
        assert!(refused("ir.wado", "/abs.wado").contains("must start with"));
        assert!(refused("src/ir.wado", "../../x.wado").contains("climbs out"));
        assert!(refused("ir.wado", "./a/../b.wado").contains("`..`"));
        assert!(resolve_path(&sub("ir.wado"), "./").is_err());
    }
}
