//! Marl, the Markdown parser `wado` runs: its `format` gives `wado doc`'s
//! Markdown its final layout, and its `fenced_code_blocks` reads the blocks
//! `wado test` holds to the files they quote and a rename edits.
//!
//! `wado` compiles Marl from source on first use and caches the component in
//! one file, keyed by the compiler and the sources, never beside the files it
//! documents. A self-contained build (the `dist` feature) embeds the sources
//! and caches in the user cache. Any other reads the checkout's sources, as it
//! does the stdlib, and caches in cargo's profile directory, so each profile
//! keeps its own and `cargo clean` removes it.

use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};
use wasmtime::component::{
    Component, ComponentExportIndex, ComponentType, InstancePre, Lift, Linker, ResourceTable,
    TypedFunc,
};
use wasmtime::{Engine, OptLevel as CraneliftOptLevel};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::p3::bindings::cli::stderr;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use wado_compiler::{CompilerOptions, InMemoryCompilerHost, OptLevel};
use wado_host::atomic_write::write_atomic;
use wado_host::engine::{default_config, guest_store};
use wado_host::fingerprint::hash_field;
use wado_host::random;
use wado_lsp::host::install_dev_stdlib;
use wado_lsp::markdown::FencedBlock;

use crate::COMPILER_STACK_SIZE;
use crate::cache::user_cache_dir;
use crate::compile::render_error_diagnostics;
use crate::fingerprint::compiler_digest;
use wado_host::sync::current_thread_runtime;

/// The checkout's Marl sources, which a build without `dist` reads.
#[cfg(any(test, not(feature = "dist")))]
const MARL_SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../package-marl/src");

macro_rules! embedded_marl {
    ($($name:literal),* $(,)?) => {
        #[cfg(test)]
        const EMBEDDED: &[&str] = &[$($name),*];

        /// Every `.wado` file of `package-marl/src`, as `("name.wado", source)`.
        #[cfg(feature = "dist")]
        fn sources() -> &'static [(&'static str, &'static str)] {
            &[$(($name, include_str!(concat!("../../package-marl/src/", $name)))),*]
        }
    };
}

/// Every `.wado` file of [`MARL_SRC`], read once per process, so an edit to
/// Marl needs no rebuild and a new file no list.
#[cfg(not(feature = "dist"))]
fn sources() -> &'static [(&'static str, &'static str)] {
    static SOURCES: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        fn read<T>(e: std::io::Error) -> T {
            panic!("reading Marl at {MARL_SRC}: {e}")
        }
        let mut sources: Vec<(&'static str, &'static str)> = std::fs::read_dir(MARL_SRC)
            .unwrap_or_else(read)
            .map(|entry| entry.unwrap_or_else(read).path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "wado"))
            .map(|path| {
                let name = path.file_name().unwrap().display().to_string();
                let source = std::fs::read_to_string(&path).unwrap_or_else(read);
                (String::leak(name) as &str, String::leak(source) as &str)
            })
            .collect();
        sources.sort_unstable();
        sources
    })
}

embedded_marl![
    "code_blocks.wado",
    "fmt_ast.wado",
    "fmt_html.wado",
    "fmt_links.wado",
    "fmt_parse_block.wado",
    "fmt_parse_inline.wado",
    "fmt_print.wado",
    "fmt_slug.wado",
    "format.wado",
    "html.wado",
    "lib.wado",
    "main.wado",
    "str_cursor.wado",
    "toolchain.wado",
    "unicode_width.wado",
];

const ENTRY: &str = "toolchain.wado";

/// The library interface the component exports its functions in.
const INTERFACE: &str = "wado-lang:marl/marl@0.0.0";

/// Formats `markdown` as Marl's canonical layout.
#[must_use]
pub fn format(markdown: &str) -> String {
    call("format", markdown)
}

/// Every fenced code block of `markdown`, in source order.
#[must_use]
pub fn fenced_blocks(markdown: &str) -> Vec<FencedBlock> {
    // A fence opens with three of either, so a document with neither has no
    // block, and needs no Marl compiled to say so.
    if !markdown.contains("```") && !markdown.contains("~~~") {
        return Vec::new();
    }
    call::<Vec<FencedCode>>("fenced-code-blocks", markdown)
        .into_iter()
        .map(|block| FencedBlock {
            lang: block.tag,
            line: index(block.line),
            code: block.code,
            code_offsets: block.code_offsets.into_iter().map(index).collect(),
            comment_before: block.comment_before,
        })
        .collect()
}

/// Marl's `FencedCode`, as its interface spells it.
#[derive(ComponentType, Lift)]
#[component(record)]
struct FencedCode {
    tag: String,
    code: String,
    #[component(name = "code-offsets")]
    code_offsets: Vec<i32>,
    line: i32,
    #[component(name = "comment-before")]
    comment_before: Option<String>,
}

fn index(n: i32) -> usize {
    usize::try_from(n).expect("Marl counts from the start of the document")
}

/// What Marl's `function` answers for `markdown`.
fn call<T>(function: &str, markdown: &str) -> T
where
    T: ComponentType + Lift + Send + Sync + 'static,
{
    // A thread of its own: compiling Marl takes the compiler's stack, and the
    // call blocks on a runtime, which a caller already inside one cannot.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("marl".to_string())
            .stack_size(COMPILER_STACK_SIZE)
            .spawn_scoped(scope, || {
                let marl = MARL.get_or_init(Marl::load);
                current_thread_runtime().block_on(marl.call(function, markdown))
            })
            .expect("spawning the Marl thread")
            .join()
            .unwrap_or_else(|panic| resume_unwind(panic))
    })
}

static MARL: OnceLock<Marl> = OnceLock::new();

struct Marl {
    engine: Engine,
    component: Component,
    interface: ComponentExportIndex,
    pre: InstancePre<Guest>,
}

impl Marl {
    fn load() -> Self {
        let engine = Engine::new(&default_config(CraneliftOptLevel::Speed))
            .unwrap_or_else(|e| panic!("wasmtime rejected the default configuration: {e:#}"));
        let component = load_component(&engine);
        let interface = component
            .get_export_index(None, INTERFACE)
            .expect("the bundled Marl exports its interface");
        let mut linker = Linker::new(&engine);
        stderr::add_to_linker::<_, WasiCli>(&mut linker, Guest::cli)
            .expect("linking wasi:cli/stderr");
        random::add_to_linker(&mut linker).expect("linking wasi:random");
        let pre = linker
            .instantiate_pre(&component)
            .unwrap_or_else(|e| panic!("the bundled Marl imports what is linked: {e:#}"));
        Self {
            engine,
            component,
            interface,
            pre,
        }
    }

    async fn call<T>(&self, function: &str, markdown: &str) -> T
    where
        T: ComponentType + Lift + Send + Sync + 'static,
    {
        let export = self
            .component
            .get_export_index(Some(&self.interface), function)
            .unwrap_or_else(|| panic!("the bundled Marl exports `{function}`"));
        let mut builder = WasiCtx::builder();
        random::fixed_seed(&mut builder, 0);
        builder.inherit_stderr();
        let mut store = guest_store(
            &self.engine,
            Guest {
                ctx: builder.build(),
                table: ResourceTable::new(),
            },
        );
        let instance = self
            .pre
            .instantiate_async(&mut store)
            .await
            .unwrap_or_else(|e| panic!("instantiating the bundled Marl: {e:#}"));
        let func: TypedFunc<(String,), (T,)> = instance
            .get_typed_func(&mut store, export)
            .unwrap_or_else(|e| panic!("`{function}` has another signature: {e:#}"));
        let (answer,) = func
            .call_async(&mut store, (markdown.to_string(),))
            .await
            .unwrap_or_else(|e| panic!("the bundled Marl failed in `{function}`: {e:#}"));
        answer
    }
}

fn load_component(engine: &Engine) -> Component {
    let Some(path) = cache_path() else {
        return compile_component(engine);
    };
    let key = cache_key();
    if let Ok(cached) = std::fs::read(&path)
        && let Some(serialized) = cached.strip_prefix(key.as_slice())
        // SAFETY: the key proves this binary serialized it, into a directory
        // of the user's own; wasmtime still refuses an incompatible engine's.
        && let Ok(component) = unsafe { Component::deserialize(engine, serialized) }
    {
        return component;
    }
    let component = compile_component(engine);
    let serialized = component
        .serialize()
        .unwrap_or_else(|e| panic!("serializing the bundled Marl: {e:#}"));
    // One file, replaced on a miss, so stale entries never pile up. Losing it
    // only costs the next run a compile.
    let _ = write_atomic(&path, &[key.as_slice(), &serialized].concat());
    component
}

/// What the compiled component depends on: this compiler and these sources.
fn cache_key() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(compiler_digest());
    for (name, source) in sources() {
        hash_field(&mut hasher, name.as_bytes());
        hash_field(&mut hasher, source.as_bytes());
    }
    hasher.finalize().into()
}

fn cache_path() -> Option<PathBuf> {
    let dir = if cfg!(feature = "dist") {
        user_cache_dir()
    } else {
        cargo_profile_dir().or_else(user_cache_dir)
    };
    dir.map(|dir| dir.join("marl.cwasm"))
}

/// The cargo profile directory (`target/debug`) the running binary was built
/// into, which cargo marks with its `.cargo-lock`; `None` for a binary copied
/// out of it, which caches as a distributed one does.
fn cargo_profile_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .find(|dir| dir.join(".cargo-lock").is_file())
        .map(Path::to_path_buf)
}

fn compile_component(engine: &Engine) -> Component {
    install_dev_stdlib();
    let entry = sources()
        .iter()
        .find(|(name, _)| *name == ENTRY)
        .map(|(_, source)| *source)
        .expect("Marl has a format.wado");
    let host = InMemoryCompilerHost::with_files(sources());
    let options = CompilerOptions {
        opt_level: OptLevel::O2,
        lib_world: Some(INTERFACE.to_string()),
        ..CompilerOptions::default()
    };
    let compiled = current_thread_runtime()
        .block_on(wado_compiler::compile_with_options(
            entry,
            &host,
            Some(ENTRY),
            options,
        ))
        .unwrap_or_else(|_| {
            panic!(
                "the bundled Marl failed to compile:\n{}",
                render_error_diagnostics(&host.diagnostics())
                    .expect("a failed compile reports an error")
            )
        });
    Component::new(engine, &compiled.wasm)
        .unwrap_or_else(|e| panic!("wasmtime rejected the bundled Marl: {e:#}"))
}

/// The store data of a Marl instance.
struct Guest {
    ctx: WasiCtx,
    table: ResourceTable,
}

impl WasiView for Guest {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_markdown() {
        assert_eq!(format("# Title\n* a\n* b\n"), "# Title\n\n- a\n- b\n");
    }

    #[test]
    fn reads_fenced_blocks() {
        let text = "é\n\n    ```wado\n    shown();\n    ```\n\n-   <!-- x -->\n\n    ```wado title\n    f();\n    ```\n";
        assert_eq!(
            fenced_blocks(text),
            [FencedBlock {
                lang: "wado".to_string(),
                line: 9,
                code: "f();\n".to_string(),
                code_offsets: vec![text.find("f();").unwrap()],
                comment_before: Some(" x ".to_string()),
            }]
        );
        assert_eq!(fenced_blocks("# No block\n"), []);
    }

    #[cfg(not(feature = "dist"))]
    #[test]
    fn a_build_from_cargo_caches_in_its_profile_directory() {
        assert_eq!(format("x\n"), "x\n");
        let path = cache_path().expect("a test binary has somewhere to cache");
        assert!(path.is_file(), "{} was not written", path.display());
        let profile = cargo_profile_dir().expect("a test binary runs from its profile directory");
        assert!(path.starts_with(&profile), "{}", path.display());
    }

    #[test]
    fn dist_embeds_every_marl_file() {
        let mut on_disk: Vec<String> = std::fs::read_dir(MARL_SRC)
            .expect("reading package-marl/src")
            .map(|entry| entry.expect("listing package-marl/src").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "wado"))
            .map(|path| path.file_name().unwrap().display().to_string())
            .collect();
        on_disk.sort();
        assert_eq!(
            EMBEDDED, on_disk,
            "embedded_marl! must list package-marl/src, sorted"
        );
    }
}
