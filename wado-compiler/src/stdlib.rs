//! Standard library sources: `core:*` is the Wado library (`core:cli`'s
//! `println`, …), `wasi:*` the raw WASI packages keyed by interface.

use std::sync::OnceLock;

#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
use crate::hashmap::IndexMap;

/// The `lib/` directory this crate was compiled from, where a dev build's host
/// reads the stdlib.
#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
pub const DEV_STDLIB_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/lib");

/// What the host handed over, keyed by the file's path under
/// [`DEV_STDLIB_ROOT`].
#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
static INSTALLED: OnceLock<IndexMap<String, &'static str>> = OnceLock::new();

/// Hand a dev build the stdlib: each file of [`dev_stdlib_files`], named
/// relative to [`DEV_STDLIB_ROOT`], paired with its source. The first install
/// wins, since a run that compiled two versions of a module describes neither.
/// Only that one walks `sources`, so a lazy iterator costs the callers after
/// it nothing — and a host is built per LSP request.
#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
pub fn install_dev_stdlib(sources: impl IntoIterator<Item = (String, String)>) {
    INSTALLED.get_or_init(|| {
        sources
            .into_iter()
            .map(|(file, source)| (file, &*String::leak(source)))
            .collect()
    });
}

/// The stdlib as the host installed it, for a caller that has to say which
/// files this process is compiling against. Panics where none is installed.
#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
#[must_use]
pub fn installed_dev_stdlib() -> Vec<(&'static str, &'static str)> {
    installed()
        .iter()
        .map(|(file, source)| (file.as_str(), *source))
        .collect()
}

/// This crate's own unit tests are their own host, and the files are beside
/// them.
#[cfg(all(test, not(feature = "dist"), not(target_arch = "wasm32")))]
fn read_dev_stdlib_beside_us() -> IndexMap<String, &'static str> {
    dev_stdlib_files()
        .into_iter()
        .map(|file| {
            let path = std::path::Path::new(DEV_STDLIB_ROOT).join(file);
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
            (file.to_string(), &*String::leak(source))
        })
        .collect()
}

#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
fn installed() -> &'static IndexMap<String, &'static str> {
    #[cfg(test)]
    return INSTALLED.get_or_init(read_dev_stdlib_beside_us);
    #[cfg(not(test))]
    INSTALLED.get().unwrap_or_else(|| {
        panic!(
            "a dev build takes the stdlib from its host: call \
             `wado_compiler::stdlib::install_dev_stdlib` before compiling"
        )
    })
}

#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
fn installed_source(file: &str) -> &'static str {
    installed()
        .get(file)
        .unwrap_or_else(|| panic!("the host installed no stdlib source for {file}"))
}

/// Declares a stdlib table, and the paths and files alone, from one list of
/// `(import path, file)` pairs. A dev build, any without the `dist` feature,
/// takes the sources from its host, so editing a module needs no rebuild. A
/// `dist` build embeds them, as does
/// `wasm32`, which has no filesystem.
macro_rules! stdlib_table {
    (
        $(#[$meta:meta])* $vis:vis fn $name:ident;
        $(#[$pmeta:meta])* const $paths:ident;
        $(#[$fmeta:meta])* const $files:ident;
        $($import:literal => $file:literal,)*
    ) => {
        $(#[$pmeta])*
        $vis const $paths: &[&str] = &[$($import,)*];

        $(#[$fmeta])*
        $vis const $files: &[&str] = &[$($file,)*];

        $(#[$meta])*
        #[cfg(any(feature = "dist", target_arch = "wasm32"))]
        $vis fn $name() -> &'static [(&'static str, &'static str)] {
            const TABLE: &[(&str, &str)] =
                &[$(($import, include_str!(concat!("../lib/", $file))),)*];
            TABLE
        }

        $(#[$meta])*
        #[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
        $vis fn $name() -> &'static [(&'static str, &'static str)] {
            static TABLE: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
            TABLE.get_or_init(|| vec![$(($import, installed_source($file)),)*])
        }
    };
}

stdlib_table! {
    /// Every core stdlib module — the one set the loader and
    /// [`get_stdlib_module`] both derive from.
    pub fn all_core_modules;
    /// The same set, named without its sources.
    const CORE_MODULE_PATHS;
    /// The same set as files under `lib/`.
    const CORE_MODULE_FILES;
    "core:allocator" => "core/allocator.wado",
    "core:builtin" => "core/builtin.wado",
    "core:cli" => "core/cli.wado",
    "core:collections" => "core/collections.wado",
    "core:collections/entries.wado" => "core/collections/entries.wado",
    "core:collections/hashmap.wado" => "core/collections/hashmap.wado",
    "core:collections/hash_index.wado" => "core/collections/hash_index.wado",
    "core:collections/treemap.wado" => "core/collections/treemap.wado",
    "core:rt" => "core/rt.wado",
    "core:prelude" => "core/prelude.wado",
    "core:prelude/array.wado" => "core/prelude/array.wado",
    "core:prelude/slice.wado" => "core/prelude/slice.wado",
    "core:prelude/list.wado" => "core/prelude/list.wado",
    "core:prelude/format.wado" => "core/prelude/format.wado",
    "core:prelude/fpfmt.wado" => "core/prelude/fpfmt.wado",
    "core:prelude/int128.wado" => "core/prelude/int128.wado",
    "core:prelude/numparse.wado" => "core/prelude/numparse.wado",
    "core:prelude/half.wado" => "core/prelude/half.wado",
    "core:prelude/number_literal.wado" => "core/prelude/number_literal.wado",
    "core:prelude/primitive.wado" => "core/prelude/primitive.wado",
    "core:prelude/numeric.wado" => "core/prelude/numeric.wado",
    "core:prelude/range.wado" => "core/prelude/range.wado",
    "core:prelude/shared.wado" => "core/prelude/shared.wado",
    "core:prelude/bytes.wado" => "core/prelude/bytes.wado",
    "core:prelude/string.wado" => "core/prelude/string.wado",
    "core:prelude/traits.wado" => "core/prelude/traits.wado",
    "core:prelude/iter.wado" => "core/prelude/iter.wado",
    "core:prelude/reflect.wado" => "core/prelude/reflect.wado",
    "core:prelude/tuple.wado" => "core/prelude/tuple.wado",
    "core:prelude/option.wado" => "core/prelude/option.wado",
    "core:prelude/async.wado" => "core/prelude/async.wado",
    "core:deflate" => "core/deflate.wado",
    "core:base64" => "core/base64.wado",
    "core:fs" => "core/fs.wado",
    "core:benchmark" => "core/benchmark.wado",
    "core:serde" => "core/serde.wado",
    "core:json" => "core/json.wado",
    "core:jsonc" => "core/jsonc.wado",
    "core:args" => "core/args.wado",
    "core:value" => "core/value.wado",
    "core:cbor" => "core/cbor.wado",
    "core:simd" => "core/simd.wado",
    "core:url" => "core/url.wado",
    "core:router" => "core/router.wado",
    "core:http_client" => "core/http_client.wado",
    "core:digest" => "core/digest.wado",
    "core:prng" => "core/prng.wado",
    "core:linear" => "core/linear.wado",
    "core:secure_random" => "core/secure_random.wado",
    "core:uuid" => "core/uuid.wado",
    "core:uri" => "core/uri.wado",
    "core:icu" => "core/icu.wado",
    "core:icu/code_point_set.wado" => "core/icu/code_point_set.wado",
    "core:icu/properties.wado" => "core/icu/properties.wado",
    "core:temporal" => "core/temporal.wado",
    "core:log" => "core/log.wado",
    "core:jwt" => "core/jwt.wado",
    "core:kiln" => "core/kiln.wado",
    "core:kiln/types.wado" => "core/kiln/types.wado",
    "core:kiln/worlds.wado" => "core/kiln/worlds.wado",
    "core:eval" => "core/eval.wado",
    "core:eval/eval_host.wado" => "core/eval/eval_host.wado",
    "core:coverage/coverage_host.wado" => "core/coverage/coverage_host.wado",
    "core:fuel" => "core/fuel.wado",
    "core:fuel/fuel_host.wado" => "core/fuel/fuel_host.wado",
    "core:process" => "core/process.wado",
    "core:process/process.wado" => "core/process/process.wado",
    "core:process/types.wado" => "core/process/types.wado",
    "core:message" => "core/message.wado",
    "core:message/types.wado" => "core/message/types.wado",
    "core:worker" => "core/worker.wado",
    "core:worker/worker.wado" => "core/worker/worker.wado",
    "core:worker/respond.wado" => "core/worker/respond.wado",
}

/// The `core:*` packages whose submodules are generated from WIT, so their
/// declarations carry `#[cm]` bindings the CM registry owns. Each facade
/// (`core:<package>`) is hand-written; its submodules live under
/// `core:<package>/`.
pub const WIT_CORE_PACKAGES: &[&str] = &[
    "kiln", "eval", "coverage", "fuel", "process", "message", "worker",
];

/// Whether `name` (a `ModuleSource::Core` name such as `"kiln/types.wado"`)
/// is a [`WIT_CORE_PACKAGES`] facade or one of its submodules.
#[must_use]
pub fn is_wit_core_module(name: &str) -> bool {
    WIT_CORE_PACKAGES.iter().any(|package| {
        name.strip_prefix(package)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether `source` (a CM interface FQ such as `"core:kiln/types@0.1.0"`, or
/// an import path such as `"core:kiln/types.wado"`) is inside a
/// [`WIT_CORE_PACKAGES`] package.
#[must_use]
pub fn is_wit_core_interface(source: &str) -> bool {
    source
        .strip_prefix("core:")
        .is_some_and(|rest| rest.contains('/') && is_wit_core_module(rest))
}

/// The WIT-generated submodules of every [`WIT_CORE_PACKAGES`] package, the
/// facades left out.
pub fn wit_core_submodules() -> impl Iterator<Item = (&'static str, &'static str)> {
    all_core_modules()
        .iter()
        .copied()
        .filter(|(path, _)| is_wit_core_interface(path))
}

stdlib_table! {
    /// Every bundled CM binding module; a flat package path re-exports its
    /// sub-interfaces. Appearing here reserves the namespace — see
    /// `docs/wep-2026-06-17-package-module-syntax.md`.
    pub fn all_binding_modules;
    /// The same set, named without its sources.
    const BINDING_MODULE_PATHS;
    /// The same set as files under `lib/`.
    const BINDING_MODULE_FILES;
    "wasi:cli" => "wasi/cli.wado",
    "wasi:filesystem" => "wasi/filesystem.wado",
    "wasi:clocks" => "wasi/clocks.wado",
    "wasi:random" => "wasi/random.wado",
    "wasi:sockets" => "wasi/sockets.wado",
    "wasi:tls" => "wasi/tls.wado",
    "wasi:http" => "wasi/http.wado",
    "wasi:webgpu" => "wasi/webgpu.wado",
    "wasi:cli/environment.wado" => "wasi/cli/environment.wado",
    "wasi:cli/exit.wado" => "wasi/cli/exit.wado",
    "wasi:cli/run.wado" => "wasi/cli/run.wado",
    "wasi:cli/types.wado" => "wasi/cli/types.wado",
    "wasi:cli/stdin.wado" => "wasi/cli/stdin.wado",
    "wasi:cli/stdout.wado" => "wasi/cli/stdout.wado",
    "wasi:cli/stderr.wado" => "wasi/cli/stderr.wado",
    "wasi:cli/terminal_input.wado" => "wasi/cli/terminal_input.wado",
    "wasi:cli/terminal_output.wado" => "wasi/cli/terminal_output.wado",
    "wasi:cli/terminal_stdin.wado" => "wasi/cli/terminal_stdin.wado",
    "wasi:cli/terminal_stdout.wado" => "wasi/cli/terminal_stdout.wado",
    "wasi:cli/terminal_stderr.wado" => "wasi/cli/terminal_stderr.wado",
    "wasi:cli/worlds.wado" => "wasi/cli/worlds.wado",
    "wasi:clocks/types.wado" => "wasi/clocks/types.wado",
    "wasi:clocks/monotonic_clock.wado" => "wasi/clocks/monotonic_clock.wado",
    "wasi:clocks/system_clock.wado" => "wasi/clocks/system_clock.wado",
    "wasi:clocks/timezone.wado" => "wasi/clocks/timezone.wado",
    "wasi:clocks/worlds.wado" => "wasi/clocks/worlds.wado",
    "wasi:filesystem/types.wado" => "wasi/filesystem/types.wado",
    "wasi:filesystem/preopens.wado" => "wasi/filesystem/preopens.wado",
    "wasi:filesystem/worlds.wado" => "wasi/filesystem/worlds.wado",
    "wasi:http/types.wado" => "wasi/http/types.wado",
    "wasi:http/handler.wado" => "wasi/http/handler.wado",
    "wasi:http/client.wado" => "wasi/http/client.wado",
    "wasi:http/worlds.wado" => "wasi/http/worlds.wado",
    "wasi:random/insecure_seed.wado" => "wasi/random/insecure_seed.wado",
    "wasi:random/insecure.wado" => "wasi/random/insecure.wado",
    "wasi:random/random.wado" => "wasi/random/random.wado",
    "wasi:random/worlds.wado" => "wasi/random/worlds.wado",
    "wasi:sockets/types.wado" => "wasi/sockets/types.wado",
    "wasi:sockets/ip_name_lookup.wado" => "wasi/sockets/ip_name_lookup.wado",
    "wasi:sockets/worlds.wado" => "wasi/sockets/worlds.wado",
    "wasi:tls/types.wado" => "wasi/tls/types.wado",
    "wasi:tls/client.wado" => "wasi/tls/client.wado",
    "wasi:tls/worlds.wado" => "wasi/tls/worlds.wado",
    "wasi:webgpu/webgpu.wado" => "wasi/webgpu/webgpu.wado",
    "wasi:webgpu/worlds.wado" => "wasi/webgpu/worlds.wado",
}

/// Every file [`install_dev_stdlib`] has to cover, relative to
/// [`DEV_STDLIB_ROOT`].
#[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
#[must_use]
pub fn dev_stdlib_files() -> Vec<&'static str> {
    CORE_MODULE_FILES
        .iter()
        .chain(BINDING_MODULE_FILES)
        .copied()
        .collect()
}

/// The file under `lib/` a `core:` module is read from, by import path
/// (`"core:json"` → `"core/json.wado"`).
#[must_use]
pub fn core_module_file(import_path: &str) -> Option<&'static str> {
    file_of(core_modules(), import_path)
}

/// The file under `lib/` any stdlib module is read from, by import path
/// (`"wasi:cli"` → `"wasi/cli.wado"`).
#[must_use]
pub fn module_file(import_path: &str) -> Option<&'static str> {
    file_of(stdlib_modules(), import_path)
}

/// Where a checkout of this repository keeps the stdlib sources.
const CHECKOUT_STDLIB_DIR: &str = "wado-compiler/lib/";

/// The import path of the stdlib module a checkout of this repository holds at
/// `path` (`".../wado-compiler/lib/core/json.wado"` → `"core:json"`).
#[must_use]
pub fn import_path_of_checkout_path(path: &str) -> Option<&'static str> {
    let (dir, file) = path.rsplit_once(CHECKOUT_STDLIB_DIR)?;
    if !(dir.is_empty() || dir.ends_with('/')) {
        return None;
    }
    stdlib_modules().find_map(|(import, f)| (f == file).then_some(import))
}

/// `(import path, file under lib/)` of each `core:` module.
fn core_modules() -> impl Iterator<Item = (&'static str, &'static str)> {
    CORE_MODULE_PATHS
        .iter()
        .copied()
        .zip(CORE_MODULE_FILES.iter().copied())
}

/// `(import path, file under lib/)` of each stdlib module, `core:` first.
fn stdlib_modules() -> impl Iterator<Item = (&'static str, &'static str)> {
    core_modules().chain(
        BINDING_MODULE_PATHS
            .iter()
            .copied()
            .zip(BINDING_MODULE_FILES.iter().copied()),
    )
}

fn file_of(
    mut modules: impl Iterator<Item = (&'static str, &'static str)>,
    import_path: &str,
) -> Option<&'static str> {
    modules.find_map(|(import, file)| (import == import_path).then_some(file))
}

/// Always embedded: generated bytes, not source anyone edits.
pub const CORE_LIBM_WAT: &[u8] = include_bytes!("../lib/core/libm.wat");

/// The ICU4X component behind `core:icu`, in text so it reads as source
/// rather than as an opaque blob. See `wado-bundled-icu/`.
pub const CORE_ICU_WAT: &[u8] = include_bytes!("../lib/core/icu.wat");

/// Every bundled wasm asset, keyed by the path the loader assigns to
/// [`ModuleSource::Wasm`](crate::module_source::ModuleSource::Wasm).
pub const ALL_CORE_WASM_ASSETS: &[(&str, &[u8])] = &[
    ("core:libm.wat", CORE_LIBM_WAT),
    ("core:icu.wat", CORE_ICU_WAT),
];

/// A bundled wasm asset by canonical path, as the binary its text parses to,
/// once per process. A user-supplied path (`./foo.wat`) goes through
/// `CompilerHost::load_source` instead.
#[must_use]
pub fn get_stdlib_wasm_asset(import_path: &str) -> Option<&'static [u8]> {
    static BINARIES: [OnceLock<Vec<u8>>; ALL_CORE_WASM_ASSETS.len()] =
        [const { OnceLock::new() }; ALL_CORE_WASM_ASSETS.len()];
    let ((path, text), binary) = ALL_CORE_WASM_ASSETS
        .iter()
        .zip(&BINARIES)
        .find(|((path, _), _)| *path == import_path)?;
    Some(binary.get_or_init(|| {
        wat::parse_bytes(text)
            .unwrap_or_else(|e| panic!("the bundled {path} parses: {e}"))
            .into_owned()
    }))
}

/// The stdlib modules a program imports by name, the ones `wado doc`
/// documents: every top-level module but those only the compiler loads.
pub fn documented_modules() -> impl Iterator<Item = &'static str> {
    const COMPILER_ONLY: &[&str] = &["core:allocator", "core:builtin", "core:rt"];
    CORE_MODULE_PATHS
        .iter()
        .chain(BINDING_MODULE_PATHS)
        .copied()
        .filter(|path| !path.contains('/') && !COMPILER_ONLY.contains(path))
}

/// The source of a stdlib module by import path — `"core:cli"`,
/// `"wasi:filesystem/types.wado"` — or None for anything else.
#[must_use]
pub fn get_stdlib_module(import_path: &str) -> Option<&'static str> {
    all_core_modules()
        .iter()
        .chain(all_binding_modules())
        .find(|(path, _)| *path == import_path)
        .map(|(_, src)| *src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hashmap;

    #[test]
    fn a_checkout_path_names_its_stdlib_module() {
        #[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
        assert!(DEV_STDLIB_ROOT.ends_with(CHECKOUT_STDLIB_DIR.trim_end_matches('/')));
        for (path, import) in [
            ("/w/wado-compiler/lib/core/cli.wado", Some("core:cli")),
            (
                "wado-compiler/lib/wasi/cli/stdout.wado",
                Some("wasi:cli/stdout.wado"),
            ),
            ("/w/wado-compiler/lib/core/cli_test.wado", None),
            ("/w/my-wado-compiler/lib/core/cli.wado", None),
            ("/w/lib/core/cli.wado", None),
        ] {
            assert_eq!(import_path_of_checkout_path(path), import, "{path}");
        }
    }

    /// A flat package path and a sub-interface path both resolve, and each
    /// lands on the module that declares the named item.
    #[test]
    fn an_import_path_resolves_to_the_module_that_declares_its_items() {
        for (import, declaration) in [
            ("core:cli", "println"),
            ("core:prelude", "pub use"),
            ("core:prelude/numeric.wado", "impl i32"),
            ("core:kiln", "pub affine struct Request"),
            ("core:kiln", "KilnLogSink"),
            ("core:kiln/types.wado", "pub affine struct InputFile"),
            ("core:kiln/worlds.wado", "pub world Generator"),
            ("wasi:cli", "Stdout"),
            ("wasi:cli/stdout.wado", "Stdout"),
            ("wasi:filesystem", "Descriptor"),
            ("wasi:filesystem/types.wado", "Descriptor"),
            ("wasi:filesystem/preopens.wado", "Preopens"),
            ("wasi:clocks/monotonic_clock.wado", "MonotonicClock"),
            ("wasi:random/random.wado", "Random"),
            ("wasi:sockets/types.wado", "TcpSocket"),
            ("wasi:tls", "Connector"),
            ("wasi:tls/client.wado", "Connector"),
            ("wasi:webgpu", "Webgpu"),
            ("wasi:webgpu/webgpu.wado", "pub interface Webgpu"),
        ] {
            let source = get_stdlib_module(import).unwrap_or_else(|| panic!("{import}"));
            assert!(source.contains(declaration), "{import} lacks {declaration}");
        }
    }

    #[test]
    fn a_path_outside_the_tables_is_not_a_stdlib_module() {
        for import in [
            "core:unknown",
            "wasi:unknown",
            // A sub-interface path without its `.wado` extension.
            "wasi:cli/stdout",
            "wasi:filesystem/types",
            "myapp:utils",
            "https://example.com/lib.wado",
        ] {
            assert!(get_stdlib_module(import).is_none(), "{import}");
        }
    }

    /// A module that declares no identity is loaded twice when it is also the
    /// entry point, and the second one makes its types foreign to its impls.
    #[test]
    fn every_module_declares_the_identity_its_import_path_names() {
        for (import, source) in all_core_modules().iter().chain(all_binding_modules()) {
            let declaration = format!("#![stdlib(\"{import}\")]");
            assert!(
                source.contains(&declaration),
                "{import} lacks {declaration}"
            );
        }
    }

    /// The CM registry reads only [`WIT_CORE_PACKAGES`], so a generated module
    /// left out of it compiles until a call reaches WIR unresolved.
    #[test]
    fn every_module_generated_from_wit_is_in_a_wit_core_package() {
        for (import, source) in all_core_modules() {
            if source.contains("#![generated(by = \"wado-from-idl\"") {
                assert!(is_wit_core_interface(import), "{import}");
            }
        }
    }

    #[test]
    fn import_paths_are_unique() {
        let mut seen = hashmap::IndexSet::default();
        for import in CORE_MODULE_PATHS.iter().chain(BINDING_MODULE_PATHS) {
            assert!(seen.insert(*import), "duplicate import path {import}");
        }
    }

    /// A dev build serves what is on disk now, and no table entry points at a
    /// file other than the one its import path names.
    #[cfg(all(not(feature = "dist"), not(target_arch = "wasm32")))]
    #[test]
    fn a_dev_build_serves_the_file_its_import_path_names() {
        fn file_of(import: &str) -> String {
            let (package, module) = import.split_once(':').expect(import);
            let names_a_file = module.contains('/');
            if names_a_file {
                format!("{package}/{module}")
            } else {
                format!("{package}/{module}.wado")
            }
        }

        for (import, _) in all_core_modules().iter().chain(all_binding_modules()) {
            let path = std::path::Path::new(DEV_STDLIB_ROOT).join(file_of(import));
            let on_disk = std::fs::read_to_string(&path).expect(import);
            assert_eq!(
                get_stdlib_module(import).expect(import),
                on_disk,
                "{import}"
            );
        }
    }
}
