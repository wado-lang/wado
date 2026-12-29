//! Which of the files a `wado test` run found it compiles, and which of those
//! it compiles together.
//!
//! A compile for the test world judges every module of the package it loads as
//! it does its entry, so it answers for a file with no `test` block that it
//! imports.
//!
//! Test files of one package that load mostly the same modules compile as one
//! program, a [`Bundle`], so what they share compiles once.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wado_compiler::CompilerHost as _;
use wado_compiler::ast::Item;
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_compiler::module_path::try_normalize_module_path;
use wado_compiler::module_source::ModuleSourceInterner;
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute};
use wado_manifest::DevDependencies;

use crate::compiler_host::FilesystemCompilerHost;
use crate::manifest::package_root;
use crate::run_cache::RunCache;

/// What of a file decides how it compiles.
#[derive(Default)]
struct Source {
    /// Its length in bytes; `None` where it could not be read.
    len: Option<usize>,
    /// It is a `#![TODO]` module, whose own compile is expected to fail.
    is_todo: bool,
    /// It names a world, which only its own compile holds it to.
    names_its_world: bool,
    has_test: bool,
    /// It imports what a generator writes for it.
    runs_generator: bool,
    /// It holds an impl that would answer files that do not load it, were they
    /// compiled with one that does.
    has_impl_between_others: bool,
    /// What it imports from its own package.
    imports: Vec<PathBuf>,
}

impl Source {
    fn needs_own_compile(&self) -> bool {
        self.len.is_none() || self.is_todo || self.names_its_world || self.has_test
    }

    /// Whether it may compile with others.
    fn may_join(&self) -> bool {
        self.len.is_some() && self.has_test && !self.is_todo && !self.names_its_world
    }
}

/// The sources of the packages a run tests, each read once.
pub(crate) struct Sources {
    run_cache: Arc<RunCache>,
    placements: IndexMap<PathBuf, Placement>,
    /// By absolute path.
    read: IndexMap<PathBuf, Source>,
}

impl Sources {
    pub(crate) fn new(run_cache: Arc<RunCache>) -> Self {
        Self {
            run_cache,
            placements: IndexMap::default(),
            read: IndexMap::default(),
        }
    }

    fn get(&mut self, path: &Path) -> &Source {
        let path = absolute(path);
        if !self.read.contains_key(&path) {
            let source = self.parse(&path);
            self.read.insert(path.clone(), source);
        }
        &self.read[&path]
    }

    fn parse(&mut self, path: &Path) -> Source {
        let Ok(text) = Disk.read(path) else {
            return Source::default();
        };
        // Observed, so an edit before the compile's own read is caught as one.
        self.run_cache.observe(path, None, text.as_bytes());
        let module = wado_compiler::parse(&text).ast;
        let mut source = Source {
            len: Some(text.len()),
            is_todo: module.has_todo(),
            names_its_world: module.names_its_world(),
            has_test: module.items.iter().any(|i| matches!(i, Item::Test(_))),
            has_impl_between_others: module.has_impl_between_others(),
            ..Source::default()
        };
        let dir = path.parent().expect("a file has a directory");
        let run_cache = &self.run_cache;
        let placement = self
            .placements
            .entry(dir.to_path_buf())
            .or_insert_with(|| Placement::from(dir, run_cache));
        for import in module.use_decls() {
            // An import with a `with` clause names a generator's input or an
            // asset, never a module of the package.
            if let Some(attributes) = &import.attributes {
                source.runs_generator |= attributes.is_generated();
                continue;
            }
            let specifier = &*import.source.value;
            if (specifier.starts_with("./") || specifier.starts_with("../"))
                && placement.is_entry_package(specifier)
            {
                source.imports.push(absolute(&dir.join(specifier)));
            }
        }
        source
    }

    /// Every module of its package that a compile of `path` loads, `path`
    /// included.
    fn loaded_by(&mut self, path: &Path) -> IndexSet<PathBuf> {
        let mut loaded = IndexSet::default();
        let mut pending = vec![absolute(path)];
        while let Some(path) = pending.pop() {
            if !loaded.contains(&path) {
                pending.extend(self.get(&path).imports.iter().cloned());
                loaded.insert(path);
            }
        }
        loaded
    }

    fn len(&self, path: &Path) -> usize {
        self.read[path].len.unwrap_or(0)
    }
}

/// Take out of `paths`, and return, each file with no `test` block that a file
/// left in `paths` imports, directly or through others taken out. A file in
/// `named` stays.
pub(crate) fn take_imported(
    paths: &mut Vec<String>,
    named: &IndexSet<String>,
    sources: &mut Sources,
) -> Vec<String> {
    let index: IndexMap<PathBuf, usize> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| (absolute(Path::new(path)), i))
        .collect();
    let imports: Vec<Vec<usize>> = paths
        .iter()
        .map(|path| {
            let source = sources.get(Path::new(path));
            // A `#![TODO]` module's expected failure would hide an error in
            // what it imports.
            if source.is_todo {
                return Vec::new();
            }
            let found = source.imports.iter();
            found.filter_map(|path| index.get(path).copied()).collect()
        })
        .collect();

    let imported: IndexSet<usize> = imports.iter().flatten().copied().collect();
    let mut stays: Vec<bool> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            sources.get(Path::new(path)).needs_own_compile()
                || named.contains(path)
                || !imported.contains(&i)
        })
        .collect();
    let mut reached = vec![false; paths.len()];
    for i in (0..paths.len()).filter(|&i| stays[i]) {
        reach(i, &imports, &mut reached);
    }
    // What is left only imports each other, so one of them stays for the rest.
    for i in 0..paths.len() {
        if !reached[i] {
            stays[i] = true;
            reach(i, &imports, &mut reached);
        }
    }

    let mut stays = stays.into_iter();
    paths
        .extract_if(.., |_| !stays.next().expect("an answer for each path"))
        .collect()
}

/// Mark `from` and every file its compile loads.
fn reach(from: usize, imports: &[Vec<usize>], reached: &mut [bool]) {
    let mut pending = vec![from];
    while let Some(i) = pending.pop() {
        if !reached[i] {
            reached[i] = true;
            pending.extend(&imports[i]);
        }
    }
}

/// Files compiled as one program, all of one package where there are several.
pub(crate) struct Bundle {
    /// Each file, as the run names it.
    pub(crate) members: Vec<String>,
}

impl Bundle {
    pub(crate) fn alone(path: String) -> Self {
        Self {
            members: vec![path],
        }
    }

    /// Each member compiled alone.
    pub(crate) fn apart(self) -> impl Iterator<Item = Self> {
        self.members.into_iter().map(Self::alone)
    }

    /// The file the bundle goes by where one name must do.
    pub(crate) fn label(&self) -> &str {
        &self.members[0]
    }
}

/// A file that may compile with others, and the modules its compile loads.
struct Candidate {
    path: String,
    loads: IndexSet<PathBuf>,
}

/// What the files of one bundle have in common.
#[derive(PartialEq, Eq, Hash)]
struct Family {
    package_root: PathBuf,
    /// The modules with an impl that would answer a file that does not load
    /// them. Each of the family loads all of these.
    impls_between_others: BTreeSet<PathBuf>,
}

/// Split `paths` into the compiles that test them. The files of one family that
/// spend most of their source on modules another of them loads too go into at
/// most `jobs` bundles, so as many compile at once as before. The longest
/// compiles come first, so none holds up the run's end: a test file that shares
/// little, then the bundles, then a file with no `test` block.
pub(crate) fn bundle(paths: &[String], jobs: usize, sources: &mut Sources) -> Vec<Bundle> {
    let mut alone = Vec::new();
    let mut families: IndexMap<Family, Vec<Candidate>> = IndexMap::default();
    for path in paths {
        let dir = absolute(Path::new(path).parent().expect("a file has a directory"));
        match package_root(&dir, &Disk) {
            Some(package_root) if sources.get(Path::new(path)).may_join() => {
                let loads = sources.loaded_by(Path::new(path));
                let path = path.clone();
                let between_others = loads
                    .iter()
                    .filter(|module| sources.read[*module].has_impl_between_others);
                let family = Family {
                    package_root,
                    impls_between_others: between_others.cloned().collect(),
                };
                let candidates = families.entry(family).or_default();
                candidates.push(Candidate { path, loads });
            }
            _ => alone.push(Bundle::alone(path.clone())),
        }
    }
    let mut bundles = Vec::new();
    for candidates in families.into_values() {
        let (sharing, apart) = split_sharing(candidates, sources);
        alone.extend(apart.into_iter().map(|c| Bundle::alone(c.path)));
        bundles.extend(spread(sharing, jobs, sources));
    }
    let (tests, others): (Vec<Bundle>, Vec<Bundle>) = alone
        .into_iter()
        .partition(|bundle| sources.get(Path::new(bundle.label())).has_test);
    tests.into_iter().chain(bundles).chain(others).collect()
}

/// What compiling a file costs, by who else needs it.
#[derive(Default)]
struct Weight {
    /// The bytes of the modules another candidate loads too.
    shared: usize,
    /// The bytes of the rest.
    own: usize,
    /// One of the rest imports what a generator writes, whose size only running
    /// it would tell.
    generates_own: bool,
}

impl Weight {
    fn is_mostly_shared(&self) -> bool {
        self.shared > self.own && !self.generates_own
    }
}

/// Weigh what `candidate` loads against what the others counted in `loaders` do.
/// Its own file is never shared, even where another imports it: nothing else
/// exports its tests.
fn weigh(candidate: &Candidate, loaders: &IndexMap<PathBuf, usize>, sources: &Sources) -> Weight {
    let file = absolute(Path::new(&candidate.path));
    let mut weight = Weight::default();
    for module in &candidate.loads {
        if loaders[module] > 1 && *module != file {
            weight.shared += sources.len(module);
        } else {
            weight.own += sources.len(module);
            weight.generates_own |= sources.read[module].runs_generator;
        }
    }
    weight
}

/// How many of `candidates` load each module.
fn count_loaders(candidates: &[Candidate]) -> IndexMap<PathBuf, usize> {
    let mut loaders: IndexMap<PathBuf, usize> = IndexMap::default();
    for module in candidates.iter().flat_map(|c| &c.loads) {
        *loaders.entry(module.clone()).or_default() += 1;
    }
    loaders
}

/// Part the `candidates` that share most of their source with each other from
/// the rest. One left out may leave another sharing less, so it settles first.
fn split_sharing(
    mut candidates: Vec<Candidate>,
    sources: &Sources,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let mut apart = Vec::new();
    loop {
        let loaders = count_loaders(&candidates);
        let left_out: Vec<Candidate> = candidates
            .extract_if(.., |candidate| {
                !weigh(candidate, &loaders, sources).is_mostly_shared()
            })
            .collect();
        if left_out.is_empty() {
            return (candidates, apart);
        }
        apart.extend(left_out);
    }
}

/// Deal `candidates` out into at most `jobs` bundles, the longest first and
/// each to the bundle with the least source of its own so far.
fn spread(mut candidates: Vec<Candidate>, jobs: usize, sources: &Sources) -> Vec<Bundle> {
    let loaders = count_loaders(&candidates);
    let own = |candidate: &Candidate| weigh(candidate, &loaders, sources).own;
    candidates.sort_by_key(|candidate| Reverse(own(candidate)));
    let count = jobs.min(candidates.len() / 2);
    let mut dealt: Vec<(usize, Vec<Candidate>)> = (0..count).map(|_| (0, Vec::new())).collect();
    for candidate in candidates {
        let (weight, members) = dealt
            .iter_mut()
            .min_by_key(|(weight, members)| (*weight, members.len()))
            .expect("candidates to deal make a bundle");
        *weight += own(&candidate);
        members.push(candidate);
    }
    dealt
        .into_iter()
        .map(|(_, members)| Bundle {
            members: members.into_iter().map(|member| member.path).collect(),
        })
        .collect()
}

/// Where a compile entered at a file of one directory places what it imports.
struct Placement {
    host: FilesystemCompilerHost,
    interner: ModuleSourceInterner,
}

impl Placement {
    fn from(dir: &Path, run_cache: &Arc<RunCache>) -> Self {
        let host = FilesystemCompilerHost::silent(dir.to_path_buf())
            .with_dev_dependencies(DevDependencies::Imported)
            .with_shared_run_cache(Arc::clone(run_cache));
        let mut interner = ModuleSourceInterner::new();
        interner.set_dependencies(host.dependency_index());
        // Only the directory of the entry is read, whatever file stands there.
        interner.bound_packages("./entry.wado", &host);
        Self { host, interner }
    }

    /// Whether the compile judges the module at `path`, relative to the
    /// directory, as one of the entry's package.
    fn is_entry_package(&mut self, path: &str) -> bool {
        try_normalize_module_path(path)
            .is_ok_and(|path| self.interner.place(&path, &self.host).is_entry_package())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// The members of each bundle a package holding `files` splits into, by
    /// their paths in it, in order.
    fn split(files: &[(&str, &str)], jobs: usize) -> Vec<Vec<String>> {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let manifest = "[package]\nname = \"p\"\nnamespace = \"acme\"\nversion = \"0.1.0\"\n";
        fs::write(root.join("wado.toml"), manifest).unwrap();
        for (path, text) in files {
            fs::write(root.join(path), text).unwrap();
        }
        let tests: Vec<String> = files
            .iter()
            .filter(|(path, _)| path.ends_with("_test.wado"))
            .map(|(path, _)| root.join(path).display().to_string())
            .collect();
        let mut sources = Sources::new(Arc::new(RunCache::new()));
        let name = |member: &String| {
            let path = Path::new(member).strip_prefix(root).unwrap();
            path.display().to_string()
        };
        let mut split: Vec<Vec<String>> = bundle(&tests, jobs, &mut sources)
            .iter()
            .map(|bundle| bundle.members.iter().map(name).collect())
            .collect();
        for members in &mut split {
            members.sort();
        }
        split.sort();
        split
    }

    const LIB: &str = "pub fn f() -> i32 { return 1; } // a library longer than the tests of it";
    const TEST: &str = "use { f } from \"./lib.wado\"; test { f(); }";

    #[test]
    fn files_sharing_most_of_their_source_compile_together() {
        let files = [
            ("lib.wado", LIB),
            ("a_test.wado", TEST),
            ("b_test.wado", TEST),
            ("alone_test.wado", "test { assert true; }"),
        ];
        assert_eq!(
            split(&files, 4),
            [vec!["a_test.wado", "b_test.wado"], vec!["alone_test.wado"]]
        );
    }

    #[test]
    fn a_file_only_its_own_compile_answers_for_stays_alone() {
        let todo = format!("#![TODO]\n{TEST}");
        let generated =
            format!("{TEST}\nuse _ from \"./x.g4\" with {{ generator: {{ module: \"a:b\" }} }};");
        let files = [
            ("lib.wado", LIB),
            ("a_test.wado", TEST),
            ("b_test.wado", TEST),
            ("generated_test.wado", generated.as_str()),
            ("todo_test.wado", todo.as_str()),
        ];
        assert_eq!(
            split(&files, 4),
            [
                vec!["a_test.wado", "b_test.wado"],
                vec!["generated_test.wado"],
                vec!["todo_test.wado"]
            ]
        );
    }

    #[test]
    fn a_file_whose_import_alone_runs_a_generator_stays_alone() {
        let grammar = "pub use _ from \"./x.g4\" with { generator: { module: \"a:b\" } };";
        let using = |module: &str| format!("{TEST}\nuse _ from \"./{module}.wado\";");
        let [own, shared] = ["own", "shared"].map(using);
        let long_lib = LIB.repeat(9);
        let files = [
            ("lib.wado", long_lib.as_str()),
            ("own.wado", grammar),
            ("shared.wado", grammar),
            ("a_test.wado", TEST),
            ("b_test.wado", shared.as_str()),
            ("c_test.wado", shared.as_str()),
            ("own_test.wado", own.as_str()),
        ];
        assert_eq!(
            split(&files, 1),
            [
                vec!["a_test.wado", "b_test.wado", "c_test.wado"],
                vec!["own_test.wado"]
            ]
        );
    }

    #[test]
    fn files_compile_together_only_with_the_impls_each_loads() {
        let ours = "impl Name for Lib {}";
        let own = format!("{TEST} struct Mine {{}} impl Name for Mine {{}}");
        let extending = format!("{TEST} {ours}");
        let using = format!("{TEST} use _ from \"./impls.wado\";");
        let long_lib = LIB.repeat(9);
        let files = [
            ("lib.wado", long_lib.as_str()),
            ("impls.wado", ours),
            ("a_test.wado", TEST),
            ("b_test.wado", own.as_str()),
            ("c_test.wado", extending.as_str()),
            ("d_test.wado", using.as_str()),
            ("e_test.wado", using.as_str()),
        ];
        assert_eq!(
            split(&files, 1),
            [
                vec!["a_test.wado", "b_test.wado"],
                vec!["c_test.wado"],
                vec!["d_test.wado", "e_test.wado"]
            ]
        );
    }

    #[test]
    fn there_are_no_more_bundles_than_jobs() {
        let files = [
            ("lib.wado", LIB),
            ("a_test.wado", TEST),
            ("b_test.wado", TEST),
            ("c_test.wado", TEST),
            ("d_test.wado", TEST),
        ];
        assert_eq!(split(&files, 1).len(), 1);
        assert_eq!(split(&files, 8).len(), 2);
    }
}
