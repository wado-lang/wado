//! Which of the files a `wado test` run found it compiles on their own.
//!
//! A compile for the test world judges every module of the package it loads as
//! it does its entry, so it answers for a file with no `test` block that it
//! imports.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wado_compiler::CompilerHost;
use wado_compiler::ast::Item;
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_compiler::module_path::try_normalize_module_path;
use wado_compiler::module_source::ModuleSourceInterner;
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute};
use wado_manifest::DevDependencies;

use crate::compiler_host::FilesystemCompilerHost;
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
    run_cache: &Arc<RunCache>,
) -> Vec<String> {
    let mut placements = IndexMap::default();
    let sources: Vec<Source> = paths
        .iter()
        .map(|path| Source::read(Path::new(path), &mut placements, run_cache))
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
    fn read(
        path: &Path,
        placements: &mut IndexMap<PathBuf, Placement>,
        run_cache: &Arc<RunCache>,
    ) -> Self {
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
        let placement = placements
            .entry(dir.to_path_buf())
            .or_insert_with(|| Placement::from(dir, run_cache));
        for item in &module.items {
            // An import with a `with` clause names a generator's input or an
            // asset, never a module of the package.
            if let Item::Use(import) = item
                && import.attributes.is_none()
                && matches!(&*import.source.value, s if s.starts_with("./") || s.starts_with("../"))
                && placement.is_entry_package(&import.source.value)
            {
                source
                    .imports
                    .push(absolute(&dir.join(&import.source.value)));
            }
        }
        source
    }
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
