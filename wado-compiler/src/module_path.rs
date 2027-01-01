//! Module paths and import resolution. A module path is a filesystem
//! representation, not a URI: folded by its text ([`WadoPath::parse`]),
//! never percent-encoded, and project-root-relative.

use crate::ast::UseDecl;
use crate::kiln::InvocationIndex;
use crate::module_source::{CmNamespace, ModuleSource, ModuleSourceInterner, is_bundled_specifier};
use crate::path::is_cwd_relative;
use crate::remote::{is_remote, resolve_url};
use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path::{PathError, split_root};

/// Validate that a string can name a module.
///
/// A module path is a filesystem representation, not a URI, so URI-unsafe
/// characters such as spaces are valid; only content that cannot name a file
/// (a NUL byte) is rejected. Special prefixes (`core:` / `wasi:` /
/// `http(s)://`) are opaque identifiers and always valid. The analyzer calls
/// this before loading to surface a clean error message.
///
/// Returns `Ok(())` if the path is valid, or `Err(message)` if invalid.
pub fn validate_module_path(path: &str) -> Result<(), String> {
    if has_special_prefix(path) {
        return Ok(());
    }

    // A bare module path is a filesystem path, not a URI: URI-unsafe
    // characters such as spaces are valid here. Reject only content that
    // cannot name a file.
    if path.contains('\0') {
        return Err("module path contains a NUL byte".to_string());
    }
    Ok(())
}

/// `true` for an opaque module identifier that is not a filesystem path and
/// must never be normalized: a reserved namespace (`core:`, `wasi:`) or
/// a remote URI (`http://` / `https://`).
fn has_special_prefix(path: &str) -> bool {
    path.starts_with("core:") || CmNamespace::split_specifier(path).is_some() || is_remote(path)
}

/// A module path folded by [`WadoPath::parse`], a space and a `%` kept as they
/// are. Special prefixes (`core:`, `wasi:`, `http://`, `https://`) are opaque
/// and returned verbatim.
///
/// # Errors
/// The fold's refusal, for a path no host reads the same way.
pub fn normalize_module_path(path: &str) -> Result<String, PathError> {
    if has_special_prefix(path) {
        return Ok(path.to_string());
    }
    WadoPath::parse(path).map(WadoPath::into_string)
}

/// [`normalize_module_path`] gated by [`validate_module_path`], for a caller
/// accepting untrusted input (e.g. a CLI `--symbol` notation): a string that
/// cannot name a module is a clean error instead of flowing downstream.
pub fn try_normalize_module_path(path: &str) -> Result<String, String> {
    validate_module_path(path)?;
    normalize_module_path(path).map_err(|refusal| refusal.to_string())
}

/// Resolve an import against the importing module's path: base `./sub/main.wado`
/// with `../lib.wado` gives `./lib.wado`. A URI base keeps its scheme and
/// authority, and a remote one resolves as a URL reference does.
///
/// # Errors
/// The fold's refusal of the joined path.
pub fn resolve_module_path(base: &str, relative: &str) -> Result<String, PathError> {
    if has_special_prefix(relative) {
        return Ok(relative.to_string());
    }
    if is_remote(base) {
        return Ok(resolve_url(base, relative));
    }
    let (origin, base_path) = split_uri_origin(base);
    let joined = match base_path.rfind('/') {
        Some(pos) => format!("{}/{relative}", &base_path[..pos]),
        None if origin.contains("//") => format!("/{relative}"),
        None => relative.to_string(),
    };
    let path = WadoPath::parse(&joined)?;
    Ok(if origin.is_empty() {
        path.into_string()
    } else {
        format!("{origin}{}", path.suffix())
    })
}

/// Split a URI's `scheme:` and `//authority` off its path. A one-letter scheme is
/// a Windows drive, which stays with the path.
fn split_uri_origin(path: &str) -> (&str, &str) {
    let Some(colon) = path.find(':') else {
        return ("", path);
    };
    let scheme = &path[..colon];
    let is_scheme = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    if !is_scheme {
        return ("", path);
    }
    let after_scheme = &path[colon + 1..];
    let origin_len = match after_scheme.strip_prefix("//") {
        Some(authority) => colon + 3 + authority.find('/').unwrap_or(authority.len()),
        None => colon + 1,
    };
    path.split_at(origin_len)
}

/// Canonicalize a resolved local module identity to the unique minimal form for
/// its physical file, relative to `entry_dir`. Composing relative steps from the
/// importer is not canonical — a path climbing above `entry_dir` and re-entering
/// spells the same file two ways — so re-anchoring is what lets the loader intern
/// each file once. Empty `entry_dir` just folds, and a path under a root other
/// than `entry_dir`'s is spelled from that root.
fn canonical_local_path(entry_dir: &str, resolved: &str) -> Result<String, PathError> {
    if entry_dir.is_empty() {
        return normalize_module_path(resolved);
    }
    let entry_dir = WadoPath::parse(entry_dir)?;
    let anchored = entry_dir.join(resolved)?;
    Ok(anchored
        .relative_to(&entry_dir)
        .unwrap_or(anchored)
        .into_string())
}

/// The folded `path`, relative to `base` where a relative path reaches it, and
/// as it is otherwise: under another root than `base`'s, where `base` climbs
/// out of the names they share, or where either is refused.
#[must_use]
pub fn relative_from(base: &str, path: &str) -> String {
    match (WadoPath::parse(base), WadoPath::parse(path)) {
        (Ok(base), Ok(folded)) => folded
            .relative_to(&base)
            .map_or_else(|| path.to_string(), WadoPath::into_string),
        _ => path.to_string(),
    }
}

/// The entry directory of an entry [`ModuleSource`], for use as the
/// [`canonical_local_path`] anchor. `EntryPoint`'s filename's parent; empty
/// for any other source or a parentless filename (both disable
/// canonicalization, falling back to plain relative composition).
#[must_use]
pub fn entry_dir_of(entry_module: Option<&ModuleSource>) -> String {
    match entry_module {
        Some(ModuleSource::EntryPoint { filename, .. }) => module_parent_dir(filename).to_string(),
        None
        | Some(
            ModuleSource::Core { .. }
            | ModuleSource::Binding { .. }
            | ModuleSource::Local { .. }
            | ModuleSource::Dependency { .. }
            | ModuleSource::Remote { .. }
            | ModuleSource::Redirected { .. }
            | ModuleSource::Wasm { .. }
            | ModuleSource::Effect(_),
        ) => String::new(),
    }
}

/// The parent directory of a module path: everything before the last `/`, or
/// empty if none. Only a root ends in its `/`, as a [`WadoPath`] does. Every
/// [`canonical_local_path`] anchor comes from here.
#[must_use]
pub fn module_parent_dir(path: &str) -> &str {
    let Some(pos) = path.rfind('/') else {
        return "";
    };
    match split_root(path) {
        Ok((Some(root), _)) if root.len() == pos => &path[..=pos],
        Ok(_) | Err(_) => &path[..pos],
    }
}

/// The loader identity of `import_source` imported from the local module
/// `from_path`, or from the entry module where `None`, anchored at `entry_dir`.
///
/// # Errors
/// The fold's refusal of the path the import names.
pub fn resolve_local_identity(
    entry_dir: &str,
    from_path: Option<&str>,
    import_source: &str,
) -> Result<String, PathError> {
    let resolved = match from_path {
        Some(from_path) => resolve_module_path(from_path, import_source)?,
        None => normalize_module_path(import_source)?,
    };
    canonical_local_path(entry_dir, &resolved)
}

/// The file a declaration in `source` is written in, as a [`InvocationIndex`]
/// keys it and a diagnostic names it. Empty for a source that holds no path.
#[must_use]
pub fn decl_file_of(source: &ModuleSource) -> &str {
    match source {
        ModuleSource::Local { path, .. } | ModuleSource::Dependency { path, .. } => path.as_str(),
        ModuleSource::EntryPoint { filename, .. } => filename.as_str(),
        ModuleSource::Redirected { uri, .. } => uri.as_str(),
        ModuleSource::Remote { url, .. } => url.as_str(),
        ModuleSource::Core { .. }
        | ModuleSource::Binding { .. }
        | ModuleSource::Wasm { .. }
        | ModuleSource::Effect(_) => "",
    }
}

/// Whether `segment`, written before a `:`, is a package namespace or `lib`:
/// a manifest name, never a URL scheme's `//`.
#[must_use]
pub fn is_package_namespace(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether `specifier` names a package: a coordinate or a `lib:` alias outside
/// the namespaces the compiler bundles.
#[must_use]
pub fn names_package(specifier: &str) -> bool {
    !is_remote(specifier)
        && !is_bundled_specifier(specifier)
        && specifier
            .split_once(':')
            .is_some_and(|(namespace, _)| is_package_namespace(namespace))
}

/// Split a reference to a file a package exports, `"<package>/<file>"`, where
/// `<package>` is a coordinate (`ns:pkg[@ver]`) or a `lib:` nickname. Neither
/// carries a `/`, so the first one starts the file.
#[must_use]
pub fn split_exported_file(specifier: &str) -> Option<(&str, &str)> {
    let (package, file) = specifier.split_once('/')?;
    let (namespace, name) = package.split_once(':')?;
    (is_package_namespace(namespace) && !name.is_empty()).then_some((package, file))
}

/// Resolve `use_decl`, into the module a Kiln invocation generated where it
/// names a generator. The one resolver the loader, analysis and the elaborator
/// share.
///
/// # Errors
/// The fold's refusal of the path the import names.
pub fn resolve_import_with_invocations(
    interner: &mut ModuleSourceInterner,
    from_module: &ModuleSource,
    use_decl: &UseDecl,
    entry_module: Option<&ModuleSource>,
    invocations: &InvocationIndex,
) -> Result<ModuleSource, PathError> {
    let import_source = use_decl.source.as_str();
    if use_decl.names_generator()
        && let Some(entry_uri) = invocations.redirect(decl_file_of(from_module), import_source)
    {
        return Ok(interner.redirected(entry_uri, from_module));
    }
    resolve_import_with_entry(interner, from_module, import_source, entry_module)
}

/// [`resolve_import_with_invocations`] for an import of a module loading
/// accepted, where loading has already reported every refused path.
pub fn resolve_loaded_import(
    interner: &mut ModuleSourceInterner,
    from_module: &ModuleSource,
    use_decl: &UseDecl,
    entry_module: Option<&ModuleSource>,
    invocations: &InvocationIndex,
) -> ModuleSource {
    resolve_import_with_invocations(interner, from_module, use_decl, entry_module, invocations)
        .expect("loading reports an import whose path is refused")
}

/// The module `import_source` names from `from_module`.
///
/// # Errors
/// The fold's refusal of the path the import names.
pub fn resolve_import_with_entry(
    interner: &mut ModuleSourceInterner,
    from_module: &ModuleSource,
    import_source: &str,
    entry_module: Option<&ModuleSource>,
) -> Result<ModuleSource, PathError> {
    // Handle special prefixes
    if let Some(name) = import_source.strip_prefix("core:") {
        return Ok(interner.core(name));
    }
    if let Some((namespace, interface)) = CmNamespace::split_specifier(import_source) {
        return Ok(interner.binding(namespace, interface));
    }
    if is_remote(import_source) {
        return Ok(interner.remote(import_source));
    }

    let relative = is_cwd_relative(import_source);
    // A relative import inherits the importer's package root.
    if relative {
        match from_module {
            ModuleSource::Dependency { pkg, path, .. } => {
                let resolved = resolve_module_path(path, import_source)?;
                let pkg = pkg.to_string();
                return Ok(interner.dependency_module(&pkg, &resolved));
            }
            ModuleSource::Remote { pkg, url } => {
                let resolved = resolve_module_path(url, import_source)?;
                let pkg = pkg.to_string();
                return Ok(interner.remote_module(&pkg, &resolved));
            }
            ModuleSource::Redirected { uri, .. } => {
                let resolved = resolve_module_path(uri, import_source)?;
                return Ok(interner.redirected(&resolved, from_module));
            }
            ModuleSource::Core { .. }
            | ModuleSource::Binding { .. }
            | ModuleSource::Local { .. }
            | ModuleSource::EntryPoint { .. }
            | ModuleSource::Wasm { .. }
            | ModuleSource::Effect(_) => {}
        }
    }

    // Dependency key (`use { … } from "ns:pkg"` / `from "lib:router"`), or a file
    // one exports (`from "ns:pkg/src/x.wado"`): resolve against the
    // `[dependencies]` of the importer's own package, never the consumer's on
    // a dependency's behalf. A path dependency is Wado source; a registry
    // dependency is a prebuilt component imported across the CM boundary.
    if !relative {
        if let Some((package, file)) = split_exported_file(import_source) {
            if let Some(Ok(module)) = interner.resolve_exported_file(from_module, package, file) {
                return Ok(module);
            }
        } else {
            if let Some(dep) = interner.resolve_dependency(from_module, import_source) {
                return Ok(dep);
            }
            if let Some(component) =
                interner.resolve_component_dependency(from_module, import_source)
            {
                return Ok(component);
            }
        }
    }

    let importer = match from_module {
        ModuleSource::Local { path, .. } if relative => Some(Some(path.as_str())),
        ModuleSource::EntryPoint { .. } => Some(None),
        ModuleSource::Local { .. }
        | ModuleSource::Core { .. }
        | ModuleSource::Binding { .. }
        | ModuleSource::Dependency { .. }
        | ModuleSource::Remote { .. }
        | ModuleSource::Redirected { .. }
        | ModuleSource::Wasm { .. }
        | ModuleSource::Effect(_) => None,
    };
    if let Some(importer) = importer {
        let resolved =
            resolve_local_identity(&entry_dir_of(entry_module), importer, import_source)?;
        // A path back to the entry, from any module the entry itself included,
        // names the entry, so it keeps a single type identity.
        if let Some(entry) = entry_module {
            let entry_canonical = match entry {
                ModuleSource::EntryPoint { filename, .. } => canonicalize_entry_point(filename),
                ModuleSource::Core { .. }
                | ModuleSource::Binding { .. }
                | ModuleSource::Local { .. }
                | ModuleSource::Dependency { .. }
                | ModuleSource::Remote { .. }
                | ModuleSource::Redirected { .. }
                | ModuleSource::Wasm { .. }
                | ModuleSource::Effect(_) => entry.to_string(),
            };
            if resolved == entry_canonical {
                return Ok(entry.clone());
            }
        }
        return Ok(interner.local(&resolved));
    }

    // Fallback: normalize and return as Local path (bare/other imports).
    Ok(interner.local(&normalize_module_path(import_source)?))
}

/// The entry point's identity: its file name, in the directory every identity
/// [`canonical_local_path`] makes is read from. `src/main.wado` gives
/// `./main.wado`.
pub fn canonicalize_entry_point(filename: &str) -> String {
    format!("./{}", filename.rsplit('/').next().unwrap_or(filename))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler_host::DependencyIndex;
    use std::assert_matches;

    #[test]
    fn dep_resolves_only_for_consumer_not_inside_dependency() {
        let mut interner = ModuleSourceInterner::new();
        let mut index = DependencyIndex::default();
        index.resolved.insert(
            "lib:logger".to_string(),
            "../logger/src/lib.wado".to_string(),
        );
        for lib in ["../logger/src/lib.wado", "../greet/src/lib.wado"] {
            index
                .packages
                .insert(lib.to_string(), DependencyIndex::default());
        }
        interner.set_dependencies(index);
        let entry = interner.entry_point("main.wado");
        // From the consuming project, a key binds to its dependency.
        let from_entry =
            resolve_import_with_entry(&mut interner, &entry, "lib:logger", None).unwrap();
        assert_matches!(from_entry, ModuleSource::Dependency { .. });
        // From inside a dependency, the same key must NOT bind to the
        // consumer's deps — it falls through to the local fallback.
        let from_dep = interner.dependency("../greet/src/lib.wado");
        let resolved =
            resolve_import_with_entry(&mut interner, &from_dep, "lib:logger", None).unwrap();
        let logger_dep = interner.dependency("../logger/src/lib.wado");
        assert_ne!(resolved, logger_dep);
    }

    #[test]
    fn a_module_path_folds_by_its_text() {
        let cases = [
            ("./geometry.wado", "./geometry.wado"),
            ("./a/b/../c/./d.wado", "./a/c/d.wado"),
            ("../lib.wado", "../lib.wado"),
            // A filesystem string: never percent-decoded (#1417).
            ("./a b.wado", "./a b.wado"),
            ("./a%20b.wado", "./a%20b.wado"),
            ("/abs/a/../b.wado", "/abs/b.wado"),
            // Opaque identifiers stay as written.
            ("core:cli", "core:cli"),
            ("wasi:filesystem", "wasi:filesystem"),
            (
                "https://example.com//lib.wado",
                "https://example.com//lib.wado",
            ),
        ];
        for (path, folded) in cases {
            assert_eq!(normalize_module_path(path).unwrap(), folded, "{path}");
        }
        assert!(normalize_module_path("./C:lib.wado").is_err());
    }

    #[test]
    fn an_import_resolves_against_its_module() {
        let cases = [
            ("./main.wado", "./geometry.wado", "./geometry.wado"),
            ("./a/b/main.wado", "./file.wado", "./a/b/file.wado"),
            ("./sub/main.wado", "../lib.wado", "./lib.wado"),
            ("./a/b/main.wado", "../../c.wado", "./c.wado"),
            ("./main.wado", "../lib.wado", "../lib.wado"),
            // A rooted base keeps its root, spaces and all (#1417).
            (
                "/abs/My Project/sub/main.wado",
                "../eval.wado",
                "/abs/My Project/eval.wado",
            ),
            ("/x.wado", "./c.wado", "/c.wado"),
            ("C:/a/x.wado", "./c.wado", "C:/a/c.wado"),
            // A URI base keeps its scheme and authority.
            (
                "file:///abs/gen/x.wado",
                "./h.wado",
                "file:///abs/gen/h.wado",
            ),
            ("https://host/a/b.wado", "../c.wado", "https://host/c.wado"),
            ("kiln:/abs/gen/x.wado", "../h.wado", "kiln:/abs/h.wado"),
            (
                "core:json/value.wado",
                "./parse.wado",
                "core:json/parse.wado",
            ),
            ("https://host:8080", "./c.wado", "https://host:8080/c.wado"),
            // An opaque identifier is not joined.
            ("./sub/main.wado", "core:cli", "core:cli"),
            ("./sub/main.wado", "wasi:filesystem", "wasi:filesystem"),
        ];
        for (base, import, resolved) in cases {
            assert_eq!(
                resolve_module_path(base, import).unwrap(),
                resolved,
                "{import} from {base}"
            );
        }
        // Where the joined path starts as a drive, the fold refuses it;
        // inside a directory the same name is a file's.
        assert!(resolve_module_path("./main.wado", "./C:x.wado").is_err());
        assert_eq!(
            resolve_module_path("./sub/main.wado", "./C:x.wado").unwrap(),
            "./sub/C:x.wado"
        );
    }

    #[test]
    fn test_canonicalize_entry_point() {
        assert_eq!(canonicalize_entry_point("main.wado"), "./main.wado");
        assert_eq!(
            canonicalize_entry_point("/absolute/path/main.wado"),
            "./main.wado"
        );
        assert_eq!(canonicalize_entry_point("C:/path/main.wado"), "./main.wado");
    }

    #[test]
    fn test_module_parent_dir() {
        assert_eq!(module_parent_dir("sub/file.wado"), "sub");
        assert_eq!(module_parent_dir("file.wado"), "");
        assert_eq!(module_parent_dir("/sub/file.wado"), "/sub");
        assert_eq!(module_parent_dir("D:/sub/file.wado"), "D:/sub");
        // A root keeps its `/`: `D:` alone is relative to a drive.
        assert_eq!(module_parent_dir("/file.wado"), "/");
        assert_eq!(module_parent_dir("D:/file.wado"), "D:/");
        assert_eq!(module_parent_dir("//srv/share/file.wado"), "//srv/share/");
    }

    #[test]
    fn a_file_in_a_root_imports_its_neighbour() {
        for entry in ["/main.wado", "D:/main.wado", "//srv/share/main.wado"] {
            assert_eq!(
                resolve_local_identity(module_parent_dir(entry), None, "./util.wado").unwrap(),
                "./util.wado",
                "from {entry}"
            );
        }
    }

    #[test]
    fn test_validate_module_path_valid() {
        assert!(validate_module_path("./geometry.wado").is_ok());
        assert!(validate_module_path("../lib.wado").is_ok());
        assert!(validate_module_path("core:cli").is_ok());
        assert!(validate_module_path("wasi:filesystem").is_ok());
        assert!(validate_module_path("https://example.com/lib.wado").is_ok());
        assert!(validate_module_path("http://localhost:8080/lib.wado").is_ok());
        // A space is valid in a filesystem path (regression for #1417).
        assert!(validate_module_path("./a b.wado").is_ok());
        assert!(validate_module_path("/home/user/My Project/eval.wado").is_ok());
    }

    #[test]
    fn test_validate_module_path_invalid() {
        // Only content that cannot name a file is rejected (a NUL byte).
        assert!(validate_module_path("./file with\x00null.wado").is_err());
    }
}
