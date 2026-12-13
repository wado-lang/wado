//! The module-graph walk behind every inline `with { generator }` clause.
//! Kiln's unit is the module, not the entry, and one walk serves every host.

use std::collections::VecDeque;

use crate::ast::{ImportAttributes, Item, Module, UseDecl};
use crate::compiler_host::{Code, DependencyIndex, Diagnostic, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::kiln::inline::{
    ExportedInput, InvocationIndex, collect_inline_invocations, disagreeing, disagreement,
};
use crate::kiln::invocation::{ClausePackage, Invocation, InvocationPath};
use crate::loader::{refuses_generated, resolve_relative_file, wasm_asset_kind_from_attrs};
use crate::module_path::{
    canonicalize_entry_point, decl_file_of, resolve_import_with_invocations, resolve_module_path,
};
use crate::module_source::{
    ModuleSource, ModuleSourceInterner, PackageHost, PackageId, is_bundled_specifier,
};
use crate::name::packaged_module_name;
use crate::parse;
use crate::path::{is_absolute, is_cwd_relative, normalize, relative_path};
use crate::remote::{Integrity, is_remote, next_in_pin_order, pin_of};

/// Why the walk's `load` gave no text for a module.
pub enum Unloaded {
    /// The host reported the failed read itself.
    Reported,
    /// Why the text could not be had, for the walk to report.
    Unread(String),
}

/// Every module the walk reached, keyed by the path it was reached through.
pub struct Harvest {
    /// Module path → parsed AST, entry first.
    pub modules: IndexMap<String, Module>,
    /// Module path → the identity the loader resolves that module under, which
    /// is what an [`InvocationIndex`] key must be ([`remap_decl_files`]).
    pub identities: IndexMap<String, String>,
    /// Module path → the `wado.toml` of the package it belongs to, `None` for
    /// a module in no package. A module of the walk's own package is absent.
    pub packages: IndexMap<String, Option<String>>,
    /// Each `use` of a reached module that names a package and may write an
    /// inline source for it.
    pub package_uses: Vec<PackageUse>,
    /// Each read of a remote file a reached module makes besides a module, with
    /// the pin the loader reads it under: a Wasm asset under the first pin any
    /// `use` of it the loader reaches writes, and a remote module's include
    /// under none. One file
    /// read under two pins is two reads, since only a read with none records
    /// the lock's.
    pub remote_files: IndexSet<(String, Option<Integrity>)>,
    /// Why each module an import reaches was not walked: its text could not be
    /// had ([`Unloaded::Unread`]), or it does not parse.
    pub unread: Vec<String>,
    /// Module path → the module the loader resolves it as.
    sources: IndexMap<String, ModuleSource>,
    /// The entry's module path, which every other is spelled against.
    entry_key: String,
    interner: ModuleSourceInterner,
}

/// A `use` naming a package, which may write an inline source for it.
#[derive(Debug, Clone)]
pub struct PackageUse {
    /// The index the import resolves against.
    pub site: PackageUseSite,
    /// The module writing it, whose directory an inline `path` is relative to.
    pub module: DeclaringModule,
    pub use_decl: UseDecl,
}

/// The module a [`PackageUse`] is written in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaringModule {
    /// The entry, named as the command line names it: no spelling of another
    /// module's identity can stand for it, since the two have different bases.
    Entry,
    /// Another module, by its loader identity.
    Reached(String),
}

/// The dependency index a module's package import resolves against, which an
/// inline source the import writes joins.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PackageUseSite {
    /// The entry's package, or the entry in no package.
    Root,
    /// Another package, by the path of its `wado.toml`.
    Manifest(String),
    /// A dependency that is a single file, by its entry module as the
    /// dependency index keys it.
    Lib(String),
    /// The modules in no package that a packaged entry reaches, which share
    /// one scope.
    Unpackaged,
}

impl PackageUseSite {
    /// Where `module` resolves a package import, or `None` for a module of a
    /// package whose manifest does not parse, which its index reports.
    fn of(module: &ModuleSource, interner: &ModuleSourceInterner) -> Option<Self> {
        let manifest = || {
            interner
                .dependency_manifest(module)
                .map(|m| Self::Manifest(m.path.clone()))
        };
        match module.package_id() {
            PackageId::Root | PackageId::Core | PackageId::Binding(_) | PackageId::Remote(_) => {
                Some(Self::Root)
            }
            PackageId::Dependency(lib) => {
                Some(manifest().unwrap_or_else(|| Self::Lib(lib.to_string())))
            }
            PackageId::Path(_) => manifest(),
            PackageId::Unpackaged => Some(Self::Unpackaged),
        }
    }
}

/// Whether `use_decl` may give a dependency's source inline: it names neither a
/// path nor a bundled module, with a `with` clause or a `@version`.
fn may_name_inline_source(use_decl: &UseDecl) -> bool {
    let import = use_decl.source.as_str();
    let names_dependency =
        !is_cwd_relative(import) && !is_remote(import) && !is_bundled_specifier(import);
    names_dependency && (use_decl.attributes.is_some() || import.contains('@'))
}

impl Harvest {
    /// The inline invocations of every module reached, collected package by
    /// package: each package's clauses name their files from its root, and a
    /// clause resolves its generator through its own package's manifest.
    /// `manifest_root` is as [`collect_inline_invocations`] takes it,
    /// `manifest_dir` is where the manifest root lies, absolute, and `host`
    /// names a package by its coordinate.
    ///
    /// The walk's own package and the modules in no package share the build's
    /// root, so two of their clauses naming one `from` must agree, though each
    /// resolves its generator apart.
    pub fn collect_invocations(
        &self,
        host: &impl PackageHost,
        manifest_root: &str,
        manifest_dir: &str,
    ) -> (Vec<Invocation>, Vec<Diagnostic>) {
        let exported = |module: &str, package: &str, file: &str| {
            self.exported_file(host, module, package, file)
        };
        // Keyed by the manifest too: a clause resolves its generator through
        // it, even where it names its files from the build's root.
        let mut by_package = IndexMap::<_, Vec<_>>::default();
        for (key, module) in &self.modules {
            let manifest = self.packages.get(key);
            let (root, name) = match manifest {
                Some(Some(_)) => self.package_of(host, key, manifest_root),
                Some(None) | None => (String::new(), String::new()),
            };
            by_package
                .entry((manifest, root, name))
                .or_default()
                .push((key.as_str(), module));
        }
        let mut invocations = Vec::new();
        let mut diagnostics = Vec::new();
        for ((_, root, name), modules) in by_package {
            let package = ClausePackage {
                root: &root,
                manifest_dir,
                name: &name,
            };
            let (collected, mut reported) =
                collect_inline_invocations(modules, &exported, manifest_root, package);
            diagnostics.append(&mut reported);
            for invocation in collected {
                if let Some(other) = disagreeing(&invocations, &invocation) {
                    diagnostics.push(disagreement(other, &invocation));
                    continue;
                }
                invocations.push(invocation);
            }
        }
        (invocations, diagnostics)
    }

    /// The [`ClausePackage`] root and name of the module keyed `key`, which
    /// resolves through another package's manifest. The root is spelled from
    /// `manifest_root`: `key` with the module's path inside the package taken
    /// off its end, since the manifest the walk recorded is spelled as the host
    /// names files, not as keys are. A module the host places in no package, a
    /// remote one or one whose manifest is gone since, names its files from
    /// the build's root.
    fn package_of(
        &self,
        host: &impl PackageHost,
        key: &str,
        manifest_root: &str,
    ) -> (String, String) {
        let identity = decl_file_of(&self.sources[key]);
        let Some(package) = host.module_dir(identity).package else {
            return (String::new(), String::new());
        };
        let file = identity.rsplit('/').next().expect("split yields one part");
        let inside = if package.dir.is_empty() {
            file.to_string()
        } else {
            format!("{}/{file}", package.dir)
        };
        let root = normalize(key)
            .strip_suffix(&inside)
            .expect("a module's key ends in its path inside its package")
            .trim_end_matches('/')
            .to_string();
        let root = InvocationPath::normalize(&relative_path(manifest_root, &root)).0;
        let name = package.coordinate.unwrap_or_else(|| root.clone());
        (root, name)
    }

    /// The file `file` of the package `package` that the module keyed `module`
    /// names in a clause, with `host` naming that package's coordinate, or why
    /// the module reaches no such file. The path is spelled as a module's key
    /// is, since the host spells it as it does a dependency's modules.
    ///
    /// # Errors
    /// The loader's wording of a dependency the module does not declare, or a
    /// file the package does not export.
    fn exported_file(
        &self,
        host: &impl PackageHost,
        module: &str,
        package: &str,
        file: &str,
    ) -> Result<ExportedInput, String> {
        let exported = self
            .interner
            .locate_exported_file(&self.sources[module], package, file)
            .map_err(|e| e.to_string())?;
        let coordinate = host
            .module_dir(&exported.lib)
            .package
            .and_then(|p| p.coordinate)
            .ok_or_else(|| format!("package `{package}` has no `[package]` to name it by"))?;
        Ok(ExportedInput {
            reference: packaged_module_name(&coordinate, &exported.entry),
            path: key_of(&self.entry_key, &exported.path),
        })
    }
}

/// Walk the module graph from `entry_key` and `entry_ast`, parsing every Wado
/// source import reachable from them: a `./` / `../` path, a remote module,
/// and a module of a source dependency in `dependencies` at any depth.
///
/// A module carries two names, seeded by `entry_key` and `entry_identity`: a
/// clause path is spelled against the key, and the loader reads the module
/// under the identity. They differ because a generator's own compile is rooted
/// at its entry's directory while its invocations are rooted at its package.
/// Each import resolves as the loader resolves it, so the identity is the one
/// the loader gives the module.
///
/// `load` receives the loader identity, and the first pin an import of a remote
/// module wrote, and `host` answers about packages as
/// the loader's host does, so a relatively reached file is placed in the
/// package the loader places it in. The caller supplies the entry's tree
/// because the loader does not read the entry through a host either.
///
/// A `with { generator }` import is followed into the module `redirects`
/// says an earlier run generated for it, as the loader follows it; one with no
/// redirect yet is not walked, nor is a plain import of the same file.
///
/// A module that fails to load, or whose parse recovered from an error, is
/// skipped: a mid-edit source must not trigger codegen side effects. So is a
/// key in `settled`, which an earlier walk from the same root harvested along
/// with everything it imports.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is an independent input of the walk"
)]
pub async fn harvest_module_graph<L>(
    entry_key: &str,
    entry_identity: &str,
    entry_ast: Module,
    settled: &IndexSet<String>,
    redirects: &InvocationIndex,
    dependencies: &DependencyIndex,
    host: &impl PackageHost,
    load: L,
) -> Harvest
where
    L: AsyncFn(&str, Option<Integrity>) -> Result<String, Unloaded>,
{
    let mut modules = IndexMap::<String, Module>::default();
    let mut identities = IndexMap::<String, String>::default();
    let mut packages = IndexMap::<String, Option<String>>::default();
    let mut package_uses = Vec::new();
    let mut remote_files = IndexSet::<(String, Option<Integrity>)>::default();
    let mut unread = Vec::new();
    // Each remote asset → the first pin any `use` of it wrote.
    let mut asset_pins = IndexMap::<String, Option<Integrity>>::default();

    let mut interner = ModuleSourceInterner::new();
    interner.set_dependencies(dependencies.clone());
    interner.bound_packages(&canonicalize_entry_point(entry_identity), host);
    // The entry's identity must stay byte-identical to its `EntryPoint.filename`
    // (interned verbatim by the loader), so the redirect it keys is found at
    // resolve time — do not normalize it here.
    let entry = interner.entry_point(entry_identity);
    identities.insert(entry_key.to_string(), entry_identity.to_string());
    let mut sources = IndexMap::<String, ModuleSource>::default();

    // The first pin any import of a remote module wrote, the one the loader
    // asks the host for it with.
    let mut pins = IndexMap::<String, Integrity>::default();
    // Each generated file a generated module imports by a path, rather than
    // reaches through its clause.
    let mut imported_by_output = IndexSet::<String>::default();
    let mut queue: VecDeque<(String, ModuleSource, Option<Module>)> =
        VecDeque::from([(entry_key.to_string(), entry.clone(), Some(entry_ast))]);
    let mut unpinned = VecDeque::new();
    while let Some((key, source, ast)) = next_in_pin_order(
        &mut queue,
        &mut unpinned,
        |(_, s, _)| matches!(s, ModuleSource::Remote { url, .. } if !pins.contains_key(url.as_str())),
    ) {
        if modules.contains_key(&key) || settled.contains(&key) {
            continue;
        }
        let ast = if let Some(ast) = ast {
            ast
        } else {
            let identity = read_path(&source);
            let pin = pins.get(identity.as_str()).copied();
            let text = match load(&identity, pin).await {
                Ok(text) => text,
                Err(Unloaded::Reported) => continue,
                Err(Unloaded::Unread(reason)) => {
                    unread.push(reason);
                    continue;
                }
            };
            let Ok(parsed) = parse(&text).into_fail_fast() else {
                unread.push(format!("'{identity}' does not parse"));
                continue;
            };
            parsed.ast
        };
        // Running a clause in, or reached through, a module the loader refuses
        // would fail before that refusal is reported.
        if matches!(source, ModuleSource::Redirected { .. })
            && refuses_generated(&ast, imported_by_output.contains(&key))
        {
            continue;
        }

        let mut unrun_schemas = IndexSet::<InvocationPath>::default();
        for use_decl in generated_imports(&ast) {
            let Some(uri) = redirects.redirect(decl_file_of(&source), &use_decl.source) else {
                unrun_schemas.insert(InvocationPath::normalize(&use_decl.source));
                continue;
            };
            let child = interner.redirected(uri, &source);
            let child_key = key_of(entry_key, &read_path(&child));
            reach(
                &child,
                &child_key,
                &interner,
                &mut packages,
                &mut identities,
            );
            queue.push_back((child_key, child, None));
        }
        let site = PackageUseSite::of(&source, &interner);
        for use_decl in wado_source_imports(&ast) {
            if let Some(site) = &site
                && may_name_inline_source(use_decl)
            {
                package_uses.push(PackageUse {
                    site: site.clone(),
                    module: match source {
                        ModuleSource::EntryPoint { .. } => DeclaringModule::Entry,
                        ModuleSource::Local { .. }
                        | ModuleSource::Dependency { .. }
                        | ModuleSource::Remote { .. }
                        | ModuleSource::Redirected { .. }
                        | ModuleSource::Core { .. }
                        | ModuleSource::Binding { .. }
                        | ModuleSource::Wasm { .. }
                        | ModuleSource::Effect(_) => {
                            DeclaringModule::Reached(decl_file_of(&source).to_string())
                        }
                    },
                    use_decl: use_decl.clone(),
                });
            }
            let import = use_decl.source.as_str();
            // The output of a clause that has yet to run, which no walk reads.
            if unrun_schemas.contains(&InvocationPath::normalize(import)) {
                continue;
            }
            let child = resolve_import_with_invocations(
                &mut interner,
                &source,
                import,
                Some(&entry),
                redirects,
            );
            let (child, child_key) = match child {
                // A remote module is keyed by its URL, which is also how a
                // clause path relative to it is spelled.
                ModuleSource::Remote { ref url, .. } => {
                    let url = url.to_string();
                    if let Some(pin) = written_pin(use_decl) {
                        pins.entry(url.clone()).or_insert(pin);
                    }
                    (child, url)
                }
                ModuleSource::Local { path, .. } if is_cwd_relative(import) => {
                    let path = path.to_string();
                    let placed = interner.place(&path, host);
                    (placed, resolve_module_path(&key, import))
                }
                ModuleSource::Dependency { ref path, .. } => {
                    let child_key = key_of(entry_key, path);
                    (child, child_key)
                }
                // Another file of a generated module's output.
                ModuleSource::Redirected { .. } => {
                    let child_key = key_of(entry_key, &read_path(&child));
                    if ast.generated_meta("by").is_some() {
                        imported_by_output.insert(child_key.clone());
                    }
                    (child, child_key)
                }
                // A dependency of a package a path reached first.
                ModuleSource::Local { ref path, .. } if interner.is_placed(path) => {
                    let child_key = key_of(entry_key, path);
                    (child, child_key)
                }
                // A back-reference to the entry folds onto it; anything else
                // is not Wado source this walk reads.
                _ => continue,
            };
            reach(
                &child,
                &child_key,
                &interner,
                &mut packages,
                &mut identities,
            );
            queue.push_back((child_key, child, None));
        }
        for (url, read) in remote_files_of(&source, &ast) {
            match read {
                RemoteRead::Asset(pin) => {
                    let shared = asset_pins.entry(url).or_insert(pin);
                    if shared.is_none() {
                        *shared = pin;
                    }
                }
                RemoteRead::Include => {
                    remote_files.insert((url, None));
                }
            }
        }
        sources.insert(key.clone(), source);
        modules.insert(key, ast);
    }

    remote_files.extend(asset_pins);
    Harvest {
        modules,
        identities,
        packages,
        package_uses,
        remote_files,
        unread,
        sources,
        entry_key: entry_key.to_string(),
        interner,
    }
}

/// Record `child`, keyed `child_key`, as reached: under the identity the loader
/// gives it, and in the package a relative path into another package's tree
/// places it.
fn reach(
    child: &ModuleSource,
    child_key: &str,
    interner: &ModuleSourceInterner,
    packages: &mut IndexMap<String, Option<String>>,
    identities: &mut IndexMap<String, String>,
) {
    // A generated module is the consumer's: its output lies in the consumer's
    // tree, and its clauses name generators the consumer declares.
    if !child.is_entry_package() && !matches!(child, ModuleSource::Redirected { .. }) {
        let manifest = interner.dependency_manifest(child);
        packages.insert(child_key.to_string(), manifest.map(|m| m.path.clone()));
    }
    identities.insert(child_key.to_string(), decl_file_of(child).to_string());
}

/// How a module reads a remote file besides a module.
enum RemoteRead {
    /// A Wasm asset, with the pin its `use` writes. The loader reads every
    /// `use` of one asset under the first pin any of them writes.
    Asset(Option<Integrity>),
    /// An include, which only a remote module's names remotely, and which
    /// only the lock pins.
    Include,
}

/// The remote files `module`, reached as `source`, reads besides a module, as
/// the loader resolves them.
fn remote_files_of(source: &ModuleSource, module: &Module) -> Vec<(String, RemoteRead)> {
    let assets = module.items.iter().filter_map(|item| {
        let Item::Use(use_decl) = item else {
            return None;
        };
        wasm_asset_kind_from_attrs(use_decl.attributes.as_ref()).map(|_| {
            (
                use_decl.source.as_str(),
                RemoteRead::Asset(written_pin(use_decl)),
            )
        })
    });
    let includes = module
        .include_paths()
        .keys()
        .map(|path| (path.as_str(), RemoteRead::Include));
    assets
        .chain(includes)
        .filter_map(|(path, read)| {
            // A path the loader refuses is its to report.
            let url = resolve_relative_file(source, path, "").ok()?;
            is_remote(&url).then_some((url, read))
        })
        .collect()
}

/// The key of the module the loader names `identity`, a path relative to the
/// entry's directory: the same path, spelled from the walk's root. An absolute
/// identity, a package on another drive, has no such spelling and is its own key.
fn key_of(entry_key: &str, identity: &str) -> String {
    if is_absolute(identity) {
        normalize(identity)
    } else if is_cwd_relative(identity) {
        resolve_module_path(entry_key, identity)
    } else {
        resolve_module_path(entry_key, &format!("./{identity}"))
    }
}

/// The imports of `module` that are Wado source: those with neither `generator`
/// nor `type`, whatever the extension.
fn wado_source_imports(module: &Module) -> impl Iterator<Item = &UseDecl> {
    module.items.iter().filter_map(|item| {
        let Item::Use(use_decl) = item else {
            return None;
        };
        let is_source = use_decl
            .attributes
            .as_ref()
            .is_none_or(ImportAttributes::reads_as_source);
        is_source.then_some(use_decl)
    })
}

/// What `load` reads `source` under: its loader identity, but for a generated
/// module, named by its redirect's URI, the file that URI names.
fn read_path(source: &ModuleSource) -> String {
    match source {
        ModuleSource::Redirected { .. } => source.file().expect("a redirect names a file"),
        ModuleSource::Core { .. }
        | ModuleSource::Binding { .. }
        | ModuleSource::Local { .. }
        | ModuleSource::Dependency { .. }
        | ModuleSource::Remote { .. }
        | ModuleSource::EntryPoint { .. }
        | ModuleSource::Wasm { .. }
        | ModuleSource::Effect(_) => decl_file_of(source).to_string(),
    }
}

/// The imports of `module` that name a generator.
fn generated_imports(module: &Module) -> impl Iterator<Item = &UseDecl> {
    module.items.iter().filter_map(|item| {
        let Item::Use(use_decl) = item else {
            return None;
        };
        use_decl
            .attributes
            .as_ref()
            .is_some_and(ImportAttributes::is_generated)
            .then_some(use_decl)
    })
}

/// The pin `use_decl` writes, where it writes a well-formed one; the loader
/// reports any other.
fn written_pin(use_decl: &UseDecl) -> Option<Integrity> {
    pin_of(&use_decl.attributes.as_ref()?.integrity()?.value).ok()
}

/// Rewrite `index`'s `decl_file` keys from harvest keys to loader identities,
/// which is what the loader asks under. Keys absent from `identities` pass
/// through.
///
/// Two keys landing on one `(identity, from)` with different targets is
/// reported rather than resolved last-write-wins; an identical target is a
/// harmless duplicate. Canonical identities make the conflict unreachable, so
/// this guards against a future identity-scheme regression.
#[must_use]
pub fn remap_decl_files(
    index: &mut InvocationIndex,
    identities: &IndexMap<String, String>,
) -> Vec<Diagnostic> {
    let rewritten: Vec<(String, String, String)> = index
        .entries()
        .map(|(decl, from, uri)| {
            let decl = identities.get(decl).map_or(decl, String::as_str);
            (decl.to_string(), from.to_string(), uri.to_string())
        })
        .collect();

    let mut diagnostics = Vec::new();
    let mut fresh = InvocationIndex::new();
    for (decl, from, uri) in rewritten {
        // `redirect` normalizes `from` identically to `insert`, so this sees
        // the key `insert` would write.
        if let Some(existing) = fresh.redirect(&decl, &from)
            && existing != uri
        {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code::KilnRedirectConflict,
                message: format!(
                    "kiln: two generator invocations for `use ... from {from:?}` in `{decl}` \
                     redirect to different generated modules (`{existing}` and `{uri}`); \
                     a module cannot resolve one import to two generated entries",
                ),
                span: None,
            });
            continue;
        }
        fresh.insert(&decl, &from, &uri);
    }
    *index = fresh;
    diagnostics
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;
    use crate::compiler_host::DependencyManifest;
    use crate::module_source::TestPackages;

    fn ast_of(source: &str) -> Module {
        parse(source).ast
    }

    #[test]
    fn a_key_is_spelled_from_the_entry_unless_it_is_absolute() {
        for (identity, expected) in [
            ("../dep/lib.wado", "dep/lib.wado"),
            ("gen/x.wado", "src/gen/x.wado"),
            ("C:/cache/pkg/lib.wado", "C:/cache/pkg/lib.wado"),
            ("/cache/pkg/lib.wado", "/cache/pkg/lib.wado"),
        ] {
            assert_eq!(key_of("src/main.wado", identity), expected, "{identity:?}");
        }
    }

    fn no_packages() -> TestPackages<impl Fn(&str) -> Option<String>> {
        TestPackages {
            root: |_: &str| None,
            indexes: IndexMap::default(),
        }
    }

    /// The walk with no dependencies, every module in no package.
    async fn walk(
        entry_key: &str,
        entry_identity: &str,
        entry_ast: Module,
        settled: &IndexSet<String>,
        load: impl AsyncFn(&str, Option<Integrity>) -> Result<String, Unloaded>,
    ) -> Harvest {
        let dependencies = DependencyIndex::default();
        harvest_module_graph(
            entry_key,
            entry_identity,
            entry_ast,
            settled,
            &InvocationIndex::default(),
            &dependencies,
            &no_packages(),
            load,
        )
        .await
    }

    /// A host that matches its keys exactly, as the in-memory hosts do.
    /// `FilesystemCompilerHost` would answer either spelling, and would hide a
    /// walk that asks under keys the loader never uses.
    fn exact(
        sources: &'static [(&'static str, &'static str)],
    ) -> impl AsyncFn(&str, Option<Integrity>) -> Result<String, Unloaded> {
        move |path: &str, _| {
            let hit = sources
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, s)| (*s).to_string())
                .ok_or_else(|| Unloaded::Unread(format!("no '{path}'")));
            async move { hit }
        }
    }

    #[test]
    fn walks_past_the_entry_into_imported_modules() {
        // Keyed the way the loader reads them: entry-dir-relative identities.
        let sources: &[(&str, &str)] = &[
            ("./lib.wado", "use { b } from \"./deep/util.wado\";\n"),
            ("./deep/util.wado", "pub fn b() {}\n"),
        ];
        let harvest = block_on(walk(
            "src/main.wado",
            "src/main.wado",
            ast_of("use { a } from \"./lib.wado\";\n"),
            &IndexSet::default(),
            exact(sources),
        ));

        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "src/lib.wado", "src/deep/util.wado"],
        );
        // Identities are anchored on the entry's directory, which is what the
        // loader names a local module by (`Loader::resolve_import`).
        assert_eq!(
            harvest.identities.get("src/deep/util.wado").unwrap(),
            "./deep/util.wado",
        );
    }

    #[test]
    fn walks_into_source_whatever_its_extension_and_not_into_a_schema_or_asset() {
        let sources: &[(&str, &str)] = &[
            ("./helpers.g4", "pub fn h() {}\n"),
            ("./Calc.g4", "grammar Calc;\n"),
            ("./m.wasm", "\0asm"),
        ];
        let harvest = block_on(walk(
            "src/main.wado",
            "src/main.wado",
            ast_of(
                "use { h } from \"./helpers.g4\";\n\
                 use calc from \"./Calc.g4\" with { generator: { module: \"lib:gale\" } };\n\
                 use { f } from \"./m.wasm\" with { type: \"wasm\" };\n",
            ),
            &IndexSet::default(),
            exact(sources),
        ));

        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "src/helpers.g4"],
        );
    }

    /// A plain `use` of the file a clause beside it generates from names that
    /// clause's output, as the loader resolves it, never the schema as source.
    #[test]
    fn a_plain_use_of_a_clause_schema_reads_the_clause_output() {
        const MAIN: &str = "use calc from \"./Calc.g4\" with { generator: { module: \"lib:gale\" } };\n\
                            use { Parser } from \"./Calc.g4\";\n";
        let sources: &[(&str, &str)] = &[
            ("./Calc.g4", "grammar Calc;\n"),
            ("/out/calc.wado", "#![generated(by = \"lib:gale\")]\npub struct Parser {}\n"),
        ];
        let unrun = block_on(walk(
            "src/main.wado",
            "src/main.wado",
            ast_of(MAIN),
            &IndexSet::default(),
            exact(sources),
        ));
        assert!(unrun.unread.is_empty(), "{:?}", unrun.unread);
        assert_eq!(unrun.modules.keys().collect::<Vec<_>>(), ["src/main.wado"]);

        let mut redirects = InvocationIndex::default();
        redirects.insert("src/main.wado", "./Calc.g4", "kiln:/out/calc.wado");
        let ran = block_on(harvest_module_graph(
            "src/main.wado",
            "src/main.wado",
            ast_of(MAIN),
            &IndexSet::default(),
            &redirects,
            &DependencyIndex::default(),
            &no_packages(),
            exact(sources),
        ));
        assert!(ran.unread.is_empty(), "{:?}", ran.unread);
        assert_eq!(
            ran.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "/out/calc.wado"],
        );
    }

    /// The walk from `src/main.wado`, whose `./Calc.g4` clause a generator
    /// answered with `/out/calc.wado`.
    fn walk_from_calc(sources: &'static [(&'static str, &'static str)]) -> Harvest {
        let mut redirects = InvocationIndex::default();
        redirects.insert("src/main.wado", "./Calc.g4", "kiln:/out/calc.wado");
        block_on(harvest_module_graph(
            "src/main.wado",
            "src/main.wado",
            ast_of("use calc from \"./Calc.g4\" with { generator: { module: \"lib:gale\" } };\n"),
            &IndexSet::default(),
            &redirects,
            &DependencyIndex::default(),
            &no_packages(),
            exact(sources),
        ))
    }

    #[test]
    fn walks_into_what_a_generator_wrote_and_what_that_imports() {
        let harvest = walk_from_calc(&[
            (
                "/out/calc.wado",
                "#![generated(by = \"lib:gale\")]\n\
                 use { t } from \"./tokens.wado\";\n\
                 use { w } from \"./w.idl\" with { generator: { module: \"lib:inner\" } };\n",
            ),
            (
                "/out/tokens.wado",
                "#![generated(by = \"lib:gale\")]\npub fn t() {}\n",
            ),
        ]);

        assert!(harvest.unread.is_empty(), "{:?}", harvest.unread);
        // The second clause has no redirect yet, so nothing it names is read.
        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "/out/calc.wado", "/out/tokens.wado"],
        );
    }

    #[test]
    fn harvests_nothing_from_a_file_generated_code_may_not_import() {
        let harvest = walk_from_calc(&[
            (
                "/out/calc.wado",
                "#![generated(by = \"lib:gale\")]\nuse { t } from \"../src/other.wado\";\n",
            ),
            (
                "/src/other.wado",
                "use { w } from \"./w.idl\" with { generator: { module: \"lib:inner\" } };\n",
            ),
        ]);

        // The loader refuses `other.wado` for lacking the output's header.
        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "/out/calc.wado"],
        );
    }

    #[test]
    fn walks_an_entry_whose_header_names_no_generator() {
        let harvest = walk_from_calc(&[(
            "/out/calc.wado",
            "#![generated]\n\
             use { w } from \"./w.idl\" with { generator: { module: \"lib:inner\" } };\n",
        )]);

        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/main.wado", "/out/calc.wado"],
        );
    }

    #[test]
    fn a_cycle_terminates() {
        let sources: &[(&str, &str)] = &[("./b.wado", "use { y } from \"./a.wado\";\n")];
        let harvest = block_on(walk(
            "src/a.wado",
            "src/a.wado",
            ast_of("use { x } from \"./b.wado\";\n"),
            &IndexSet::default(),
            exact(sources),
        ));

        assert_eq!(harvest.modules.len(), 2);
        // The back-reference keeps the entry's pinned identity.
        assert_eq!(harvest.identities.get("src/a.wado").unwrap(), "src/a.wado");
    }

    #[test]
    fn remap_swaps_a_harvest_key_for_its_loader_identity() {
        let mut idx = InvocationIndex::new();
        idx.insert(
            "/abs/example/eval.wado",
            "./Arith.g4",
            "kiln:file:///g/arith.wado",
        );

        let mut identities = IndexMap::default();
        identities.insert(
            "/abs/example/eval.wado".to_string(),
            "./eval.wado".to_string(),
        );

        let conflicts = remap_decl_files(&mut idx, &identities);
        assert!(conflicts.is_empty(), "no conflict for a single mapping");

        assert!(
            idx.redirect("/abs/example/eval.wado", "./Arith.g4")
                .is_none(),
            "the harvest-key decl_file must no longer redirect"
        );
        assert_eq!(
            idx.redirect("./eval.wado", "./Arith.g4"),
            Some("kiln:file:///g/arith.wado"),
            "the loader identity must redirect to the same URI"
        );
    }

    // Two keys collapsing onto one `(identity, from)` with different targets
    // must be reported, not silently resolved last-write-wins (#1423).
    #[test]
    fn remap_reports_a_conflict_on_identity_collision() {
        let mut idx = InvocationIndex::new();
        idx.insert("/abs/a.wado", "./G.g4", "kiln:file:///g/from_a.wado");
        idx.insert("/abs/b.wado", "./G.g4", "kiln:file:///g/from_b.wado");

        let mut identities = IndexMap::default();
        identities.insert("/abs/a.wado".to_string(), "./shared.wado".to_string());
        identities.insert("/abs/b.wado".to_string(), "./shared.wado".to_string());

        let conflicts = remap_decl_files(&mut idx, &identities);
        assert_eq!(conflicts.len(), 1, "the collision must be reported");
        assert_eq!(conflicts[0].code, Code::KilnRedirectConflict);
        assert_eq!(conflicts[0].severity, Severity::Error);
        // The first redirect survives; the conflicting second is dropped.
        assert_eq!(
            idx.redirect("./shared.wado", "./G.g4"),
            Some("kiln:file:///g/from_a.wado"),
        );
    }

    // Same identity *and* target is a benign duplicate: no diagnostic.
    #[test]
    fn remap_allows_a_duplicate_with_an_identical_target() {
        let mut idx = InvocationIndex::new();
        idx.insert("/abs/a.wado", "./G.g4", "kiln:file:///g/shared.wado");
        idx.insert("/abs/b.wado", "./G.g4", "kiln:file:///g/shared.wado");

        let mut identities = IndexMap::default();
        identities.insert("/abs/a.wado".to_string(), "./shared.wado".to_string());
        identities.insert("/abs/b.wado".to_string(), "./shared.wado".to_string());

        let conflicts = remap_decl_files(&mut idx, &identities);
        assert!(conflicts.is_empty(), "identical target is not a conflict");
        assert_eq!(
            idx.redirect("./shared.wado", "./G.g4"),
            Some("kiln:file:///g/shared.wado"),
        );
    }

    #[test]
    fn an_unloadable_module_is_skipped_not_fatal() {
        let harvest = block_on(walk(
            "main.wado",
            "main.wado",
            ast_of("use { a } from \"./missing.wado\";\n"),
            &IndexSet::default(),
            async |_, _| Err(Unloaded::Reported),
        ));

        assert_eq!(harvest.modules.keys().collect::<Vec<_>>(), ["main.wado"]);
    }

    #[test]
    fn walks_into_a_dependency_under_the_identity_the_loader_gives_it() {
        let lib = "../shapes/src/lib.wado";
        let manifest = "../shapes/wado.toml";
        let mut shapes = DependencyIndex {
            manifest: Some(DependencyManifest {
                path: manifest.to_string(),
                error: None,
            }),
            ..DependencyIndex::default()
        };
        shapes.exports.insert(
            "src/point.wado".to_string(),
            "../shapes/src/point.wado".to_string(),
        );
        let mut dependencies = DependencyIndex::default();
        dependencies
            .resolved
            .insert("lib:shapes".to_string(), lib.to_string());
        dependencies.packages.insert(lib.to_string(), shapes);
        let sources: &[(&str, &str)] = &[
            ("../shapes/src/lib.wado", "pub fn l() {}\n"),
            (
                "../shapes/src/point.wado",
                "use { h } from \"./helper.wado\";\n",
            ),
            ("../shapes/src/helper.wado", "pub fn h() {}\n"),
        ];
        let harvest = block_on(harvest_module_graph(
            "main.wado",
            "main.wado",
            ast_of(
                "use { l } from \"lib:shapes\";\n\
                 use { p } from \"lib:shapes/src/point.wado\";\n\
                 use { q } from \"lib:absent\";\n",
            ),
            &IndexSet::default(),
            &InvocationIndex::default(),
            &dependencies,
            &no_packages(),
            exact(sources),
        ));

        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            [
                "main.wado",
                "../shapes/src/lib.wado",
                "../shapes/src/point.wado",
                "../shapes/src/helper.wado"
            ],
        );
        assert_eq!(
            harvest.identities.get("../shapes/src/helper.wado").unwrap(),
            "../shapes/src/helper.wado",
        );
        assert_eq!(
            harvest.packages["../shapes/src/helper.wado"].as_deref(),
            Some(manifest)
        );
        assert!(!harvest.packages.contains_key("main.wado"));
    }

    #[test]
    fn a_remote_module_is_read_under_the_pin_a_later_module_writes() {
        let url = "https://example.com/r.wado";
        let pin = Integrity::of(b"pub fn r() {}\n");
        let sources = [
            (
                "./a.wado".to_string(),
                format!("use {{ r }} from \"{url}\";\n"),
            ),
            (
                "./b.wado".to_string(),
                "use { c } from \"./c.wado\";\n".to_string(),
            ),
            (
                "./c.wado".to_string(),
                format!("use {{ r }} from \"{url}\" with {{ integrity: \"{pin}\" }};\n"),
            ),
            (url.to_string(), "pub fn r() {}\n".to_string()),
        ];
        let asked = std::cell::RefCell::new(Vec::new());
        block_on(walk(
            "main.wado",
            "main.wado",
            ast_of("use { a } from \"./a.wado\";\nuse { b } from \"./b.wado\";\n"),
            &IndexSet::default(),
            async |path: &str, pin| {
                asked.borrow_mut().push((path.to_string(), pin));
                sources
                    .iter()
                    .find(|(p, _)| p == path)
                    .map(|(_, s)| s.clone())
                    .ok_or(Unloaded::Reported)
            },
        ));

        assert!(asked.borrow().contains(&(url.to_string(), Some(pin))));
    }

    #[test]
    fn a_settled_module_is_neither_read_nor_walked() {
        let sources: &[(&str, &str)] = &[
            ("./shared.wado", "use { b } from \"./deep.wado\";\n"),
            ("./deep.wado", "pub fn b() {}\n"),
        ];
        let settled: IndexSet<String> = ["src/shared.wado".to_string()].into_iter().collect();
        let harvest = block_on(walk(
            "src/a_test.wado",
            "src/a_test.wado",
            ast_of("use { a } from \"./shared.wado\";\n"),
            &settled,
            exact(sources),
        ));

        assert_eq!(
            harvest.modules.keys().collect::<Vec<_>>(),
            ["src/a_test.wado"]
        );
    }
}
