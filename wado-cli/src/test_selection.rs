//! Which of the files a `wado test` run found it compiles on their own.
//!
//! A compile for the test world judges every module of the package it loads as
//! it does its entry, so it answers for a file with no `test` block that it
//! imports.

use std::path::{Path, PathBuf};

use wado_compiler::ast::Item;
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute};

use crate::manifest::package_root;
use crate::run_cache::RunCache;

/// What of a file decides whether it compiles on its own.
struct Source {
    path: PathBuf,
    /// It holds a test, or names a world only its own compile holds it to, or
    /// could not be read, or is a `#![TODO]` module, whose own compile is
    /// expected to fail.
    needs_own_compile: bool,
    /// What it imports from its own package. A `#![TODO]` module's are left
    /// out: its expected failure would hide an error in one.
    imports: Vec<PathBuf>,
}

/// Take out of `paths`, and return, each file with no `test` block that a file
/// left in `paths` imports, directly or through others taken out. A file in
/// `named` stays.
pub fn take_imported(
    paths: &mut Vec<String>,
    named: &IndexSet<String>,
    run_cache: &RunCache,
) -> Vec<String> {
    let mut packages = Packages::default();
    let sources: Vec<Source> = paths
        .iter()
        .map(|path| Source::read(Path::new(path), &mut packages, run_cache))
        .collect();
    let index: IndexMap<&Path, usize> = sources
        .iter()
        .enumerate()
        .map(|(i, source)| (source.path.as_path(), i))
        .collect();
    let imports: Vec<Vec<usize>> = sources
        .iter()
        .map(|source| {
            let found = source.imports.iter().map(PathBuf::as_path);
            found.filter_map(|path| index.get(path).copied()).collect()
        })
        .collect();

    let imported: IndexSet<usize> = imports.iter().flatten().copied().collect();
    let mut stays: Vec<bool> = (0..sources.len())
        .map(|i| {
            sources[i].needs_own_compile || named.contains(&paths[i]) || !imported.contains(&i)
        })
        .collect();
    let mut reached = vec![false; sources.len()];
    for i in (0..sources.len()).filter(|&i| stays[i]) {
        reach(i, &imports, &mut reached);
    }
    // What is left only imports each other, so one of them stays for the rest.
    for i in 0..sources.len() {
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

impl Source {
    fn read(path: &Path, packages: &mut Packages, run_cache: &RunCache) -> Self {
        let mut source = Self {
            path: absolute(path),
            needs_own_compile: true,
            imports: Vec::new(),
        };
        let Ok(text) = Disk.read(path) else {
            return source;
        };
        // Observed, so an edit before the compile's own read is caught as one.
        run_cache.observe(path, None, text.as_bytes());
        let module = wado_compiler::parse(&text).ast;
        if module.has_todo() {
            return source;
        }
        source.needs_own_compile =
            module.names_its_world() || module.items.iter().any(|i| matches!(i, Item::Test(_)));
        let dir = source.path.parent().expect("a file has a directory");
        let package = packages.holding(dir);
        for item in &module.items {
            // An import with a `with` clause names a generator's input or an
            // asset, never a module of the package.
            if let Item::Use(import) = item
                && import.attributes.is_none()
                && matches!(&*import.source.value, s if s.starts_with("./") || s.starts_with("../"))
            {
                let path = absolute(&dir.join(&import.source.value));
                let imported_dir = path.parent().unwrap_or(&path);
                if packages.holding(imported_dir) == package {
                    source.imports.push(path);
                }
            }
        }
        source
    }
}

/// The root of the package each directory belongs to, looked up once.
#[derive(Default)]
struct Packages(IndexMap<PathBuf, Option<PathBuf>>);

impl Packages {
    fn holding(&mut self, dir: &Path) -> Option<PathBuf> {
        self.0
            .entry(dir.to_path_buf())
            .or_insert_with(|| package_root(dir, &Disk))
            .clone()
    }
}
