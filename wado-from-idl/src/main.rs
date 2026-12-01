//! wado-from-idl CLI

use indexmap::IndexSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;

use anyhow::{Context, Result, bail};
use lexopt::Arg::Long;
use wit_parser::{PackageId, PackageSourceMap, Resolve};

use wado_compiler::WadoHost;
use wado_from_idl::{Transformer, WadoCodeGenerator, naming::to_snake_case};

// Helper functions for lexopt argument parsing

fn exit_error(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    process::exit(1);
}

fn next_arg(parser: &mut lexopt::Parser) -> Option<lexopt::Arg<'_>> {
    match parser.next() {
        Ok(arg) => arg,
        Err(e) => exit_error(&e.to_string()),
    }
}

fn require_string(parser: &mut lexopt::Parser) -> String {
    parser
        .value()
        .unwrap_or_else(|e| exit_error(&e.to_string()))
        .to_string_lossy()
        .into_owned()
}

fn require_path(parser: &mut lexopt::Parser) -> PathBuf {
    PathBuf::from(
        parser
            .value()
            .unwrap_or_else(|e| exit_error(&e.to_string())),
    )
}

struct Cli {
    wit_dir: Option<PathBuf>,
    /// A `WebIDL` snapshot (`tools/webidl/snapshot.mjs`) to generate from.
    webidl: Option<PathBuf>,
    /// Where `--webidl` writes the JavaScript glue.
    glue_dir: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    package: Option<String>,
    package_name: String,
    package_version: String,
    skip_unstable: bool,
    /// Skip writing the package-level flat re-export file
    /// (`<pkg>.wado`). Use when the caller provides a hand-written facade.
    skip_flat_reexport: bool,
    /// Mark every generated module `#![wado_host_bound(…)]`.
    wado_host_bound: Option<WadoHost>,
}

fn print_usage() {
    eprintln!("wado-from-idl - Generate Wado standard library from IDL files (WIT, WebIDL)");
    eprintln!();
    eprintln!("Filter mode (default): Reads WIT from stdin, writes Wado to stdout.");
    eprintln!("Directory mode: Use --wit-dir and --output-dir to batch process files.");
    eprintln!(
        "WebIDL mode: Use --webidl, --output-dir and --glue-dir to generate a WebIDL module."
    );
    eprintln!();
    eprintln!("Usage: wado-from-idl [options]");
    eprintln!();
    eprintln!("Options:");
    eprintln!(
        "  --wit-dir <DIR>           Directory containing WIT files (enables directory mode)"
    );
    eprintln!(
        "  --webidl <FILE>           WebIDL snapshot JSON written by tools/webidl/snapshot.mjs"
    );
    eprintln!(
        "  --output-dir <DIR>        Output directory for generated Wado files (required with --wit-dir / --webidl)"
    );
    eprintln!(
        "  --glue-dir <DIR>          Output directory for the JavaScript glue (required with --webidl)"
    );
    eprintln!(
        "  --package <NAME>          Only generate for specific package (e.g., \"cli\", \"filesystem\")"
    );
    eprintln!("  --package-name <NAME>     Package name for filter mode (default: \"wasi\")");
    eprintln!("  --package-version <VER>   Package version for filter mode (default: \"0.0.0\")");
    eprintln!("  --skip-unstable           Skip @unstable items");
    eprintln!("  --skip-flat-reexport      Do not write the per-package flat re-export file");
    eprintln!(
        "  --wado-host-bound <HOST>  Mark each module as linked only by a `wado` host (runtime, toolchain)"
    );
    eprintln!("  --help                    Show this help message");
}

fn parse_args() -> Cli {
    let mut cli = Cli {
        wit_dir: None,
        webidl: None,
        glue_dir: None,
        output_dir: None,
        package: None,
        package_name: "wasi".to_string(),
        package_version: "0.0.0".to_string(),
        skip_unstable: false,
        skip_flat_reexport: false,
        wado_host_bound: None,
    };

    let mut parser = lexopt::Parser::from_env();

    while let Some(arg) = next_arg(&mut parser) {
        match arg {
            Long("help") => {
                print_usage();
                process::exit(0);
            }
            Long("wit-dir") => cli.wit_dir = Some(require_path(&mut parser)),
            Long("webidl") => cli.webidl = Some(require_path(&mut parser)),
            Long("glue-dir") => cli.glue_dir = Some(require_path(&mut parser)),
            Long("output-dir") => cli.output_dir = Some(require_path(&mut parser)),
            Long("package") => cli.package = Some(require_string(&mut parser)),
            Long("package-name") => cli.package_name = require_string(&mut parser),
            Long("package-version") => cli.package_version = require_string(&mut parser),
            Long("skip-unstable") => cli.skip_unstable = true,
            Long("skip-flat-reexport") => cli.skip_flat_reexport = true,
            Long("wado-host-bound") => {
                let word = require_string(&mut parser);
                cli.wado_host_bound = Some(WadoHost::from_word(&word).unwrap_or_else(|| {
                    exit_error(&format!(
                        "--wado-host-bound takes `runtime` or `toolchain`, not `{word}`"
                    ))
                }));
            }
            _ => {
                eprintln!("Error: unexpected argument");
                print_usage();
                process::exit(1);
            }
        }
    }

    cli
}

fn main() -> Result<()> {
    let cli = parse_args();

    if let Some(ref webidl) = cli.webidl {
        let output_dir = cli
            .output_dir
            .as_ref()
            .context("--output-dir is required when using --webidl")?;
        let glue_dir = cli
            .glue_dir
            .as_ref()
            .context("--glue-dir is required when using --webidl")?;
        return run_webidl_mode(webidl, output_dir, glue_dir);
    }

    if let Some(ref wit_dir) = cli.wit_dir {
        // Directory mode
        let output_dir = cli
            .output_dir
            .as_ref()
            .context("--output-dir is required when using --wit-dir")?;
        run_directory_mode(
            wit_dir,
            output_dir,
            cli.package.as_deref(),
            cli.skip_unstable,
            cli.skip_flat_reexport,
            cli.wado_host_bound,
        )
    } else {
        // Filter mode: stdin -> stdout
        run_filter_mode(
            &cli.package_name,
            &cli.package_version,
            cli.skip_unstable,
            cli.wado_host_bound,
        )
    }
}

fn run_filter_mode(
    package_name: &str,
    package_version: &str,
    skip_unstable: bool,
    wado_host_bound: Option<WadoHost>,
) -> Result<()> {
    // Read WIT from stdin
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .context("Failed to read from stdin")?;

    // Prepend package declaration if not present
    let input = if input.contains("package ") {
        input
    } else {
        format!("package {package_name}:{package_name}@{package_version};\n\n{input}")
    };

    // Parse WIT
    // Include @unstable items by default (unless --skip-unstable is specified)
    let mut resolve = Resolve {
        all_features: !skip_unstable,
        ..Default::default()
    };
    resolve
        .push_str("<stdin>", &input)
        .context("Failed to parse WIT")?;

    // Generate Wado for each interface
    let transformer = Transformer::new(&resolve);
    let mut generator = WadoCodeGenerator::new();

    for (iface_id, _iface) in &resolve.interfaces {
        let mut module = transformer
            .transform_interface(iface_id)
            .context("Failed to transform interface")?;
        module.source_files = vec!["<stdin>".to_string()];
        module.wado_host_bound = wado_host_bound;
        let code = generator.generate(&module);
        io::stdout()
            .write_all(code.as_bytes())
            .context("Failed to write to stdout")?;
    }

    Ok(())
}

fn run_directory_mode(
    wit_dir: &PathBuf,
    output_dir: &PathBuf,
    package_filter: Option<&str>,
    skip_unstable: bool,
    skip_flat_reexport: bool,
    wado_host_bound: Option<WadoHost>,
) -> Result<()> {
    // Parse WIT files from directory
    // Include @unstable items by default (unless --skip-unstable is specified)
    let mut resolve = Resolve {
        all_features: !skip_unstable,
        ..Default::default()
    };
    let (_pkg_id, source_map) = resolve
        .push_dir(wit_dir)
        .with_context(|| format!("Failed to parse WIT files from {}", wit_dir.display()))?;

    let base_dir = std::env::current_dir()?;

    let transformer = Transformer::new(&resolve);
    let mut generator = WadoCodeGenerator::new();

    // Ensure output directory exists
    fs::create_dir_all(output_dir)
        .with_context(|| format!("Failed to create directory {}", output_dir.display()))?;

    // Process each package — generate one file per interface + one worlds file per package
    for (current_pkg_id, pkg) in &resolve.packages {
        let pkg_name = &pkg.name.name;

        // Filter by package if specified
        if package_filter.is_some_and(|filter| pkg_name != filter) {
            continue;
        }

        let sources = package_sources(&source_map, current_pkg_id, &base_dir);

        let version = pkg
            .name
            .version
            .as_ref()
            .map_or_else(|| "0.0.0".to_string(), std::string::ToString::to_string);

        // Create a subdirectory for this package (e.g., wasi/filesystem/)
        let pkg_dir = output_dir.join(pkg_name.as_str());
        fs::create_dir_all(&pkg_dir)
            .with_context(|| format!("Failed to create directory {}", pkg_dir.display()))?;

        // Process all interfaces — one sub-file each, and collect re-export info for flat file
        // flat_reexports: iface_name → list of public names
        let mut flat_reexports: Vec<(String, Vec<String>)> = Vec::new();

        for (iface_name, iface_id) in &pkg.interfaces {
            let mut module = transformer
                .transform_interface(*iface_id)
                .with_context(|| format!("Failed to transform interface {iface_name}"))?;

            // Skip empty interfaces
            if module.types.is_empty()
                && module.resources.is_empty()
                && module.interfaces.is_empty()
                && module.imports.is_empty()
            {
                continue;
            }

            module.source_files.clone_from(&sources);
            module.package_name.clone_from(&version);
            module.wado_host_bound = wado_host_bound;

            let names = module.public_names();
            if !names.is_empty() {
                flat_reexports.push((iface_name.clone(), names));
            }

            // Write per-interface file. WIT kebab-case interface names
            // are converted to Wado's snake_case filename convention
            // (e.g. `insecure-seed` -> `insecure_seed.wado`).
            let file_stem = to_snake_case(iface_name);
            module.stdlib_identity = stdlib_identity_for(
                &pkg.name.namespace,
                pkg_name,
                Some(&format!("{file_stem}.wado")),
            );
            let code = generator.generate(&module);

            let output_path = pkg_dir.join(format!("{file_stem}.wado"));
            fs::write(&output_path, code)
                .with_context(|| format!("Failed to write {}", output_path.display()))?;

            eprintln!("Generated: {}", output_path.display());
        }

        // Emit worlds file aggregating every world in this package
        let mut worlds_module = wado_from_idl::WadoModule::new(pkg_name.clone(), version.clone());

        for (world_name, world_id) in &pkg.worlds {
            let world = transformer
                .transform_world(*world_id)
                .with_context(|| format!("Failed to transform world {world_name}"))?;
            worlds_module.worlds.push(world);
        }

        if !worlds_module.worlds.is_empty() {
            worlds_module.source_files = sources;
            worlds_module.wado_host_bound = wado_host_bound;
            worlds_module.stdlib_identity =
                stdlib_identity_for(&pkg.name.namespace, pkg_name, Some("worlds.wado"));

            let code = generator.generate(&worlds_module);

            let output_path = pkg_dir.join("worlds.wado");
            fs::write(&output_path, code)
                .with_context(|| format!("Failed to write {}", output_path.display()))?;

            eprintln!("Generated: {}", output_path.display());

            let world_names: Vec<String> = worlds_module
                .worlds
                .iter()
                .map(|w| w.name.clone())
                .collect();
            flat_reexports.push(("worlds".to_string(), world_names));
        }

        // A facade is the module `ns:pkg`, which exists only for a registered
        // stdlib package: a wrapper such as `wasmtime:wasi-http` gets none.
        let registered = stdlib_identity_for(&pkg.name.namespace, pkg_name, None).is_some();
        if !flat_reexports.is_empty() && !skip_flat_reexport && registered {
            reject_world_name_clash(pkg_name, &flat_reexports)?;
            write_flat_reexport_file(output_dir, &pkg.name.namespace, pkg_name, &flat_reexports)?;
        }
    }

    Ok(())
}

/// Generate `<output-dir>/<module>.wado` and `<glue-dir>/<module>.js` from a
/// `WebIDL` snapshot.
fn run_webidl_mode(snapshot_path: &Path, output_dir: &Path, glue_dir: &Path) -> Result<()> {
    let json = fs::read_to_string(snapshot_path)
        .with_context(|| format!("Failed to read {}", snapshot_path.display()))?;
    let snapshot: wado_from_idl::webidl::Snapshot = serde_json::from_str(&json)
        .with_context(|| format!("Failed to parse {}", snapshot_path.display()))?;
    let source = relative_to_cwd(snapshot_path)?;
    let generated = wado_from_idl::webidl::generate(&snapshot, &source)?;

    let outputs = [
        (output_dir, "wado", &generated.wado),
        (glue_dir, "js", &generated.glue),
    ];
    for (dir, extension, code) in outputs {
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create directory {}", dir.display()))?;
        let path = dir.join(format!("{}.{extension}", snapshot.module));
        fs::write(&path, code).with_context(|| format!("Failed to write {}", path.display()))?;
        eprintln!("Generated: {}", path.display());
    }
    for line in &generated.skipped {
        eprintln!("Skipped: {line}");
    }
    println!(
        "{} functions bound; not bound:\n{}",
        generated.bound,
        wado_from_idl::webidl::skip_table(&generated.skipped)
    );
    Ok(())
}

/// Fail when a world shares its name with an interface item, since the facade
/// would re-export both under that one name.
fn reject_world_name_clash(pkg_name: &str, flat_reexports: &[(String, Vec<String>)]) -> Result<()> {
    let (worlds, items) = flat_reexports
        .iter()
        .partition::<Vec<_>, _>(|(module, _)| module == "worlds");
    if let Some(clash) = worlds
        .iter()
        .flat_map(|(_, names)| names)
        .find(|world| items.iter().any(|(_, names)| names.contains(*world)))
    {
        bail!("world `{clash}` in package {pkg_name} shares its name with an interface item");
    }
    Ok(())
}

/// Generate a flat package-level re-exporting file (e.g., wasi/filesystem.wado).
/// Re-exports every type from the sub-interface files and every world from
/// `worlds.wado`, so consumers import a single module (`wasi:filesystem`)
/// rather than individual sub-interfaces.
fn write_flat_reexport_file(
    output_dir: &Path,
    namespace: &str,
    pkg_name: &str,
    flat_reexports: &[(String, Vec<String>)],
) -> Result<()> {
    use std::fmt::Write;

    let mut flat_code = String::new();
    flat_code.push_str("#![generated(by = \"wado-from-idl\")]\n");
    // The package-level facade (e.g. `wasi/cli.wado`) is reachable as the
    // bundled module `wasi:cli` (no `.wado` suffix). Pin its identity so the
    // loader resolves an editor-opened facade to the same `ModuleSource` that
    // the rest of the compile uses.
    if let Some(identity) = stdlib_identity_for(namespace, pkg_name, None) {
        flat_code.push_str(&format!("#![stdlib(\"{identity}\")]\n"));
    }
    flat_code.push('\n');

    let mut exported_names: IndexSet<String> = IndexSet::new();
    for (iface_name, names) in flat_reexports {
        let new_names: Vec<&String> = names
            .iter()
            .filter(|n| !exported_names.contains(*n))
            .collect();
        if new_names.is_empty() {
            continue;
        }
        let names_str = new_names
            .iter()
            .map(|n| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let file_stem = to_snake_case(iface_name);
        writeln!(
            flat_code,
            "pub use {{ {names_str} }} from \"{namespace}:{pkg_name}/{file_stem}.wado\";"
        )
        .unwrap();
        for n in new_names {
            exported_names.insert(n.clone());
        }
    }

    let output_path = output_dir.join(format!("{pkg_name}.wado"));
    fs::write(&output_path, flat_code)
        .with_context(|| format!("Failed to write {}", output_path.display()))?;
    eprintln!("Generated: {}", output_path.display());
    Ok(())
}

/// Build the `#![stdlib("...")]` identity string for a generated file, `None`
/// outside the bundled stdlib namespaces (`core:` / `wasi:`) — a wrapper
/// package is never registered, and the loader rejects an unregistered identity.
fn stdlib_identity_for(namespace: &str, pkg_name: &str, file: Option<&str>) -> Option<String> {
    if namespace != "wasi" && namespace != "core" {
        return None;
    }
    Some(match file {
        Some(file) => format!("{namespace}:{pkg_name}/{file}"),
        None => format!("{namespace}:{pkg_name}"),
    })
}

/// `path` as the generated header names it: relative to the working directory
/// when under it.
fn relative_to_cwd(path: &Path) -> Result<String> {
    Ok(relative_to(path, &std::env::current_dir()?))
}

fn relative_to(path: &Path, base_dir: &Path) -> String {
    path.trim_prefix(base_dir).display().to_string()
}

fn package_sources(
    source_map: &PackageSourceMap,
    pkg_id: PackageId,
    base_dir: &Path,
) -> Vec<String> {
    let Some(paths) = source_map.package_paths(pkg_id) else {
        return Vec::new();
    };
    let mut out: Vec<String> = paths.map(|p| relative_to(p, base_dir)).collect();
    out.sort();
    out.dedup();
    out
}
