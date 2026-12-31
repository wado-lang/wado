//! Module identity and its interner. `ModuleSource` is the "where did this code
//! come from" half of `symbol-coordinate = (ModuleSource, AstId)`; rendering one
//! into a mangled symbol is `crate::name`'s job. Every string field is
//! canonicalised into an `Arc<str>` through [`ModuleSourceInterner`], so `clone`
//! / `eq` / `hash` are O(1) and well-known names need no interner at all.

use crate::ast::{AstIdSpace, Module};
use crate::compiler_host::{
    CompilerHost, DependencyIndex, DependencyManifest, ModuleDir, PackageDir,
};
use crate::hashmap;
use crate::intern::{InternedStr, StringInterner};
use crate::loader::{LoadError, strip_kiln_scheme};
use crate::module_path::{
    canonicalize_entry_point, is_package_namespace, module_parent_dir, relative_from,
};
use crate::name::{DeclaredHead, effect_namespace, packaged_module_name};
use crate::parallel::lock;
use crate::primitive::PrimitiveType;
use crate::remote::is_remote;
use crate::stdlib::{ALL_CORE_WASM_ASSETS, BINDING_MODULE_PATHS, CORE_MODULE_PATHS};
use crate::token::Span;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex};
use unicode_normalization::UnicodeNormalization;
use wado_path_pattern::{Subpath, WadoPath};

/// Sentinel `Arc<str>` for `ModuleSource::default()` placeholders.
/// Distinct identity from any real interned core name (no real module
/// has empty content).
static PLACEHOLDER_NAME: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from(""));

static CORE_PRELUDE: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("prelude"));
static CORE_BUILTIN: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("builtin"));
static CORE_RT: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("rt"));
static CORE_ALLOCATOR: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("allocator"));
/// Shared between [`ModuleSource::cli`] (core:cli) and
/// [`ModuleSource::wasi_cli`] (wasi:cli) — both literal contents are
/// `"cli"`, and the interner deduplicates by content. Keeping a single
/// canonical `Arc` ensures both constructors return values that are
/// pointer-equal to `interner.intern("cli")`.
static NAME_CLI: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("cli"));
static CORE_PRELUDE_STRING: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/string.wado"));
static CORE_PRELUDE_LIST: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/list.wado"));
static CORE_PRELUDE_ARRAY: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/array.wado"));
static CORE_PRELUDE_ASYNC: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/async.wado"));
static CORE_PRELUDE_FORMAT: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/format.wado"));
static CORE_PRELUDE_PRIMITIVE: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/primitive.wado"));
static CORE_PRELUDE_NUMERIC: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/numeric.wado"));
static CORE_PRELUDE_HALF: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("prelude/half.wado"));

// Well-known WASI interface names embedded in the compiler.
// (`wasi_cli`'s arc is `NAME_CLI` above, shared with `core:cli`.)
static WASI_CLOCKS: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("clocks"));
static WASI_FILESYSTEM: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("filesystem"));
static WASI_HTTP: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from("http"));

/// The filename of an entry the host names none for.
pub(crate) const UNNAMED_ENTRY: &str = "<stdin>";

// Synthetic entry-point filenames.
static ENTRY_FILENAME_STDIN: LazyLock<Arc<str>> = LazyLock::new(|| Arc::<str>::from(UNNAMED_ENTRY));
static ENTRY_FILENAME_UNINITIALIZED: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::<str>::from("<uninitialized>"));

/// One pool for every interner, so a module is one identity across compiles
/// and threads, and a dependency snapshot one compile built seeds the next.
static MODULE_STRINGS: LazyLock<Mutex<StringInterner>> =
    LazyLock::new(|| Mutex::new(StringInterner::with_well_known_arcs(well_known_arcs())));

fn well_known_arcs() -> Vec<Arc<str>> {
    let mut arcs: Vec<Arc<str>> = vec![
        PLACEHOLDER_NAME.clone(),
        CORE_PRELUDE.clone(),
        CORE_BUILTIN.clone(),
        CORE_RT.clone(),
        CORE_ALLOCATOR.clone(),
        NAME_CLI.clone(),
        CORE_PRELUDE_STRING.clone(),
        CORE_PRELUDE_LIST.clone(),
        CORE_PRELUDE_ARRAY.clone(),
        CORE_PRELUDE_ASYNC.clone(),
        CORE_PRELUDE_FORMAT.clone(),
        CORE_PRELUDE_PRIMITIVE.clone(),
        CORE_PRELUDE_NUMERIC.clone(),
        CORE_PRELUDE_HALF.clone(),
        WASI_CLOCKS.clone(),
        WASI_FILESYSTEM.clone(),
        WASI_HTTP.clone(),
        ENTRY_FILENAME_STDIN.clone(),
        ENTRY_FILENAME_UNINITIALIZED.clone(),
    ];
    arcs.extend(STDLIB_NAME_ARCS.iter().cloned());
    arcs
}

/// Canonical `Arc<str>` payloads for every stdlib module, derived from the
/// `crate::stdlib` module lists. Every [`ModuleSourceInterner`] adopts them, so
/// stdlib `ModuleSource` values compare pointer-equal across independently
/// constructed interners — what lets the stdlib TIR cache key by `ModuleSource`.
/// `Core` and `Binding` store the prefix-stripped path, `Wasm` the full one.
static STDLIB_NAME_ARCS: LazyLock<Vec<Arc<str>>> = LazyLock::new(|| {
    let mut arcs: Vec<Arc<str>> = Vec::new();
    for path in CORE_MODULE_PATHS {
        let name = path.trim_prefix("core:");
        arcs.push(Arc::<str>::from(name));
    }
    for path in BINDING_MODULE_PATHS {
        let (_, interface) = CmNamespace::split_specifier(path)
            .unwrap_or_else(|| panic!("bundled binding module `{path}` has no reserved namespace"));
        arcs.push(Arc::<str>::from(interface));
    }
    for (path, _bytes) in ALL_CORE_WASM_ASSETS {
        // The loader interns the full canonical path for `Wasm`
        // variants (no prefix stripping); see `ModuleLoader::handle_wasm_import`.
        arcs.push(Arc::<str>::from(*path));
    }
    arcs
});

/// What placing a module asks the host: the [`CompilerHost`] methods of the
/// same names.
pub trait PackageHost {
    fn module_dir(&self, path: &str) -> ModuleDir;
    fn package_index(&self, root: &str) -> DependencyIndex;
    fn unpackaged_index(&self) -> DependencyIndex;
}

impl<H: CompilerHost> PackageHost for H {
    fn module_dir(&self, path: &str) -> ModuleDir {
        CompilerHost::module_dir(self, path)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        CompilerHost::package_index(self, root)
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        CompilerHost::unpackaged_index(self)
    }
}

/// A [`PackageHost`] answering roots from `root`, each package unnamed, and
/// indexes from `indexes`, empty for a root it does not list.
#[cfg(test)]
pub(crate) struct TestPackages<F> {
    pub root: F,
    pub indexes: hashmap::IndexMap<String, DependencyIndex>,
}

#[cfg(test)]
impl<F: Fn(&str) -> Option<String>> PackageHost for TestPackages<F> {
    fn module_dir(&self, path: &str) -> ModuleDir {
        let package = (self.root)(path).map(|root| PackageDir {
            root,
            coordinate: None,
            dir: String::new(),
        });
        ModuleDir {
            package,
            ..ModuleDir::unpackaged(path)
        }
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        self.indexes.get(root).cloned().unwrap_or_default()
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        DependencyIndex::default()
    }
}

/// Interner for `ModuleSource` payloads. Interns into the process's
/// [`StringInterner`], which adopts every well-known
/// `LazyLock<Arc<str>>` static (`PLACEHOLDER_NAME`, `CORE_PRELUDE`, ...).
/// As a result, calls like `interner.core("prelude")`
/// return the same `Arc` as the static — and therefore the same
/// [`InternedStr`] as [`ModuleSource::prelude`].
#[derive(Debug, Clone)]
pub struct ModuleSourceInterner {
    /// The dependencies the build imports, resolved, consulted for a `use` of a dependency key, plus
    /// declared-but-unresolved entries (with reasons) for precise errors.
    /// Empty for single-file compilation.
    dependencies: DependencyIndex,
    /// Module path → its elected package root, so `pkg` is a function of the
    /// path and equal modules agree on their package.
    package_roots: hashmap::IndexMap<InternedStr, InternedStr>,
    /// Generated module URI → the package importing it, one for all its importers.
    redirect_packages: hashmap::IndexMap<InternedStr, PackageId>,
    /// The package of the entry point and the local modules inside its root.
    root_package: PackageId,
    /// The entry's package root, as the host answers it. `None` where the entry
    /// is in no package, and so shares its scope with every module in none.
    root_dir: Option<String>,
    /// Each path dependency's package root → its entry module.
    dependency_roots: hashmap::IndexMap<String, String>,
    /// Each package a root holds, by the coordinate's name and the
    /// compatibility range of its version: the coordinate as the root declares
    /// it, and the root.
    claimed_packages: hashmap::IndexMap<String, (String, String)>,
    /// The package of each path dependency that already has an identity, by
    /// lib: the entry's own package, reached back through a package it
    /// reaches, or one a path reached before any manifest declared it. Its
    /// modules keep that identity, so one file stays one module.
    placed_libs: hashmap::IndexMap<String, PackageId>,
    /// Each local module the host has placed, and its package. A module in a
    /// path dependency's root is placed in that dependency.
    local_packages: hashmap::IndexMap<InternedStr, PackageId>,
    /// Each package a placed module lies in that no manifest declares, by its
    /// root, and the index its own `wado.toml` declares.
    undeclared_packages: hashmap::IndexMap<InternedStr, DependencyIndex>,
    /// What the modules in no package resolve against where the entry is in
    /// one: what their inline sources give, indexed on the first one placed.
    unpackaged: Option<DependencyIndex>,
    /// Each dependency's entry module, by its file as the host places it.
    lib_files: hashmap::IndexMap<String, String>,
    /// Each path a local import reached a dependency's entry module by, and
    /// that entry module: one file is one module, however it is reached.
    libs_by_path: hashmap::IndexMap<InternedStr, InternedStr>,
    /// Each directory a module lies in, as the host answered it.
    dirs: hashmap::IndexMap<String, ModuleDir>,
    /// The directory a module in no package is named from, relative to the
    /// host's base: the entry's package root, or the entry's own directory.
    build_root: String,
}

impl ModuleSourceInterner {
    pub fn new() -> Self {
        Self {
            dependencies: DependencyIndex::default(),
            package_roots: hashmap::IndexMap::default(),
            redirect_packages: hashmap::IndexMap::default(),
            root_package: PackageId::Root,
            root_dir: None,
            dependency_roots: hashmap::IndexMap::default(),
            claimed_packages: hashmap::IndexMap::default(),
            placed_libs: hashmap::IndexMap::default(),
            local_packages: hashmap::IndexMap::default(),
            undeclared_packages: hashmap::IndexMap::default(),
            unpackaged: None,
            lib_files: hashmap::IndexMap::default(),
            libs_by_path: hashmap::IndexMap::default(),
            dirs: hashmap::IndexMap::default(),
            build_root: String::new(),
        }
    }

    pub fn set_dependencies(&mut self, dependencies: DependencyIndex) {
        self.dependencies = dependencies;
    }

    /// Put the entry point and its local modules in `core:*`'s package, as a
    /// stdlib test is.
    pub fn join_core_package(&mut self) {
        self.root_package = PackageId::Core;
    }

    /// The entry module of each path dependency, at any depth.
    pub fn dependency_libs(&self) -> impl Iterator<Item = &str> {
        let direct = self.dependencies.resolved.values();
        let transitive = self.dependencies.packages.keys();
        direct.chain(transitive).map(String::as_str)
    }

    /// Bound the package of the entry at `entry` and of each path dependency at
    /// the root the host answers for it. A single-file dependency has no
    /// manifest, so it claims no root: the tree around it is not its package.
    pub fn bound_packages(&mut self, entry: &str, host: &impl PackageHost) {
        let ModuleDir { package, path } = self.dir_of(entry, host);
        self.build_root = match &package {
            Some(package) => climb(&path, &package.dir),
            None => path,
        };
        if let Some(PackageDir {
            root,
            coordinate: Some(coordinate),
            ..
        }) = &package
        {
            let claimed = self.claim_package(coordinate, root);
            assert!(claimed.is_ok(), "the entry's package is claimed first");
        }
        self.root_dir = package.map(|package| package.root);
        let libs: Vec<String> = self.dependency_libs().map(str::to_string).collect();
        self.bound_dependency_roots(libs, host);
    }

    /// Claim the root of each package among `libs` that has a manifest, and
    /// each lib's file.
    fn bound_dependency_roots(&mut self, libs: Vec<String>, host: &impl PackageHost) {
        for lib in libs {
            let file = self.host_file(&lib, host);
            self.lib_files.insert(file, lib.clone());
            if self.package(&lib).manifest.is_some()
                && let Some(root) = self.root_of(&lib, host)
            {
                let interned = self.intern(&root);
                if self.root_dir.as_ref() == Some(&root) {
                    self.placed_libs
                        .insert(lib.clone(), self.root_package.clone());
                } else if self.undeclared_packages.contains_key(&interned) {
                    self.placed_libs
                        .insert(lib.clone(), PackageId::Path(interned));
                }
                self.dependency_roots.insert(root, lib);
            }
        }
    }

    /// Claim the package of `source`, a module the build reached, for the root
    /// its file lies in, or say why it cannot: another root the build reached
    /// first holds that package. A module in no package claims nothing.
    ///
    /// # Errors
    ///
    /// The reason, naming both roots.
    pub fn claim(&mut self, source: &ModuleSource, host: &impl PackageHost) -> Result<(), String> {
        let Some(file) = source.file() else {
            return Ok(());
        };
        let Some(PackageDir {
            root,
            coordinate: Some(coordinate),
            ..
        }) = self.dir_of(&file, host).package
        else {
            return Ok(());
        };
        self.claim_package(&coordinate, &root)
    }

    /// Record that the root `root` holds the package `coordinate` declares, or
    /// say why it cannot: another root holds that package already. A version in
    /// another compatibility range is another package.
    fn claim_package(&mut self, coordinate: &str, root: &str) -> Result<(), String> {
        let held = self
            .claimed_packages
            .entry(compatibility_key(coordinate))
            .or_insert_with(|| (coordinate.to_string(), root.to_string()));
        let (first, first_root) = &*held;
        if first_root == root {
            return Ok(());
        }
        Err(format!(
            "`{root}` declares `{coordinate}`, the package `{first}` in `{first_root}` \
             already is; one coordinate is one package"
        ))
    }

    /// The local module at `path`, placed in its package first if it waits on
    /// one. The host is asked for the root of a directory no placed module lies
    /// in, so once per directory, and for the index of a package no manifest
    /// declares, once per package.
    pub fn place(&mut self, path: &str, host: &impl PackageHost) -> ModuleSource {
        let interned = self.intern(path);
        if !self.local_packages.contains_key(&interned)
            && !self.libs_by_path.contains_key(&interned)
        {
            let file = self.host_file(path, host);
            if let Some(lib) = self.lib_files.get(&file).cloned() {
                let lib = self.intern(&lib);
                self.libs_by_path.insert(interned, lib);
            } else {
                let root = self.root_of(path, host);
                self.place_local(path, root, host);
            }
        }
        self.local(path)
    }

    /// The file at `path` as the host places it: one name for every path that
    /// reaches it.
    fn host_file(&mut self, path: &str, host: &impl PackageHost) -> String {
        join_dir(&self.dir_of(path, host).path, file_name(path)).into_string()
    }

    /// `source` named by where the host says its file lies, the host asked
    /// for the file's directory if no module there has been named yet.
    pub fn locate(&mut self, source: ModuleSource, host: &impl PackageHost) -> ModuleSource {
        let Some(file) = source.file() else {
            return source;
        };
        self.dir_of(&file, host);
        let name = self.name_of(&file);
        source.named(name)
    }

    /// Where the directory of the module at `path` lies, asking the host once
    /// per directory.
    fn dir_of(&mut self, path: &str, host: &impl PackageHost) -> ModuleDir {
        let dir = module_parent_dir(path);
        if let Some(answer) = self.dirs.get(dir) {
            return answer.clone();
        }
        let answer = host.module_dir(path);
        self.dirs.insert(dir.to_string(), answer.clone());
        answer
    }

    /// Where `source` lies inside its package, `/`-separated: the path a
    /// path-scoped `internal(…)` matches it by. `core:*` and `wasi:*` lie in
    /// their trees under the stdlib, and a stdlib test, which joins `core:*`,
    /// in the same one, and a module in no package lies under the directory
    /// its name is spelled from. `None` for a module that is no such file: a
    /// generated, remote or Wasm module, or one outside that directory or
    /// tree.
    pub fn package_path(&self, source: &ModuleSource) -> Option<Subpath> {
        let in_tree = |name: &str| {
            let file = match name.strip_suffix(".wado") {
                Some(_) => name.to_string(),
                None => format!("{name}.wado"),
            };
            Subpath::parse(&file).expect("a stdlib module's name lies in its tree")
        };
        let folded = |path: &str| WadoPath::parse(path).expect("the host writes paths that fold");
        match source {
            ModuleSource::Core { name } => Some(in_tree(name)),
            ModuleSource::Binding { interface, .. } => Some(in_tree(interface)),
            ModuleSource::Local { .. }
            | ModuleSource::Dependency { .. }
            | ModuleSource::EntryPoint { .. } => {
                let file = source.file()?;
                let dir = self.dirs.get(module_parent_dir(&file))?;
                let Some(package) = &dir.package else {
                    // The modules in no package share the scope a package
                    // would give them, rooted where their names are.
                    return join_dir(&dir.path, file_name(&file))
                        .subpath_of(&folded(&self.build_root));
                };
                let path = join_dir(&package.dir, file_name(&file));
                if source.package_id() != PackageId::Core {
                    return Some(
                        Subpath::try_from(path).expect("a package's directory lies in it"),
                    );
                }
                path.subpath_of(&folded(STDLIB_TEST_CORE_DIR))
            }
            ModuleSource::Redirected { .. }
            | ModuleSource::Remote { .. }
            | ModuleSource::Wasm { .. }
            | ModuleSource::Effect(_) => None,
        }
    }

    /// The root of the package the module at `path` lies in.
    fn root_of(&mut self, path: &str, host: &impl PackageHost) -> Option<String> {
        self.dir_of(path, host).package.map(|package| package.root)
    }

    /// Hold `written`, a relative path `from` names `file` by, to the package
    /// of `from`.
    ///
    /// # Errors
    /// [`LoadError::OutsidePackage`], where `file` lies in another package or
    /// in none.
    pub fn check_in_package(
        &mut self,
        from: &ModuleSource,
        written: &str,
        file: &str,
        host: &impl PackageHost,
    ) -> Result<(), LoadError> {
        if leaves_package(from, file, |path| self.root_of(path, host)) {
            return Err(LoadError::OutsidePackage {
                path: written.to_string(),
            });
        }
        Ok(())
    }

    /// The name of the module whose file is `path`: the package's coordinate
    /// and the file's path inside the package, or, for a file in a package
    /// with no `[package]` or in none, its path from [`Self::build_root`].
    /// A directory the host was never asked about is named as one in no
    /// package, from its lexical path; no compile emits such a name, since the
    /// loader asks about every module it reads.
    fn name_of(&mut self, path: &str) -> InternedStr {
        if is_bundled_specifier(path) || is_remote(path) {
            return self.intern(path);
        }
        let file = file_name(path);
        let name = match self.dirs.get(module_parent_dir(path)) {
            Some(ModuleDir {
                package:
                    Some(PackageDir {
                        coordinate: Some(coordinate),
                        dir,
                        ..
                    }),
                ..
            }) => packaged_module_name(coordinate, join_dir(dir, file).as_str()),
            Some(ModuleDir { path: dir, .. }) => {
                relative_from(&self.build_root, join_dir(dir, file).as_str())
            }
            None => relative_from(&self.build_root, path),
        };
        self.intern(&name)
    }

    /// Place the local module at `path` in the package rooted at
    /// `package_root`, or with the modules in no package where it is `None`.
    fn place_local(&mut self, path: &str, package_root: Option<String>, host: &impl PackageHost) {
        let package = if package_root == self.root_dir {
            self.root_package.clone()
        } else if let Some(root) = package_root {
            // An undeclared package can claim a root for a package it depends
            // on after modules of that root were placed: those keep it Path.
            let interned = self.intern(&root);
            let undeclared = self.undeclared_packages.contains_key(&interned);
            match self.dependency_roots.get(&root).cloned() {
                Some(lib) if !undeclared => PackageId::Dependency(self.intern(&lib)),
                _ => PackageId::Path(self.undeclared_package(&root, host)),
            }
        } else {
            if self.unpackaged.is_none() {
                let mut index = host.unpackaged_index();
                let reached = self.take_packages(&mut index);
                self.unpackaged = Some(index);
                self.bound_dependency_roots(reached, host);
            }
            PackageId::Unpackaged
        };
        let path = self.intern(path);
        self.local_packages.insert(path, package);
    }

    /// The package rooted at `root` that no manifest declares, indexed on
    /// first sight along with every package it reaches.
    fn undeclared_package(&mut self, root: &str, host: &impl PackageHost) -> InternedStr {
        let root = self.intern(root);
        if !self.undeclared_packages.contains_key(&root) {
            let mut index = host.package_index(&root);
            let reached = self.take_packages(&mut index);
            self.undeclared_packages.insert(root.clone(), index);
            self.bound_dependency_roots(reached, host);
        }
        root
    }

    /// Take each package `index` reaches into the build's, answering those the
    /// build did not hold yet.
    fn take_packages(&mut self, index: &mut DependencyIndex) -> Vec<String> {
        let mut reached = Vec::new();
        for (lib, package) in std::mem::take(&mut index.packages) {
            if !self.dependencies.packages.contains_key(&lib) {
                self.dependencies.packages.insert(lib.clone(), package);
                reached.push(lib);
            }
        }
        reached
    }

    /// A dependency's entry module: it is its own package root.
    pub fn dependency(&mut self, path: &str) -> ModuleSource {
        self.dependency_module(path, path)
    }

    /// A non-entry module of the dependency package rooted at `pkg`, elected
    /// by [`Self::elect_package_root`] so one file reached two ways stays one
    /// module in one package.
    ///
    /// A package with an identity already, in `placed_libs`, keeps it, so each
    /// module of it is a placed local one.
    pub fn dependency_module(&mut self, pkg: &str, path: &str) -> ModuleSource {
        let name = self.name_of(path);
        let path = self.intern(path);
        if let Some(package) = self.placed_libs.get(pkg).cloned() {
            self.local_packages.insert(path.clone(), package.clone());
            return ModuleSource::Local {
                path,
                name,
                package,
            };
        }
        let pkg = self.elect_package_root(&path, pkg);
        ModuleSource::Dependency { pkg, path, name }
    }

    /// Whether the local module at `path` has been placed in its package.
    #[must_use]
    pub fn is_placed(&self, path: &InternedStr) -> bool {
        self.local_packages.contains_key(path)
    }

    /// The package root for `path`. A module is reachable under more than one
    /// candidate — a sibling package importing it relatively offers its own —
    /// so the one whose tree contains it wins, never whichever came first.
    fn elect_package_root(&mut self, path: &InternedStr, candidate: &str) -> InternedStr {
        let better = match self.package_roots.get(path) {
            None => true,
            Some(current) => {
                shared_dir_len(path, candidate) > shared_dir_len(path, current.as_str())
            }
        };
        if better {
            let interned = self.intern(candidate);
            self.package_roots.insert(path.clone(), interned.clone());
            return interned;
        }
        self.package_roots[path].clone()
    }

    /// The dependencies a dependency key imported in `importer` resolves against: its
    /// own package's, and none where it lies in no package but the entry does.
    fn dependencies_of(&self, importer: &ModuleSource) -> &DependencyIndex {
        match importer.package_id() {
            PackageId::Dependency(lib) => self.package(lib.as_str()),
            PackageId::Path(root) => &self.undeclared_packages[&root],
            PackageId::Unpackaged => self
                .unpackaged
                .as_ref()
                .expect("a module in no package is placed before it imports"),
            PackageId::Root | PackageId::Core | PackageId::Binding(_) | PackageId::Remote(_) => {
                &self.dependencies
            }
        }
    }

    /// The index of the source dependency whose entry module is `lib`.
    fn package(&self, lib: &str) -> &DependencyIndex {
        self.dependencies
            .packages
            .get(lib)
            .expect("a host indexes the package of every source dependency it resolves")
    }

    /// Resolve a dependency key imported by `importer` to its entry
    /// module `ModuleSource`, if its package declares it among the dependencies
    /// the build imports and it resolved.
    pub fn resolve_dependency(
        &mut self,
        importer: &ModuleSource,
        name: &str,
    ) -> Option<ModuleSource> {
        let path = self.dependencies_of(importer).resolved.get(name)?.clone();
        Some(self.dependency(&path))
    }

    /// Resolve the file `file` of the source dependency `name`, imported by
    /// `importer` as `"<name>/<file>"`, where the dependency's
    /// `[package].exports` lists it. Compared after NFC, case exactly. `None`
    /// where `importer`'s package declares no dependency `name`.
    pub fn resolve_exported_file(
        &mut self,
        importer: &ModuleSource,
        name: &str,
        file: &str,
    ) -> Option<Result<ModuleSource, ExportRefusal>> {
        let resolved = self.exported_file(importer, name, file)?;
        Some(resolved.map(|ExportedFile { lib, path, .. }| self.dependency_module(&lib, &path)))
    }

    /// Where the file `file` of the source dependency `name` lies, as
    /// [`Self::resolve_exported_file`] finds it, for a reader of its bytes
    /// rather than of its module.
    fn exported_file(
        &self,
        importer: &ModuleSource,
        name: &str,
        file: &str,
    ) -> Option<Result<ExportedFile, ExportRefusal>> {
        let dependencies = self.dependencies_of(importer);
        let Some(lib) = dependencies.resolved.get(name).cloned() else {
            return dependencies
                .components
                .contains_key(name)
                .then_some(Err(ExportRefusal::Component));
        };
        let exports = &self.package(&lib).exports;
        let file: String = file.nfc().collect();
        let Some(path) = exports.get(&file).cloned() else {
            let lowered = file.to_lowercase();
            let spelled_alike = exports.keys().find(|e| e.to_lowercase() == lowered);
            return Some(Err(ExportRefusal::NotExported {
                spelled_alike: spelled_alike.cloned(),
            }));
        };
        Some(Ok(ExportedFile {
            lib,
            entry: file,
            path,
        }))
    }

    /// [`Self::exported_file`], or why `importer` reaches no such file.
    pub fn locate_exported_file(
        &self,
        importer: &ModuleSource,
        package: &str,
        file: &str,
    ) -> Result<ExportedFile, LoadError> {
        match self.exported_file(importer, package, file) {
            Some(Ok(exported)) => Ok(exported),
            Some(Err(refusal)) => Err(LoadError::UnexportedFile {
                package: package.to_string(),
                file: file.to_string(),
                refusal,
            }),
            None => Err(self
                .missing_dependency(importer, package)
                .expect("a package specifier carries a namespace")),
        }
    }

    /// Why `name` reaches no dependency of `importer`'s package: declared but
    /// unresolvable (say, no `[package].lib`), a dev-dependency this build
    /// does not import, its manifest invalid, or a namespaced name it does not
    /// declare. `None` for a name with no namespace, which names no dependency
    /// at all.
    #[must_use]
    pub fn missing_dependency(&self, importer: &ModuleSource, name: &str) -> Option<LoadError> {
        let index = self.dependencies_of(importer);
        if index.excluded_dev.contains(name) {
            let manifest = index
                .manifest
                .as_ref()
                .expect("an index naming dev-dependencies read its manifest");
            return Some(LoadError::ExcludedDevDependency {
                name: name.to_string(),
                manifest: manifest.path.clone(),
            });
        }
        if let Some(reason) = self.unresolved_dependency(importer, name) {
            return Some(LoadError::DependencyUnresolved {
                name: name.to_string(),
                reason: reason.to_string(),
            });
        }
        let manifest = self.dependency_manifest(importer);
        if let Some(DependencyManifest {
            path,
            error: Some(error),
        }) = manifest
        {
            return Some(LoadError::DependencyUnresolved {
                name: name.to_string(),
                reason: format!("{path} is invalid: {error}"),
            });
        }
        let (namespace, _) = name.split_once(':')?;
        is_package_namespace(namespace).then(|| LoadError::UndeclaredDependency {
            name: name.to_string(),
            manifest: manifest.map(|m| m.path.clone()),
        })
    }

    /// Resolve a coordinate imported by `importer` to a *prebuilt component*
    /// dependency's `ModuleSource` (a registry dependency fetched as a
    /// `.wasm`), imported across the CM boundary like a `with { type: "wasm" }`
    /// asset.
    pub fn resolve_component_dependency(
        &mut self,
        importer: &ModuleSource,
        name: &str,
    ) -> Option<ModuleSource> {
        let path = self.dependencies_of(importer).components.get(name)?.clone();
        Some(self.wasm(&path, WasmAssetKind::Wasm))
    }

    /// The reason a dependency `importer`'s package *declares* could not be
    /// resolved, if any.
    #[must_use]
    pub fn unresolved_dependency(&self, importer: &ModuleSource, name: &str) -> Option<&str> {
        let unresolved = &self.dependencies_of(importer).unresolved;
        unresolved.get(name).map(String::as_str)
    }

    /// The `wado.toml` `importer`'s dependencies were read from, if one governs
    /// its package.
    #[must_use]
    pub fn dependency_manifest(&self, importer: &ModuleSource) -> Option<&DependencyManifest> {
        self.dependencies_of(importer).manifest.as_ref()
    }

    pub fn intern(&mut self, s: &str) -> InternedStr {
        lock(&MODULE_STRINGS).intern(s)
    }

    pub fn core(&mut self, name: &str) -> ModuleSource {
        ModuleSource::Core {
            name: self.intern(name),
        }
    }
    pub fn binding(&mut self, namespace: CmNamespace, interface: &str) -> ModuleSource {
        ModuleSource::Binding {
            namespace,
            interface: self.intern(interface),
        }
    }
    pub fn wasi(&mut self, interface: &str) -> ModuleSource {
        self.binding(CmNamespace::Wasi, interface)
    }
    pub fn local(&mut self, path: &str) -> ModuleSource {
        let interned = self.intern(path);
        if let Some(lib) = self.libs_by_path.get(&interned) {
            let lib = lib.clone();
            return self.dependency(&lib);
        }
        let name = self.name_of(path);
        let path = interned;
        let package = match self.local_packages.get(&path) {
            Some(PackageId::Dependency(lib)) => {
                let lib = lib.clone();
                return self.dependency_module(&lib, &path);
            }
            Some(package) => package.clone(),
            None => self.root_package.clone(),
        };
        ModuleSource::Local {
            path,
            name,
            package,
        }
    }

    /// A remote package's entry module: it is its own package root.
    pub fn remote(&mut self, url: &str) -> ModuleSource {
        self.remote_module(url, url)
    }

    /// A non-entry module of the remote package rooted at `pkg`.
    /// See [`Self::dependency_module`].
    pub fn remote_module(&mut self, pkg: &str, url: &str) -> ModuleSource {
        let url = self.intern(url);
        let pkg = self.elect_package_root(&url, pkg);
        ModuleSource::Remote { pkg, url }
    }
    /// A Kiln-generated module, in the package of the first module importing it.
    pub fn redirected(&mut self, uri: &str, importer: &ModuleSource) -> ModuleSource {
        let name = self.name_of(&redirected_file(uri));
        let uri = self.intern(uri);
        let package = self
            .redirect_packages
            .entry(uri.clone())
            .or_insert_with(|| importer.package_id())
            .clone();
        ModuleSource::Redirected { uri, name, package }
    }
    pub fn wasm(&mut self, path: &str, kind: WasmAssetKind) -> ModuleSource {
        ModuleSource::Wasm {
            name: self.name_of(path),
            path: self.intern(path),
            kind,
        }
    }
    /// The entry point read from `filename`, or a synthetic one (`<stdin>`),
    /// which is named by its filename.
    pub fn entry_point(&mut self, filename: &str) -> ModuleSource {
        let name = if filename.starts_with('<') {
            self.intern(filename)
        } else {
            self.name_of(&canonicalize_entry_point(filename))
        };
        ModuleSource::EntryPoint {
            filename: self.intern(filename),
            name,
            package: self.root_package.clone(),
        }
    }
}

/// Whether the local `file`, which `from` names by a relative path, lies
/// outside the package of `from`, `root_of` answering the root of the package a
/// file lies in. A module in no package has none to leave, unless it is a
/// dependency: a single file is a package with no manifest, which another
/// package's file is outside of. A generated module names its own output by a
/// path, held to that apart.
pub(crate) fn leaves_package(
    from: &ModuleSource,
    file: &str,
    mut root_of: impl FnMut(&str) -> Option<String>,
) -> bool {
    if matches!(from, ModuleSource::Redirected { .. }) || is_remote(file) {
        return false;
    }
    match from.file().and_then(|own| root_of(&own)) {
        Some(root) => root_of(file) != Some(root),
        None => matches!(from, ModuleSource::Dependency { .. }) && root_of(file).is_some(),
    }
}

impl Default for ModuleSourceInterner {
    fn default() -> Self {
        Self::new()
    }
}

/// Format of a wasm asset imported via `use ... with { type: "..." }`.
///
/// Phase 1 supports only core wasm (no Component Model) — see
/// `docs/wep-2026-01-10-wasm-import.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmAssetKind {
    /// `.wat` text format. Parsed via `wat::parse_bytes` before further
    /// processing. Used by `lib/core/libm.wat` and by user code that
    /// writes `with { type: "wat" }`.
    Wat,
    /// Raw `.wasm` binary. Used by user code that writes
    /// `with { type: "wasm" }`.
    Wasm,
}

impl WasmAssetKind {
    /// Format string used in `with { type: "..." }` attributes.
    #[must_use]
    pub fn type_attr(&self) -> &'static str {
        match self {
            Self::Wat => "wat",
            Self::Wasm => "wasm",
        }
    }
}

/// A file a source dependency exports: the dependency's entry module, as
/// [`DependencyIndex::resolved`] names it, the `[package].exports` entry naming
/// the file, and its path relative to the host base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFile {
    pub lib: String,
    pub entry: String,
    pub path: String,
}

/// Why a `"<package>/<file>"` reference names no module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportRefusal {
    /// The package is a prebuilt component, which carries no files.
    Component,
    /// The package's `[package].exports` lists no such file, whether or not it
    /// is there. `spelled_alike` is an entry differing from it in case alone.
    NotExported { spelled_alike: Option<String> },
}

/// A CM package namespace the compiler ships bindings for. Reserved because it
/// is bundled: `wep-2026-06-17-package-module-syntax.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmNamespace {
    /// `wasi:*` — the WASI P3 bindings under `lib/wasi/`.
    Wasi,
}

impl CmNamespace {
    /// The specifier prefix, without the colon.
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Wasi => "wasi",
        }
    }

    /// The namespace a specifier prefix names, or `None` for an open one.
    #[must_use]
    pub fn from_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "wasi" => Some(Self::Wasi),
            _ => None,
        }
    }

    /// Split `"wasi:cli/stdout.wado"` into its namespace and interface path.
    #[must_use]
    pub fn split_specifier(specifier: &str) -> Option<(Self, &str)> {
        let (prefix, rest) = specifier.split_once(':')?;
        Some((Self::from_prefix(prefix)?, rest))
    }

    /// The namespace and package a CM source names: `"wasi:filesystem/types@0.3.0"`
    /// → `(Wasi, "filesystem")`. A package is unique only inside its namespace,
    /// so the two answer together. `None` outside the bundled namespaces.
    #[must_use]
    pub fn split_package(source: &str) -> Option<(Self, &str)> {
        let (namespace, rest) = Self::split_specifier(source)?;
        let package_end = rest.find(['/', '@']).unwrap_or(rest.len());
        Some((namespace, &rest[..package_end]))
    }
}

impl fmt::Display for CmNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.prefix())
    }
}

/// `true` for a specifier in a namespace the compiler bundles: `core:` or any
/// [`CmNamespace`]. Such a specifier resolves out of the embedded stdlib, never
/// off the host filesystem.
#[must_use]
pub fn is_bundled_specifier(specifier: &str) -> bool {
    specifier.starts_with("core:") || CmNamespace::split_specifier(specifier).is_some()
}

/// Structured source location of a module. String payloads are [`InternedStr`]:
/// a well-known source comes from a zero-arg constructor
/// ([`ModuleSource::prelude`]), anything else from [`ModuleSourceInterner`],
/// which canonicalises identity down to `Arc::ptr_eq`. Two `EntryPoint`s compare
/// equal regardless of `filename`.
#[derive(Debug, Clone)]
pub enum ModuleSource {
    /// Core library module (e.g., `core:prelude`, `core:cli`, `core:rt`, `core:builtin`)
    Core {
        /// Module name within core (e.g., "prelude", "cli", "rt", "builtin")
        name: InternedStr,
    },
    /// A bundled CM binding module (e.g., `wasi:cli`). Bodiless
    /// declarations that lower to component imports, unlike [`Self::Core`].
    Binding {
        /// The reserved namespace the module belongs to.
        namespace: CmNamespace,
        /// Interface path within the namespace (e.g., "cli", "cli/stdout.wado")
        interface: InternedStr,
    },
    /// A module read from a file the entry reaches by a path.
    Local {
        /// The file, folded and relative to the host's base (e.g., "./geometry.wado").
        path: InternedStr,
        /// The module's name, as [`ModuleSourceInterner`] makes it. Not part
        /// of identity, which is `path`; the two answer for each other.
        name: InternedStr,
        /// The entry's package, unless the module lies outside the entry's
        /// package root. Not part of identity.
        package: PackageId,
    },
    /// A module of a dependency package, resolved from a
    /// `use { … } from "<key>"` against the dependencies the build imports. Identity is `path`,
    /// so one file reached two ways stays one module. Distinct from
    /// [`ModuleSource::Local`] to carry the package boundary, but loaded alike.
    Dependency {
        /// The package root: the dependency's resolved `[package].lib`. Shared
        /// by every module of the package, and inherited by a relative import.
        pkg: InternedStr,
        path: InternedStr,
        /// As [`Self::Local`]'s.
        name: InternedStr,
    },
    /// Remote module loaded via HTTP/HTTPS
    Remote {
        /// The package root: the URL the package is entered through, a remote
        /// package having no manifest to name one.
        pkg: InternedStr,
        /// Full URL (e.g., "<https://example.com/lib.wado>")
        url: InternedStr,
    },
    /// Entry point module (the main file being compiled)
    EntryPoint {
        /// Filename of the entry point (e.g., `"hello.wado"`, `"<stdin>"`)
        filename: InternedStr,
        /// As [`Self::Local`]'s; not part of identity.
        name: InternedStr,
        /// [`PackageId::Root`], or [`PackageId::Core`] for a stdlib test. Not
        /// part of identity.
        package: PackageId,
    },
    /// Module loaded through a Kiln invocation redirect, created when an import
    /// matches the [`crate::kiln::InvocationIndex`] and never written by user
    /// source. The `uri` is opaque to the compiler, passed verbatim to
    /// `CompilerHost::load_source`. A URI rather than a path keeps
    /// `wado-compiler` free of `std::path`, and so `wasm32`-friendly.
    Redirected {
        /// Absolute URI (typically `kiln:/abs/path/to/file.wado`).
        uri: InternedStr,
        /// As [`Self::Local`]'s; not part of identity.
        name: InternedStr,
        /// The importing module's package. Not part of identity, which is `uri`.
        package: PackageId,
    },
    /// Wasm asset imported via
    /// `use … from "<path>" with { type: "wat"|"wasm" }`. `path` is the canonical
    /// identifier `resolve_import` computed — `core:` / `wasi:`-prefixed for a
    /// stdlib importer, else relative to the importing module. Loaded as raw
    /// bytes; the resulting
    /// Wado module exposes one extern fn per requested export.
    Wasm {
        /// Canonical path identifier, the unique module key.
        path: InternedStr,
        /// As [`Self::Local`]'s, and the namespace of the synthesized
        /// `#[canonical("wasm:<name>", "<export>")]` attributes. Not part of
        /// identity.
        name: InternedStr,
        /// `wat` or `wasm` source format.
        kind: WasmAssetKind,
    },
    /// The namespace an `E::op()` call is rendered in: the interface (or
    /// resource) it names, which has no module of its own.
    Effect(Box<DeclaredHead>),
}

/// The package a [`ModuleSource`] belongs to. Visibility enforcement keys on
/// this: `internal` items reach any module with the same `PackageId`; `pub`
/// items reach across package boundaries. `core` and each bundled CM namespace
/// are their own independent package; the entry point and the local modules
/// inside its package root form the `Root` package being compiled, unless the
/// host serves the stdlib's `core` tree ([`CompilerHost::serves_core`]), where
/// they join `Core`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PackageId {
    Core,
    Binding(CmNamespace),
    /// Entry point, the local modules inside its package root, and wasm assets
    /// bundled into the same component.
    Root,
    Dependency(InternedStr),
    Remote(InternedStr),
    /// A local module's package other than the entry's, named by the root
    /// [`CompilerHost::module_dir`] answers for it.
    Path(InternedStr),
    /// The local modules in no package, where the entry is in one. They share
    /// one scope, as they do with an entry in no package, which is `Root`.
    Unpackaged,
}

impl ModuleSource {
    #[must_use]
    pub fn package_id(&self) -> PackageId {
        match self {
            Self::Core { .. } => PackageId::Core,
            Self::Binding { namespace, .. } => PackageId::Binding(*namespace),
            Self::Local { package, .. } | Self::EntryPoint { package, .. } => package.clone(),
            Self::Wasm { .. } => PackageId::Root,
            Self::Redirected { package, .. } => package.clone(),
            Self::Dependency { pkg, .. } => PackageId::Dependency(pkg.clone()),
            Self::Remote { pkg, .. } => PackageId::Remote(pkg.clone()),
            Self::Effect(head) => head.module().package_id(),
        }
    }

    /// The reach test for `internal` visibility.
    #[must_use]
    pub fn same_package(&self, other: &Self) -> bool {
        self.package_id() == other.package_id()
    }
}

impl PartialEq for ModuleSource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Core { name: a }, Self::Core { name: b }) => a == b,
            (
                Self::Binding {
                    namespace: ns_a,
                    interface: a,
                },
                Self::Binding {
                    namespace: ns_b,
                    interface: b,
                },
            ) => ns_a == ns_b && a == b,
            (Self::Local { path: a, .. }, Self::Local { path: b, .. }) => a == b,
            (Self::Dependency { path: a, .. }, Self::Dependency { path: b, .. }) => a == b,
            (Self::Remote { url: a, .. }, Self::Remote { url: b, .. }) => a == b,
            (Self::Redirected { uri: a, .. }, Self::Redirected { uri: b, .. }) => a == b,
            (
                Self::Wasm {
                    path: a,
                    kind: kind_a,
                    ..
                },
                Self::Wasm {
                    path: b,
                    kind: kind_b,
                    ..
                },
            ) => a == b && kind_a == kind_b,
            (Self::Effect(a), Self::Effect(b)) => a == b,
            // Entry points are equal regardless of filename
            (Self::EntryPoint { .. }, Self::EntryPoint { .. }) => true,
            _ => false,
        }
    }
}

impl Eq for ModuleSource {}

impl std::hash::Hash for ModuleSource {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Use discriminant to differentiate variants
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Core { name } => name.hash(state),
            Self::Binding {
                namespace,
                interface,
            } => {
                namespace.hash(state);
                interface.hash(state);
            }
            Self::Local { path, .. } => path.hash(state),
            Self::Dependency { path, .. } => path.hash(state),
            Self::Remote { url, .. } => url.hash(state),
            Self::Redirected { uri, .. } => uri.hash(state),
            Self::Wasm { path, kind, .. } => {
                path.hash(state);
                kind.hash(state);
            }
            Self::Effect(head) => head.hash(state),
            // Entry points hash the same regardless of filename
            Self::EntryPoint { .. } => {}
        }
    }
}

impl Default for ModuleSource {
    /// Placeholder value — replaced by the link phase with the real module source.
    fn default() -> Self {
        Self::Core {
            name: InternedStr::from_arc(PLACEHOLDER_NAME.clone()),
        }
    }
}

/// Generate a zero-arg `ModuleSource` constructor that adopts a
/// well-known `LazyLock<Arc<str>>` static. Keeps the constructor body
/// regular so the only per-name input is the variant + field + static,
/// plus whatever plain fields the variant carries alongside.
macro_rules! well_known_module_sources {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis fn $fn_name:ident() = $variant:ident {
                $field:ident: $arc:ident $(, $fixed:ident: $value:expr)*
            }
        ),* $(,)?
    ) => {
        $(
            $(#[$meta])*
            #[must_use]
            $vis fn $fn_name() -> Self {
                Self::$variant {
                    $field: InternedStr::from_arc($arc.clone()),
                    $($fixed: $value,)*
                }
            }
        )*
    };
}

impl ModuleSource {
    well_known_module_sources! {
        /// `core:prelude` — the prelude module.
        pub fn prelude() = Core { name: CORE_PRELUDE },
        /// `core:prelude/string.wado` — the String type.
        pub fn string() = Core { name: CORE_PRELUDE_STRING },
        /// `core:prelude/list.wado` — the List type.
        pub fn list() = Core { name: CORE_PRELUDE_LIST },
        /// `core:prelude/array.wado` — the raw GC `Array<T>` type.
        pub fn array() = Core { name: CORE_PRELUDE_ARRAY },
        /// `core:prelude/async.wado` — `Future<T>`, `Stream<T>` and their ends.
        pub fn future_stream() = Core { name: CORE_PRELUDE_ASYNC },
        /// `core:prelude/format.wado` — format trait helpers.
        pub fn format() = Core { name: CORE_PRELUDE_FORMAT },
        /// `core:prelude/primitive.wado` — the `()`, `bool` and `char` methods.
        pub fn primitive() = Core { name: CORE_PRELUDE_PRIMITIVE },
        /// `core:prelude/numeric.wado` — the integer and float methods.
        pub fn numeric() = Core { name: CORE_PRELUDE_NUMERIC },
        /// `core:prelude/half.wado` — the `f16` and `bf16` methods.
        pub fn half() = Core { name: CORE_PRELUDE_HALF },
        /// `core:rt` — runtime support helpers (panic, assert, CM ABI glue).
        pub fn rt() = Core { name: CORE_RT },
        /// `core:allocator` — linear memory allocator (compiled into "mem" Wasm module).
        pub fn allocator() = Core { name: CORE_ALLOCATOR },
        /// `core:builtin` — builtin wasm instruction mappings.
        pub fn builtin() = Core { name: CORE_BUILTIN },
        /// `core:cli` — CLI output functions.
        pub fn cli() = Core { name: NAME_CLI },

        /// `wasi:cli` — CLI interface root.
        pub fn wasi_cli() = Binding { interface: NAME_CLI, namespace: CmNamespace::Wasi },
        /// `wasi:clocks` — clocks interface root.
        pub fn wasi_clocks() = Binding { interface: WASI_CLOCKS, namespace: CmNamespace::Wasi },
        /// `wasi:filesystem` — filesystem interface root.
        pub fn wasi_filesystem() = Binding {
            interface: WASI_FILESYSTEM, namespace: CmNamespace::Wasi
        },
        /// `wasi:http` — http interface root.
        pub fn wasi_http() = Binding { interface: WASI_HTTP, namespace: CmNamespace::Wasi },

        /// `<uninitialized>` sentinel for elaborator bootstrap.
        pub fn entry_point_uninitialized() = EntryPoint {
            filename: ENTRY_FILENAME_UNINITIALIZED,
            name: InternedStr::from_arc(ENTRY_FILENAME_UNINITIALIZED.clone()),
            package: PackageId::Root
        },
        /// `<stdin>` placeholder.
        pub fn entry_point_stdin() = EntryPoint {
            filename: ENTRY_FILENAME_STDIN,
            name: InternedStr::from_arc(ENTRY_FILENAME_STDIN.clone()),
            package: PackageId::Root
        },
    }

    /// The file a module of a file is read from, relative to the host's base:
    /// what its name is made from. `None` for a module that is no file, or
    /// that is named by the specifier it is reached through.
    #[must_use]
    pub fn file(&self) -> Option<String> {
        match self {
            Self::Local { path, .. } | Self::Dependency { path, .. } | Self::Wasm { path, .. } => {
                (!is_bundled_specifier(path) && !is_remote(path)).then(|| path.to_string())
            }
            Self::Redirected { uri, .. } => Some(redirected_file(uri)),
            Self::EntryPoint { filename, .. } if !filename.starts_with('<') => {
                Some(canonicalize_entry_point(filename))
            }
            Self::Core { .. }
            | Self::Binding { .. }
            | Self::Remote { .. }
            | Self::EntryPoint { .. }
            | Self::Effect(_) => None,
        }
    }

    /// `self` under `name`, the same module.
    #[must_use]
    pub fn named(mut self, name: InternedStr) -> Self {
        match &mut self {
            Self::Local { name: slot, .. }
            | Self::Dependency { name: slot, .. }
            | Self::Wasm { name: slot, .. }
            | Self::Redirected { name: slot, .. }
            | Self::EntryPoint { name: slot, .. } => *slot = name,
            Self::Core { .. } | Self::Binding { .. } | Self::Remote { .. } | Self::Effect(_) => {
                unreachable!("{self} is named by the specifier it is reached through")
            }
        }
        self
    }

    /// The module holding `prim`'s impls. `v128` answers `numeric.wado` even
    /// though `core:simd` writes its impls, which a lookup reaches by name.
    #[must_use]
    pub fn of_primitive(prim: PrimitiveType) -> Self {
        match prim {
            PrimitiveType::F16 | PrimitiveType::Bf16 => Self::half(),
            PrimitiveType::I8
            | PrimitiveType::I16
            | PrimitiveType::I32
            | PrimitiveType::I64
            | PrimitiveType::U8
            | PrimitiveType::U16
            | PrimitiveType::U32
            | PrimitiveType::U64
            | PrimitiveType::F32
            | PrimitiveType::F64
            | PrimitiveType::V128 => Self::numeric(),
            PrimitiveType::Bool | PrimitiveType::Char => Self::primitive(),
        }
    }

    /// Check if this is a wasm-asset module (`.wat`/`.wasm` import).
    #[must_use]
    pub fn is_wasm_asset(&self) -> bool {
        matches!(self, Self::Wasm { .. })
    }

    /// Namespace key used by `#[canonical("wasm:<name>", ...)]` attributes
    /// synthesized for this wasm asset. Returns `None` for non-wasm
    /// module sources.
    #[must_use]
    pub fn wasm_canonical_namespace(&self) -> Option<String> {
        match self {
            Self::Wasm { name, .. } => Some(format!("wasm:{name}")),
            _ => None,
        }
    }

    /// Check if this is a core module.
    #[must_use]
    pub fn is_core(&self) -> bool {
        matches!(self, Self::Core { .. })
    }

    /// Check if this is a bundled CM binding module (`wasi:*`).
    #[must_use]
    pub fn is_binding(&self) -> bool {
        matches!(self, Self::Binding { .. })
    }

    /// Whether this is Wado source that binds its CM types through `#[cm]`, as a
    /// dependency or Kiln-generated module does and the stdlib or a Wasm asset does not.
    #[must_use]
    pub fn is_program(&self) -> bool {
        !self.is_core() && !self.is_binding() && !self.is_wasm_asset()
    }

    /// Whether a later compile takes this module's parse again while its source
    /// is unchanged, as a dependency snapshot needs: a dependency or a
    /// Kiln-generated module.
    #[must_use]
    pub fn keeps_parse(&self) -> bool {
        self.kept_parse_path().is_some()
    }

    /// The path a kept parse is filed under, where [`Self::keeps_parse`].
    #[must_use]
    pub fn kept_parse_path(&self) -> Option<&InternedStr> {
        match self {
            Self::Dependency { path, .. } | Self::Redirected { uri: path, .. } => Some(path),
            Self::EntryPoint { .. }
            | Self::Local { .. }
            | Self::Remote { .. }
            | Self::Core { .. }
            | Self::Binding { .. }
            | Self::Wasm { .. }
            | Self::Effect(_) => None,
        }
    }

    /// Whether a user wrote this module: the entry point and what it
    /// transitively imports, as against the stdlib. Stdlib is the `Core` /
    /// `Wasi` / `Wasm` variants plus the bundled `.wado` files the loader
    /// registers as `Local` with a scheme-prefixed path.
    #[must_use]
    pub fn is_user_authored(&self) -> bool {
        match self {
            Self::EntryPoint { .. }
            | Self::Remote { .. }
            | Self::Dependency { .. }
            | Self::Redirected { .. } => true,
            Self::Local { path, .. } => {
                let path = path.as_str();
                !(path.starts_with("core:")
                    || path.starts_with("wasm:")
                    || CmNamespace::split_specifier(path).is_some())
            }
            _ => false,
        }
    }

    /// Whether the entry package owns this module: the entry point and the
    /// local modules it reaches inside its package root. A dependency,
    /// `core:` / `wasi:`, a remote, a Kiln-generated module and a local module
    /// of another package are all someone else's source. These are the modules
    /// a lint reports in.
    #[must_use]
    pub fn is_entry_package(&self) -> bool {
        match self {
            Self::EntryPoint { .. } => true,
            Self::Local { package, .. } => {
                !matches!(package, PackageId::Path(_) | PackageId::Unpackaged)
                    && self.is_user_authored()
            }
            _ => false,
        }
    }

    /// Check if this is a local module.
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    /// Check if this is a remote module.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    /// Check if this is the core/rt module.
    #[must_use]
    pub fn is_core_rt(&self) -> bool {
        matches!(self, Self::Core { name } if name == "rt")
    }

    /// Check if this is the core/builtin module.
    #[must_use]
    pub fn is_core_builtin(&self) -> bool {
        matches!(self, Self::Core { name } if name == "builtin")
    }

    /// Check if this is the `core:worker` module.
    #[must_use]
    pub fn is_core_worker(&self) -> bool {
        matches!(self, Self::Core { name } if name == "worker")
    }

    /// Check if this is the `core:message` module.
    #[must_use]
    pub fn is_core_message(&self) -> bool {
        matches!(self, Self::Core { name } if name == "message")
    }

    /// Whether declarations here are compiler intrinsics rather than compiled
    /// source: `core:builtin` and the bundled wasm assets.
    #[must_use]
    pub fn is_builtin(&self) -> bool {
        self.is_core_builtin() || self.is_wasm_asset()
    }

    /// Whether this is `core:prelude` or one of the modules implementing it.
    #[must_use]
    pub fn is_prelude(&self) -> bool {
        matches!(self, Self::Core { name } if name == "prelude" || name.starts_with("prelude/"))
    }

    /// Check if this is the entry point module.
    #[must_use]
    pub fn is_entry_point(&self) -> bool {
        matches!(self, Self::EntryPoint { .. })
    }

    /// Whether this is an entry whose `module` writes nothing, as a snapshot's
    /// own does. Every entry has one source, so a layer enters nothing for a
    /// blank one: the program above enters its own under the same key.
    #[must_use]
    pub fn is_blank_entry(&self, module: &Module) -> bool {
        self.is_entry_point() && module.items.is_empty() && module.inner_attributes().is_empty()
    }

    /// The namespace of an operation of `effect`.
    #[must_use]
    pub fn effect(effect: &DeclaredHead) -> Self {
        Self::Effect(Box::new(effect.clone()))
    }

    /// The interface an `E::op()` call's namespace names.
    #[must_use]
    pub fn effect_interface(&self) -> Option<&DeclaredHead> {
        match self {
            Self::Effect(head) => Some(head),
            _ => None,
        }
    }

    /// Create a module-qualified name using `//` as separator.
    ///
    /// A URL module may spell `//` itself, so only
    /// [`crate::name::unqualified_name`] reads the name back.
    ///
    /// Examples:
    /// - `ModuleSource::prelude().qualify_name("Option")` → `"core:prelude//Option"`
    /// - `interner.local("./geometry.wado").qualify_name("Point")` → `"./geometry.wado//Point"`
    /// - `interner.entry_point("main.wado").qualify_name("Foo")` → `"./main.wado//Foo"`
    #[must_use]
    pub fn qualify_name(&self, name: &str) -> String {
        format!("{self}//{name}")
    }

    /// Where the host reads the module — the counterpart to its name
    /// ([`fmt::Display`]). Read where a real path must resolve a sibling file
    /// (`#include_str`) and as the filename in diagnostics. Empty for an entry
    /// point with no real filename, such as `<stdin>`.
    #[must_use]
    pub fn source_path(&self) -> String {
        match self {
            Self::EntryPoint { filename, .. } => {
                if filename.starts_with('<') {
                    String::new() // synthetic names like <stdin>, <entry>
                } else {
                    filename.to_string()
                }
            }
            // A `#include_str` in a module resolves against this, so it must be
            // the same base-relative path the module itself was loaded from.
            Self::Local { path, .. } | Self::Dependency { path, .. } | Self::Wasm { path, .. } => {
                path.to_string()
            }
            Self::Redirected { uri, .. } => uri.to_string(),
            Self::Core { .. } | Self::Binding { .. } | Self::Remote { .. } | Self::Effect(_) => {
                self.to_string()
            }
        }
    }
}

/// The package `coordinate` (`ns:name@version`) is one version of: its name
/// and the compatibility range `^` reads from its version, which ends at the
/// first component that is not zero (`1`, `0.2`, `0.0.3`).
fn compatibility_key(coordinate: &str) -> String {
    let (name, version) = coordinate
        .split_once('@')
        .expect("a package's coordinate carries its version");
    let version =
        semver::Version::parse(version).expect("a manifest's version is validated as semver");
    match version {
        semver::Version {
            major: 0,
            minor: 0,
            patch,
            ..
        } => format!("{name}@0.0.{patch}"),
        semver::Version {
            major: 0, minor, ..
        } => format!("{name}@0.{minor}"),
        semver::Version { major, .. } => format!("{name}@{major}"),
    }
}

/// How many leading directory components `path` and `root` share. Comparing
/// whole components keeps `deps/xpkg2/` from counting as a prefix of
/// `deps/xpkg/`.
fn shared_dir_len(path: &str, root: &str) -> usize {
    let dirs = |s: &str| -> Vec<String> {
        let mut parts: Vec<String> = s.split('/').map(str::to_string).collect();
        parts.pop();
        parts
    };
    dirs(path)
        .iter()
        .zip(dirs(root).iter())
        .take_while(|(a, b)| a == b)
        .count()
}

/// The package root, from a directory `path` that lies at `dir` inside it.
fn climb(path: &str, dir: &str) -> String {
    let ups = dir.split('/').filter(|segment| !segment.is_empty()).count();
    join_dir(path, &"../".repeat(ups)).into_string()
}

/// Where the package of a stdlib test, the compiler crate's, holds the tree
/// `core:*` names its modules in.
const STDLIB_TEST_CORE_DIR: &str = "./lib/core";

/// The last segment of `path`, its counterpart to [`module_parent_dir`].
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `file` in the directory `dir`, both relative paths the host wrote.
fn join_dir(dir: &str, file: &str) -> WadoPath {
    WadoPath::parse(dir)
        .and_then(|dir| dir.join(file))
        .expect("the host writes paths that fold")
}

/// The file a Kiln redirect's `uri` names, as the host reads it: a `kiln:` URI
/// decoded to its path, any other URI as it is.
fn redirected_file(uri: &str) -> String {
    strip_kiln_scheme(uri).unwrap_or_else(|| uri.to_string())
}

/// A module's name: the one spelling of it in a symbol, a coverage plan or a
/// profile. A module of a file is named where it lies, never by the path the
/// compile reached it through, so the name is the same on any machine and
/// from any entry of one package; [`ModuleSource::source_path`] says where it
/// is read.
impl fmt::Display for ModuleSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core { name } => write!(f, "core:{name}"),
            Self::Binding {
                namespace,
                interface,
            } => write!(f, "{namespace}:{interface}"),
            Self::Remote { url, .. } => write!(f, "{url}"),
            Self::Local { name, .. }
            | Self::Dependency { name, .. }
            | Self::EntryPoint { name, .. }
            | Self::Redirected { name, .. }
            | Self::Wasm { name, .. } => write!(f, "{name}"),
            Self::Effect(head) => write!(f, "{}", effect_namespace(head.module(), head.mangled())),
        }
    }
}

/// Which module's parse minted each [`AstIdSpace`], over a loaded set: what
/// turns a span or an id back into the module whose text it indexes. A body
/// walked away from its text (a trait's default reified per impl, a callee
/// spliced into its caller) holds spans of another module than its own.
#[derive(Debug, Clone, Default)]
pub struct ParseModules(hashmap::IndexMap<AstIdSpace, ModuleSource>);

impl ParseModules {
    pub fn of<'m>(modules: impl IntoIterator<Item = (&'m ModuleSource, &'m Module)>) -> Self {
        let mut parses = Self(hashmap::IndexMap::default());
        for (source, module) in modules {
            parses.claim(module.ast_id_space(), source);
        }
        parses
    }

    /// Add another load's parses.
    pub fn extend(&mut self, other: &Self) {
        for (space, source) in &other.0 {
            self.claim(*space, source);
        }
    }

    fn claim(&mut self, space: AstIdSpace, source: &ModuleSource) {
        if let Some(claimed) = self.0.insert(space, source.clone()) {
            assert!(
                claimed == *source,
                "one `AstIdSpace` is one module, but {source} shares one with {claimed}"
            );
        }
    }

    /// The module `space` was parsed from, or `None` for a synthesized node,
    /// which no module wrote.
    pub fn module_of_space(&self, space: AstIdSpace) -> Option<&ModuleSource> {
        self.0.get(&space)
    }

    /// The module whose text `span` indexes, or `holder` for a synthesized
    /// span.
    pub fn module_of_span<'m>(&'m self, span: Span, holder: &'m ModuleSource) -> &'m ModuleSource {
        self.module_of_space(span.space).unwrap_or(holder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler_host::DependencyIndex;

    #[test]
    fn every_bundled_namespace_is_a_bundled_specifier() {
        assert!(is_bundled_specifier("core:libm.wat"));
        assert!(is_bundled_specifier("wasi:cli/stdout.wado"));
        assert!(!is_bundled_specifier("wado-lang:web/dom.wat"));
        assert!(!is_bundled_specifier("./libm.wat"));
        assert!(!is_bundled_specifier("dep:../greet/src/lib.wado"));
        assert!(!is_bundled_specifier("https://example.com/x.wasm"));
    }

    #[test]
    fn a_cm_package_comes_from_the_source_in_every_bundled_namespace() {
        assert_eq!(
            CmNamespace::split_package("wasi:filesystem/types@0.3.0"),
            Some((CmNamespace::Wasi, "filesystem"))
        );
        // `core:` is not a `CmNamespace`; the kiln lookups own those.
        assert_eq!(CmNamespace::split_package("core:kiln/types@0.1.0"), None);
        assert_eq!(CmNamespace::split_package("my:pkg/iface"), None);
    }

    #[test]
    fn a_prebuilt_component_exports_no_file() {
        let mut interner = ModuleSourceInterner::new();
        let mut index = DependencyIndex::default();
        index
            .components
            .insert("acme:geo".to_string(), "geo.wasm".to_string());
        interner.set_dependencies(index);
        let entry = interner.entry_point("main.wado");
        assert_eq!(
            interner.resolve_exported_file(&entry, "acme:geo", "src/shapes.wado"),
            Some(Err(ExportRefusal::Component)),
        );
        assert_eq!(
            interner.resolve_exported_file(&entry, "acme:other", "src/shapes.wado"),
            None,
        );
    }

    #[test]
    fn dependency_identity_is_the_resolved_path() {
        let mut interner = ModuleSourceInterner::new();
        let a = interner.dependency("../greet/src/lib.wado");
        let b = interner.dependency("../greet/src/lib.wado");
        let other = interner.dependency("../other/src/lib.wado");
        // Same resolved path = same package, regardless of the alias used to
        // reach it, so two aliases for one package unify.
        assert_eq!(a, b);
        assert_ne!(a, other);
        // Still distinct from a `Local` at the same path: the variant carries
        // the package boundary.
        let local = interner.local("../greet/src/lib.wado");
        assert_ne!(a, local);
    }

    #[test]
    fn a_generated_module_joins_its_first_importers_package() {
        let mut interner = ModuleSourceInterner::new();
        let dep = interner.dependency("../greet/src/lib.wado");
        let entry = interner.entry_point("main.wado");
        let uri = "build/kiln/greet/schema.wado";
        assert_eq!(
            interner.redirected(uri, &dep).package_id(),
            dep.package_id()
        );
        assert_eq!(
            interner.redirected(uri, &entry).package_id(),
            dep.package_id()
        );
        assert_eq!(
            interner.redirected(uri, &entry),
            interner.redirected(uri, &dep)
        );
    }

    #[test]
    fn resolve_dependency_uses_registered_path() {
        let mut interner = ModuleSourceInterner::new();
        let mut index = DependencyIndex::default();
        index
            .resolved
            .insert("lib:greet".to_string(), "../greet/src/lib.wado".to_string());
        index.unresolved.insert(
            "lib:broken".to_string(),
            "declares no [package].lib".to_string(),
        );
        let mut greet = DependencyIndex::default();
        greet
            .resolved
            .insert("lib:leaf".to_string(), "../leaf/lib.wado".to_string());
        index
            .packages
            .insert("../greet/src/lib.wado".to_string(), greet);
        interner.set_dependencies(index);
        let entry = interner.entry_point("main.wado");
        let greet = interner.dependency("../greet/src/lib.wado");
        assert_eq!(
            interner.resolve_dependency(&entry, "lib:greet"),
            Some(greet.clone())
        );
        assert_eq!(interner.resolve_dependency(&entry, "lib:missing"), None);
        // Declared-but-unresolved entries surface their reason instead.
        assert_eq!(interner.resolve_dependency(&entry, "lib:broken"), None);
        assert_eq!(
            interner.unresolved_dependency(&entry, "lib:broken"),
            Some("declares no [package].lib")
        );
        // A dependency resolves against its own `[dependencies]` alone.
        assert_eq!(
            interner.resolve_dependency(&greet, "lib:leaf"),
            Some(interner.dependency("../leaf/lib.wado"))
        );
        assert_eq!(interner.resolve_dependency(&entry, "lib:leaf"), None);
        assert_eq!(interner.resolve_dependency(&greet, "lib:greet"), None);
    }

    #[test]
    fn an_entry_is_named_apart_from_where_it_is_read() {
        let mut interner = ModuleSourceInterner::new();
        let source = interner.entry_point("/abs/pkg/src/main.wado");
        assert_eq!(source.to_string(), "./main.wado");
        assert_eq!(source.source_path(), "/abs/pkg/src/main.wado");
    }

    #[test]
    fn test_module_source_display() {
        let mut interner = ModuleSourceInterner::new();
        assert_eq!(ModuleSource::prelude().to_string(), "core:prelude");
        assert_eq!(ModuleSource::cli().to_string(), "core:cli");
        assert_eq!(interner.wasi("cli").to_string(), "wasi:cli");
        assert_eq!(
            interner.local("./geometry.wado").to_string(),
            "./geometry.wado"
        );
        assert_eq!(
            interner.entry_point("hello.wado").to_string(),
            "./hello.wado"
        );
    }

    /// The tree `app/` (the package `acme:app@0.1.0`), `dep/`
    /// (`acme:dep@0.2.0`), `fork/` (another `acme:dep@0.2.5`), `next/`
    /// (`acme:dep@0.3.0`), `bare/` (a package with no `[package]`) and
    /// `loose/` (in none), read from a host based at `base`.
    struct Tree {
        base: &'static str,
    }

    impl PackageHost for Tree {
        fn module_dir(&self, path: &str) -> ModuleDir {
            let dir = join_dir(self.base, module_parent_dir(path)).into_string();
            let packages = [
                ("app", Some("acme:app@0.1.0")),
                ("dep", Some("acme:dep@0.2.0")),
                ("fork", Some("acme:dep@0.2.5")),
                ("next", Some("acme:dep@0.3.0")),
                ("bare", None),
            ];
            let package = packages.iter().find_map(|&(root, coordinate)| {
                let inside = dir.strip_prefix("./")?.strip_prefix(root)?;
                let inside = inside
                    .strip_prefix('/')
                    .or(inside.is_empty().then_some(""))?;
                Some(PackageDir {
                    root: root.to_string(),
                    coordinate: coordinate.map(str::to_string),
                    dir: inside.to_string(),
                })
            });
            ModuleDir {
                package,
                path: relative_from(self.base, &dir),
            }
        }

        fn package_index(&self, _root: &str) -> DependencyIndex {
            DependencyIndex::default()
        }

        fn unpackaged_index(&self) -> DependencyIndex {
            DependencyIndex::default()
        }
    }

    /// An interner for an entry in `app/` whose `[dependencies]` resolve each
    /// of `deps` (a key and the entry module it names) as `Tree` lays it out.
    fn interner_with(host: &Tree, deps: &[(&str, &str)]) -> ModuleSourceInterner {
        let mut index = DependencyIndex::default();
        for &(key, lib) in deps {
            index.resolved.insert(key.to_string(), lib.to_string());
            index.packages.insert(
                lib.to_string(),
                DependencyIndex {
                    manifest: Some(DependencyManifest {
                        path: format!("{lib}/wado.toml"),
                        error: None,
                    }),
                    ..DependencyIndex::default()
                },
            );
        }
        let mut interner = ModuleSourceInterner::new();
        interner.set_dependencies(index);
        interner.bound_packages("./main.wado", host);
        interner
    }

    #[test]
    fn two_checkouts_of_one_coordinate_are_refused() {
        let host = Tree { base: "app/src" };
        let mut interner = interner_with(
            &host,
            &[
                ("acme:dep", "../../dep/src/lib.wado"),
                ("lib:fork", "../../fork/src/lib.wado"),
            ],
        );
        let entry = interner.entry_point("main.wado");
        let dep = interner.resolve_dependency(&entry, "acme:dep").unwrap();
        let fork = interner.resolve_dependency(&entry, "lib:fork").unwrap();
        assert_eq!(interner.claim(&dep, &host), Ok(()));
        assert_eq!(interner.claim(&dep, &host), Ok(()));
        assert_eq!(
            interner.claim(&fork, &host),
            Err(
                "`fork` declares `acme:dep@0.2.5`, the package `acme:dep@0.2.0` in `dep` \
                 already is; one coordinate is one package"
                    .to_string()
            )
        );
    }

    #[test]
    fn the_checkout_the_build_reaches_first_holds_the_package() {
        let host = Tree { base: "app/src" };
        let mut interner = interner_with(
            &host,
            &[
                ("acme:dep", "../../dep/src/lib.wado"),
                ("lib:fork", "../../fork/src/lib.wado"),
            ],
        );
        let entry = interner.entry_point("main.wado");
        let fork = interner.resolve_dependency(&entry, "lib:fork").unwrap();
        assert_eq!(interner.claim(&fork, &host), Ok(()));
        let dep = interner.resolve_dependency(&entry, "acme:dep").unwrap();
        assert!(interner.claim(&dep, &host).is_err());
    }

    #[test]
    fn a_checkout_reached_by_a_path_claims_its_package_too() {
        let host = Tree { base: "app/src" };
        let mut interner = interner_with(&host, &[("acme:dep", "../../dep/src/lib.wado")]);
        let entry = interner.entry_point("main.wado");
        let dep = interner.resolve_dependency(&entry, "acme:dep").unwrap();
        assert_eq!(interner.claim(&dep, &host), Ok(()));
        let fork = interner.place("../../fork/src/lib.wado", &host);
        assert!(interner.claim(&fork, &host).is_err());
    }

    #[test]
    fn two_compatibility_ranges_of_one_coordinate_are_two_packages() {
        let host = Tree { base: "app/src" };
        let mut interner = interner_with(
            &host,
            &[
                ("lib:dep2", "../../dep/src/lib.wado"),
                ("lib:dep3", "../../next/src/lib.wado"),
            ],
        );
        let entry = interner.entry_point("main.wado");
        for key in ["lib:dep2", "lib:dep3"] {
            let source = interner.resolve_dependency(&entry, key).unwrap();
            assert_eq!(interner.claim(&source, &host), Ok(()), "{key}");
        }
    }

    #[test]
    fn a_module_is_named_where_it_lies_and_read_where_it_was_reached() {
        let host = Tree { base: "app/src" };
        let mut interner = ModuleSourceInterner::new();
        interner.bound_packages("./main.wado", &host);
        let entry = interner.entry_point("/abs/app/src/main.wado");
        assert_eq!(entry.to_string(), "acme:app@0.1.0/src/main.wado");
        assert_eq!(entry.source_path(), "/abs/app/src/main.wado");

        let named = |interner: &mut ModuleSourceInterner, path: &str| {
            interner.place(path, &host).to_string()
        };
        assert_eq!(
            named(&mut interner, "../lib/u.wado"),
            "acme:app@0.1.0/lib/u.wado"
        );
        assert_eq!(
            named(&mut interner, "../../loose/x.wado"),
            "../loose/x.wado"
        );
        assert_eq!(named(&mut interner, "../../bare/b.wado"), "../bare/b.wado");

        let dep = interner.dependency("../../dep/src/lib.wado");
        let dep = interner.locate(dep, &host);
        assert_eq!(dep.to_string(), "acme:dep@0.2.0/src/lib.wado");
        assert_eq!(dep.source_path(), "../../dep/src/lib.wado");
    }

    #[test]
    fn a_program_in_no_package_names_its_modules_from_its_own_directory() {
        let host = Tree { base: "loose" };
        let mut interner = ModuleSourceInterner::new();
        interner.bound_packages("./main.wado", &host);
        assert_eq!(interner.entry_point("main.wado").to_string(), "./main.wado");
        let named = |interner: &mut ModuleSourceInterner, path: &str| {
            interner.place(path, &host).to_string()
        };
        assert_eq!(named(&mut interner, "./sub/y.wado"), "./sub/y.wado");
        assert_eq!(named(&mut interner, "../shared/z.wado"), "../shared/z.wado");
        assert_eq!(
            named(&mut interner, "../app/lib/u.wado"),
            "acme:app@0.1.0/lib/u.wado"
        );
    }

    #[test]
    fn test_module_source_helpers() {
        let mut interner = ModuleSourceInterner::new();
        let core = ModuleSource::rt();
        assert!(core.is_core());
        assert!(core.is_core_rt());
        assert!(!core.is_binding());
        assert!(!core.is_local());

        let builtin = ModuleSource::builtin();
        assert!(builtin.is_core_builtin());

        let prelude = ModuleSource::prelude();
        assert!(prelude.is_prelude());
        assert!(ModuleSource::primitive().is_prelude());

        let wasi = interner.wasi("cli");
        assert!(wasi.is_binding());
        assert!(!wasi.is_core());

        let local = interner.local("./file.wado");
        assert!(local.is_local());
        assert!(!local.is_core());
    }

    #[test]
    fn test_package_id_and_same_package() {
        let mut interner = ModuleSourceInterner::new();

        let rt = ModuleSource::rt();
        let cli = ModuleSource::cli();
        assert_eq!(rt.package_id(), PackageId::Core);
        assert!(rt.same_package(&cli), "all core:* share the core package");

        let wasi = interner.wasi("cli");
        assert_eq!(wasi.package_id(), PackageId::Binding(CmNamespace::Wasi));
        assert!(
            !rt.same_package(&wasi),
            "core and wasi are separate packages"
        );

        let entry = ModuleSource::entry_point_uninitialized();
        let local_a = interner.local("./a.wado");
        let local_b = interner.local("./b.wado");
        assert_eq!(local_a.package_id(), PackageId::Root);
        assert!(local_a.same_package(&local_b));
        assert!(local_a.same_package(&entry));
        assert!(!local_a.same_package(&rt), "root and core are separate");

        let mut stdlib_test = ModuleSourceInterner::new();
        stdlib_test.join_core_package();
        let test_entry = stdlib_test.entry_point("deflate_test.wado");
        let test_local = stdlib_test.local("./helper.wado");
        assert!(test_entry.same_package(&rt), "a stdlib test joins core");
        assert!(test_local.same_package(&test_entry));
        assert!(!test_entry.same_package(&entry));

        let dep_a = interner.dependency("dep_a/lib.wado");
        let dep_a2 = interner.dependency("dep_a/lib.wado");
        let dep_b = interner.dependency("dep_b/lib.wado");
        assert!(dep_a.same_package(&dep_a2));
        assert!(!dep_a.same_package(&dep_b));
        assert!(!dep_a.same_package(&local_a));
    }

    #[test]
    fn a_local_module_outside_the_package_root_is_another_package() {
        let root_of = |path: &str| match path.rsplit_once('/').map_or("", |(dir, _)| dir) {
            "" => Some("/app".to_string()),
            "../other" => Some("/other".to_string()),
            _ => None,
        };
        let root = TestPackages {
            root: root_of,
            indexes: hashmap::IndexMap::default(),
        };
        let asked = std::cell::Cell::new(0);
        let mut other = DependencyIndex::default();
        other
            .resolved
            .insert("lib:leaf".to_string(), "../leaf/lib.wado".to_string());
        other
            .packages
            .insert("../leaf/lib.wado".to_string(), DependencyIndex::default());
        let counting = TestPackages {
            root: |p: &str| {
                asked.set(asked.get() + 1);
                root_of(p)
            },
            indexes: [("/other".to_string(), other)].into_iter().collect(),
        };
        let mut interner = ModuleSourceInterner::new();
        interner.bound_packages("main.wado", &root);
        let a = interner.place("a.wado", &counting);
        let o = interner.place("../other/o.wado", &counting);
        let p = interner.place("../other/p.wado", &counting);
        let s = interner.place("../loose/s.wado", &counting);
        let t = interner.place("../loose/t.wado", &counting);
        assert_eq!(interner.place("a.wado", &counting), a);
        // The entry's own directory was asked when its packages were bounded;
        // `/other`'s lib's directory, when `/other` was indexed.
        assert_eq!(asked.get(), 3, "once per directory");

        // Each resolves against its own package's manifest, and one in no
        // package against none.
        assert!(interner.resolve_dependency(&o, "lib:leaf").is_some());
        assert!(interner.resolve_dependency(&s, "lib:leaf").is_none());
        assert!(interner.resolve_dependency(&a, "lib:leaf").is_none());

        let entry = interner.entry_point("main.wado");
        assert!(a.same_package(&entry));
        assert!(!o.same_package(&entry));
        assert!(o.same_package(&p));
        assert!(!s.same_package(&entry));
        assert!(s.same_package(&t));
        assert!(a.is_entry_package() && !o.is_entry_package() && !s.is_entry_package());

        let mut unpackaged = ModuleSourceInterner::new();
        unpackaged.bound_packages("../loose/main.wado", &root);
        let loose = unpackaged.place("../loose/s.wado", &root);
        let other = unpackaged.place("../other/o.wado", &root);
        let entry = unpackaged.entry_point("main.wado");
        assert!(loose.same_package(&entry) && loose.is_entry_package());
        assert!(!other.same_package(&entry));

        // A dependency whose package has a manifest claims its root; a
        // single-file one, which has none, claims nothing around it.
        let with_dep = |lib: &str, manifest: Option<DependencyManifest>| {
            let mut interner = ModuleSourceInterner::new();
            let mut index = DependencyIndex::default();
            index
                .resolved
                .insert("lib:other".to_string(), lib.to_string());
            let package = DependencyIndex {
                manifest,
                ..DependencyIndex::default()
            };
            index.packages.insert(lib.to_string(), package);
            interner.set_dependencies(index);
            interner.bound_packages("main.wado", &root);
            interner
        };
        let manifest = DependencyManifest {
            path: "/other/wado.toml".to_string(),
            error: None,
        };
        let mut packaged = with_dep("../other/lib.wado", Some(manifest));
        let o = packaged.place("../other/o.wado", &root);
        assert!(o.same_package(&packaged.dependency("../other/lib.wado")));
        assert!(matches!(o, ModuleSource::Dependency { .. }));
        let mut single = with_dep("../other/single.wado", None);
        let o = single.place("../other/o.wado", &root);
        assert!(!o.same_package(&single.dependency("../other/single.wado")));
        assert!(matches!(o, ModuleSource::Local { .. }));
    }

    #[test]
    fn a_package_keeps_the_identity_it_was_first_placed_under() {
        let manifest = |path: &str| DependencyIndex {
            manifest: Some(DependencyManifest {
                path: path.to_string(),
                error: None,
            }),
            ..DependencyIndex::default()
        };
        // `a` depends on `b`, so placing a module of `a` claims `b`'s root.
        let mut a = manifest("/a/wado.toml");
        a.resolved
            .insert("lib:b".to_string(), "../b/lib.wado".to_string());
        a.packages
            .insert("../b/lib.wado".to_string(), manifest("/b/wado.toml"));
        let host = TestPackages {
            root: |path: &str| match path.split('/').nth(1) {
                Some("." | "main.wado") => Some("/app".to_string()),
                Some(name) => Some(format!("/{name}")),
                None => None,
            },
            indexes: [
                ("/a".to_string(), a),
                ("/b".to_string(), manifest("/b/wado.toml")),
            ]
            .into_iter()
            .collect(),
        };
        let mut interner = ModuleSourceInterner::new();
        interner.bound_packages("main.wado", &host);
        let x = interner.place("../b/x.wado", &host);
        interner.place("../a/y.wado", &host);
        let z = interner.place("../b/sub/z.wado", &host);
        assert!(x.same_package(&z));
        assert!(matches!(z, ModuleSource::Local { .. }));
    }

    #[test]
    fn test_module_source_qualify_name() {
        let mut interner = ModuleSourceInterner::new();
        assert_eq!(
            ModuleSource::prelude().qualify_name("Option"),
            "core:prelude//Option"
        );
        assert_eq!(
            interner.local("./geometry.wado").qualify_name("Point"),
            "./geometry.wado//Point"
        );
        assert_eq!(
            interner.wasi("cli").qualify_name("Stdout"),
            "wasi:cli//Stdout"
        );
        assert_eq!(
            interner.entry_point("main.wado").qualify_name("Foo"),
            "./main.wado//Foo"
        );
    }

    /// Every well-known zero-arg constructor must produce a value
    /// that compares equal to the matching interner-built one. If a
    /// `LazyLock<Arc<str>>` static contains content that duplicates
    /// another well-known arc, only the first inserted is adopted by
    /// the interner — and the duplicate's pointer drifts out of
    /// canonical identity. This test guards against that regression
    /// (see e.g. `NAME_CLI` shared between `cli()` and `wasi_cli()`).
    #[test]
    fn well_known_constructors_match_interner() {
        let mut i = ModuleSourceInterner::new();
        let cases: Vec<(ModuleSource, ModuleSource)> = vec![
            (ModuleSource::prelude(), i.core("prelude")),
            (ModuleSource::builtin(), i.core("builtin")),
            (ModuleSource::rt(), i.core("rt")),
            (ModuleSource::allocator(), i.core("allocator")),
            (ModuleSource::cli(), i.core("cli")),
            (ModuleSource::string(), i.core("prelude/string.wado")),
            (ModuleSource::list(), i.core("prelude/list.wado")),
            (ModuleSource::format(), i.core("prelude/format.wado")),
            (ModuleSource::primitive(), i.core("prelude/primitive.wado")),
            (ModuleSource::numeric(), i.core("prelude/numeric.wado")),
            (ModuleSource::half(), i.core("prelude/half.wado")),
            (ModuleSource::wasi_cli(), i.wasi("cli")),
            (ModuleSource::wasi_clocks(), i.wasi("clocks")),
            (ModuleSource::wasi_filesystem(), i.wasi("filesystem")),
            (ModuleSource::wasi_http(), i.wasi("http")),
            (ModuleSource::entry_point_stdin(), i.entry_point("<stdin>")),
            (
                ModuleSource::entry_point_uninitialized(),
                i.entry_point("<uninitialized>"),
            ),
        ];
        for (lhs, rhs) in cases {
            assert_eq!(lhs, rhs, "well-known {lhs} != interner-built {rhs}");
        }
    }
}
