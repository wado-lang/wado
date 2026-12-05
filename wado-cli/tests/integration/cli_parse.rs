//! In-process CLI argument parsing tests.
//!
//! Tests `parse_args` functions directly without spawning processes,
//! using `lexopt::Parser::from_args` to construct parsers from argument slices.

use std::assert_matches;

use lexopt::Parser;
use wado_cli::args::CliExit;
use wado_cli::build;
use wado_cli::check;
use wado_cli::compile::{self, OutputFormat};
use wado_cli::knobs::OptLevel;
use wado_cli::lsp;
use wado_cli::test::TestGrants;

/// Assert that a `Result<T, CliExit>` is an error with exit code 1
/// and the message contains the given substring.
fn assert_err<T>(result: Result<T, CliExit>, expected: &str) {
    match result {
        Ok(_) => panic!("expected CliExit error, but got Ok"),
        Err(err) => {
            assert_eq!(
                err.exit_code, 1,
                "expected exit_code 1, got {}",
                err.exit_code
            );
            assert!(
                err.message.contains(expected),
                "expected message to contain {expected:?}, got {:?}",
                err.message
            );
        }
    }
}

/// Assert that a `Result<T, CliExit>` is a help exit (exit code 0)
/// and the message contains the given substring.
fn assert_help<T>(result: Result<T, CliExit>, expected: &str) {
    match result {
        Ok(_) => panic!("expected CliExit help, but got Ok"),
        Err(err) => {
            assert_eq!(
                err.exit_code, 0,
                "expected exit_code 0, got {}",
                err.exit_code
            );
            assert!(
                err.message.contains(expected),
                "expected message to contain {expected:?}, got {:?}",
                err.message
            );
        }
    }
}

// ---- compile ----

#[test]
fn compile_basic() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.output, None);
    assert_eq!(opts.format, None);
    assert_eq!(opts.knobs.opt_level, OptLevel::O2); // default
    assert!(!opts.wat_to_stdout);
    assert!(!opts.knobs.skip_validation);
}

#[test]
fn compile_with_output() {
    let parser = Parser::from_args(&["-o", "out.wasm", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.output, Some("out.wasm".to_string()));
}

#[test]
fn compile_format_wat() {
    let parser = Parser::from_args(&["--format", "wat", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.format, Some(OutputFormat::Wat));
}

#[test]
fn compile_format_wasm() {
    let parser = Parser::from_args(&["--format", "wasm", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.format, Some(OutputFormat::Wasm));
}

#[test]
fn compile_wat_to_stdout() {
    let parser = Parser::from_args(&["--wat-to-stdout", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert!(opts.wat_to_stdout);
}

#[test]
fn compile_opt_levels() {
    for (arg, expected) in [
        ("-O0", OptLevel::O0),
        ("-O1", OptLevel::O1),
        ("-O2", OptLevel::O2),
        ("-O3", OptLevel::O3),
        ("-Os", OptLevel::Os),
    ] {
        let parser = Parser::from_args(&[arg, "input.wado"]);
        let opts = compile::parse_args(parser).unwrap();
        assert_eq!(opts.knobs.opt_level, expected, "failed for {arg}");
    }
}

#[test]
fn compile_no_validate() {
    let parser = Parser::from_args(&["--no-validate", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert!(opts.knobs.skip_validation);
}

#[test]
fn compile_world() {
    let parser = Parser::from_args(&["--world", "test", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.target_world, Some("test".to_string()));
}

#[test]
fn check_world() {
    let parser = Parser::from_args(&["--world", "test", "input.wado"]);
    let opts = check::parse_args(parser).unwrap();
    assert_eq!(opts.target_world, Some("test".to_string()));
}

#[test]
fn check_world_defaults_to_none() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = check::parse_args(parser).unwrap();
    assert_eq!(opts.target_world, None);
}

#[test]
fn build_lib_and_world_mutually_exclusive() {
    let parser = Parser::from_args(&["--lib", "--world", "wasi:cli/command"]);
    assert_err(build::parse_args(parser), "mutually exclusive");
}

#[test]
fn build_embed_metadata_flags_mutually_exclusive() {
    let parser = Parser::from_args(&["--no-embed-metadata", "--embed-metadata"]);
    assert_err(build::parse_args(parser), "mutually exclusive");
}

#[test]
fn build_named_input_needs_an_output() {
    for args in [["main.wado"].as_slice(), &["main.wado", "-o", "out.wasm"]] {
        assert_err(build::parse_args(Parser::from_args(args)), "`-o -`");
    }
}

#[test]
fn build_embed_entry_needs_a_driver_build() {
    let parser = Parser::from_args(&["--embed-entry"]);
    assert_err(build::parse_args(parser), "`--embed-entry`");
}

#[test]
fn build_to_stdout_builds_no_library() {
    let parser = Parser::from_args(&["--lib", "-o", "-"]);
    assert_err(build::parse_args(parser), "`--lib`");
}

#[test]
fn build_to_stdout_embeds_as_wado_run_does() {
    let parser = Parser::from_args(&["--no-embed-wit", "-o", "-"]);
    assert_err(build::parse_args(parser), "`--embed-wit`");
}

#[test]
fn build_to_stdout_builds_a_world_wado_runs() {
    let parser = Parser::from_args(&["--world", "acme:app/custom", "-o", "-"]);
    assert_err(build::parse_args(parser), "acme:app/custom");
}

#[test]
fn compile_requires_a_file() {
    // `compile` is the file primitive; no argument is an error pointing at build.
    let parser = Parser::from_args(&[] as &[&str]);
    assert_err(compile::parse_args(parser), "no input file specified");
}

#[test]
fn compile_rejects_directory() {
    // A directory argument is a project build — `wado build`, not `compile`.
    let dir = std::env::temp_dir();
    let parser = Parser::from_args(&[dir.to_str().unwrap()]);
    assert_err(compile::parse_args(parser), "not a directory");
}

#[test]
fn compile_log_level() {
    let parser = Parser::from_args(&["--log-level", "debug", "input.wado"]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Debug);
}

#[test]
fn compile_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(compile::parse_args(parser), "Usage: wado compile");
}

#[test]
fn compile_unknown_option() {
    let parser = Parser::from_args(&["--unknown", "input.wado"]);
    assert_err(compile::parse_args(parser), "invalid option");
}

#[test]
fn compile_invalid_format() {
    let parser = Parser::from_args(&["--format", "invalid", "input.wado"]);
    assert_err(compile::parse_args(parser), "unknown format");
}

#[test]
fn compile_invalid_opt_level() {
    let parser = Parser::from_args(&["-Ox", "input.wado"]);
    assert_err(compile::parse_args(parser), "unknown optimization level");
}

#[test]
fn compile_invalid_log_level() {
    let parser = Parser::from_args(&["--log-level", "invalid", "input.wado"]);
    assert_err(compile::parse_args(parser), "unknown log level");
}

#[test]
fn compile_multiple_inputs() {
    let parser = Parser::from_args(&["a.wado", "b.wado"]);
    assert_err(compile::parse_args(parser), "multiple input files");
}

#[test]
fn compile_all_options() {
    let parser = Parser::from_args(&[
        "-o",
        "out.wat",
        "--format",
        "wat",
        "-O3",
        "--log-level",
        "warn",
        "--world",
        "wasi:http/service",
        "--no-validate",
        "input.wado",
    ]);
    let opts = compile::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.output, Some("out.wat".to_string()));
    assert_eq!(opts.format, Some(OutputFormat::Wat));
    assert_eq!(opts.knobs.opt_level, OptLevel::O3);
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Warn);
    assert_eq!(opts.target_world, Some("wasi:http/service".to_string()));
    assert!(opts.knobs.skip_validation);
}

// ---- run ----

#[test]
fn run_basic() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.knobs.opt_level, OptLevel::O1);
    // Default: current dir is preopened
    assert_eq!(
        opts.preopened_dirs,
        vec![(".".to_string(), ".".to_string())]
    );
    assert!(opts.program_args.is_empty(), "{:?}", opts.program_args);
}

#[test]
fn run_with_dir() {
    let parser = Parser::from_args(&["--dir", "/tmp::/guest", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    // --dir overrides default
    assert_eq!(
        opts.preopened_dirs,
        vec![("/tmp".to_string(), "/guest".to_string())]
    );
}

#[test]
fn run_gc_heap_initial_defaults() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(
        opts.runtime.gc_heap_initial_size,
        wado_host::engine::DEFAULT_GC_HEAP_INITIAL_SIZE
    );
}

#[test]
fn run_gc_heap_initial_suffixes() {
    for (spec, expected) in [
        ("512m", 512u64 << 20),
        ("1g", 1 << 30),
        ("64K", 64 << 10),
        ("1048576", 1 << 20),
    ] {
        let parser = Parser::from_args(&["--gc-heap-initial", spec, "input.wado"]);
        let opts = wado_cli::run::parse_args(parser).unwrap();
        assert_eq!(
            opts.runtime.gc_heap_initial_size, expected,
            "parsing {spec}"
        );
    }
}

#[test]
fn run_gc_heap_initial_rejects_nonsense() {
    let parser = Parser::from_args(&["--gc-heap-initial", "lots", "input.wado"]);
    assert_err(
        wado_cli::run::parse_args(parser),
        "--gc-heap-initial: invalid size 'lots'",
    );
}

#[test]
fn run_max_memory_rejects_nonsense_naming_itself() {
    let parser = Parser::from_args(&["--max-memory", "lots", "input.wado"]);
    assert_err(
        wado_cli::run::parse_args(parser),
        "--max-memory: invalid size 'lots'",
    );
}

/// A suffix multiplies, so a value that fits `u64` on its own need not fit
/// once scaled. Silently wrapping it would start the guest with no heap.
#[test]
fn run_gc_heap_initial_rejects_overflow() {
    let parser = Parser::from_args(&["--gc-heap-initial", "17179869184g", "input.wado"]);
    assert_err(wado_cli::run::parse_args(parser), "does not fit in 64 bits");
}

#[test]
fn run_function_alignment_defaults_to_cranelifts() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.runtime.function_alignment, None);
}

#[test]
fn run_function_alignment_takes_a_power_of_two() {
    let parser = Parser::from_args(&["--function-alignment", "64", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.runtime.function_alignment, Some(64));
    let parser = Parser::from_args(&["--function-alignment", "48", "input.wado"]);
    assert_err(wado_cli::run::parse_args(parser), "a power of two");
}

#[test]
fn run_no_dir() {
    let parser = Parser::from_args(&["--no-dir", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert!(opts.preopened_dirs.is_empty(), "{:?}", opts.preopened_dirs);
}

#[test]
fn run_program_args() {
    let parser = Parser::from_args(&["input.wado", "arg1", "arg2"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.program_args, vec!["arg1", "arg2"]);
}

/// `--` ends `wado run`'s own options, so the guest never sees it. A guest
/// reading its first positional as a subcommand would read `--` as the name.
#[test]
fn run_program_args_after_separator() {
    let parser = Parser::from_args(&["input.wado", "--", "gen", "--output", "out.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.program_args, vec!["gen", "--output", "out.wado"]);
}

/// Only the first is the separator; a second belongs to the guest.
#[test]
fn run_program_args_keep_second_separator() {
    let parser = Parser::from_args(&["input.wado", "--", "--", "arg"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.program_args, vec!["--", "arg"]);
}

/// A `--` ahead of the input has already ended `wado run`'s options, so the one
/// after it is the guest's own.
#[test]
fn run_program_args_separator_before_input() {
    let parser = Parser::from_args(&["--", "input.wado", "--", "arg"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.program_args, vec!["--", "arg"]);
}

#[test]
fn run_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(wado_cli::run::parse_args(parser), "Usage: wado run");
}

#[test]
fn run_no_input() {
    // Same situation as compile_no_input: repo-root wado.toml has no
    // `[world]."wasi:cli/command"`, and the resolver surfaces that.
    let parser = Parser::from_args::<&[&str]>(&[]);
    assert_err(
        wado_cli::run::parse_args(parser),
        "wado.toml found but [world].\"wasi:cli/command\" is not set",
    );
}

#[test]
fn run_unknown_option() {
    let parser = Parser::from_args(&["--unknown", "input.wado"]);
    assert_err(wado_cli::run::parse_args(parser), "invalid option");
}

#[test]
fn run_opt_level() {
    let parser = Parser::from_args(&["-O3", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.opt_level, OptLevel::O3);
}

#[test]
fn run_log_level() {
    let parser = Parser::from_args(&["--log-level", "error", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Error);
}

#[test]
fn run_profile_guest() {
    let parser = Parser::from_args(&["--profile", "guest", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_matches!(opts.profile, wado_cli::runtime::ProfileMode::Guest(_));
}

#[test]
fn run_profile_invalid() {
    let parser = Parser::from_args(&["--profile", "unknown", "input.wado"]);
    assert_err(wado_cli::run::parse_args(parser), "unknown profile mode");
}

#[test]
fn run_allocator() {
    let parser = Parser::from_args(&["--allocator", "freelist", "input.wado"]);
    let opts = wado_cli::run::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.allocator, Some("freelist".to_string()));
}

// ---- serve ----

#[test]
fn serve_basic() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.input, "input.wado");
    assert_eq!(opts.addr, "0.0.0.0:8080");
    assert_eq!(opts.knobs.opt_level, OptLevel::O1);
}

#[test]
fn serve_custom_addr() {
    let parser = Parser::from_args(&["--addr", "127.0.0.1:3000", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.addr, "127.0.0.1:3000");
}

#[test]
fn serve_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(wado_cli::serve::parse_args(parser), "Usage: wado serve");
}

#[test]
fn serve_help_explains_http_versions() {
    let parser = Parser::from_args(&["--help"]);
    let Err(err) = wado_cli::serve::parse_args(parser) else {
        panic!("expected help exit");
    };
    for fragment in ["HTTP/1.1", "h2c", "`Trailer` header", "`TE: trailers`"] {
        assert!(
            err.message.contains(fragment),
            "expected help to contain {fragment:?}, got {:?}",
            err.message
        );
    }
}

#[test]
fn serve_no_input() {
    // `wado serve` resolves the entry point against `[world]."wasi:http/service"`;
    // the repo-root wado.toml is missing that, so the resolver emits the
    // more specific error.
    let parser = Parser::from_args::<&[&str]>(&[]);
    assert_err(
        wado_cli::serve::parse_args(parser),
        "wado.toml found but [world].\"wasi:http/service\" is not set",
    );
}

#[test]
fn serve_opt_level() {
    let parser = Parser::from_args(&["-Os", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.opt_level, OptLevel::Os);
}

#[test]
fn serve_log_level() {
    let parser = Parser::from_args(&["--log-level", "warn", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Warn);
}

#[test]
fn serve_allocator() {
    let parser = Parser::from_args(&["--allocator", "debug", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.allocator, Some("debug".to_string()));
}

#[test]
fn serve_dir() {
    // Unlike `run`, `serve` defaults to NO preopens — explicit --dir is the
    // only way to grant filesystem access.
    let parser = Parser::from_args(&["--dir", "/tmp::/guest", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(
        opts.preopened_dirs,
        vec![("/tmp".to_string(), "/guest".to_string())]
    );
}

#[test]
fn serve_no_dir_default() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert!(opts.preopened_dirs.is_empty(), "{:?}", opts.preopened_dirs);
}

#[test]
fn serve_workers_and_max_concurrency() {
    let parser = Parser::from_args(&["--workers", "4", "--max-concurrency", "64", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.workers, Some(4));
    assert_eq!(opts.max_concurrency, Some(64));
}

#[test]
fn serve_max_concurrency_default_is_deferred_to_run() {
    // The per-worker default needs the worker count, which `run` settles
    // against the host's CPU count.
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.max_concurrency, None);
}

#[test]
fn serve_accepts_workers_above_the_derived_max_concurrency() {
    // The derived bound scales with the worker count, so no worker count
    // conflicts with it.
    let parser = Parser::from_args(&["--workers", "2048", "input.wado"]);
    let opts = wado_cli::serve::parse_args(parser).unwrap();
    assert_eq!(opts.workers, Some(2048));
}

#[test]
fn serve_rejects_workers_above_max_concurrency() {
    let parser = Parser::from_args(&["--workers", "65", "--max-concurrency", "64", "input.wado"]);
    assert_err(
        wado_cli::serve::parse_args(parser),
        "--workers (65) must not exceed --max-concurrency (64)",
    );
}

#[test]
fn serve_rejects_workers_above_u32() {
    let parser = Parser::from_args(&["--workers", "4294967296", "input.wado"]);
    assert_err(
        wado_cli::serve::parse_args(parser),
        "--workers value is too large",
    );
}

#[test]
fn serve_rejects_max_concurrency_above_u32() {
    let parser = Parser::from_args(&["--max-concurrency", "4294967296", "input.wado"]);
    assert_err(
        wado_cli::serve::parse_args(parser),
        "--max-concurrency value is too large",
    );
}

#[test]
fn serve_rejects_no_dir() {
    // `serve` deliberately omits `--no-dir`: the default is already no
    // preopens, so the flag would be a misleading no-op. Confirm parsing
    // fails rather than silently accepting it.
    let parser = Parser::from_args(&["--no-dir", "input.wado"]);
    assert_err(wado_cli::serve::parse_args(parser), "invalid option");
}

// ---- test ----

/// The runtime knobs are one list, so every subcommand that hosts a guest
/// takes all of them.
#[test]
fn test_takes_the_runtime_knobs() {
    let parser = Parser::from_args(&[
        "--collector",
        "null",
        "--gc-heap-initial",
        "512m",
        "--report-fuel",
        "a.wado",
    ]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.runtime.collector, wasmtime::Collector::Null);
    assert_eq!(opts.runtime.gc_heap_initial_size, 512 << 20);
    assert!(opts.runtime.report_fuel);
}

#[test]
fn test_with_files() {
    // Explicit file arguments collapse into a single synthetic root
    // PackageRun; sub-package recursion only kicks in when no args are given.
    let parser = Parser::from_args(&["a.wado", "b.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.package_runs.len(), 1);
    assert_eq!(opts.package_runs[0].label, ".");
    assert_eq!(opts.package_runs[0].paths, vec!["a.wado", "b.wado"]);
}

#[test]
fn test_defaults_to_preopening_each_package_root() {
    let parser = Parser::from_args(&["a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert!(matches!(opts.grants, TestGrants::PackageRoot(_)));
}

#[test]
fn test_with_dir_replaces_default() {
    let parser = Parser::from_args(&["--dir", "/tmp::/guest", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    let TestGrants::Given(dirs) = opts.grants else {
        panic!("--dir is given");
    };
    assert_eq!(dirs, vec![("/tmp".to_string(), "/guest".to_string())]);
}

#[test]
fn test_no_dir() {
    let parser = Parser::from_args(&["--no-dir", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert!(matches!(opts.grants, TestGrants::Given(dirs) if dirs.is_empty()));
}

#[test]
fn test_with_filter_keeps_matching_paths() {
    // --filter is a path-based wildcard applied during parse: `*.wado`
    // keeps `a.wado` and drops `b.txt`.
    let parser = Parser::from_args(&["--filter", "*.wado", "a.wado", "b.txt"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.package_runs.len(), 1);
    assert_eq!(opts.package_runs[0].paths, vec!["a.wado"]);
}

#[test]
fn test_with_filter_no_match_exits_cleanly() {
    // No discovered path matches the filter — the user gets a non-fatal exit
    // (code 0) with an explanatory message rather than running zero tests.
    let parser = Parser::from_args(&["--filter", "no_match", "a.wado"]);
    assert_help(
        wado_cli::test::parse_args(parser),
        "No .wado files match --filter",
    );
}

#[test]
fn test_with_invalid_filter_pattern() {
    let parser = Parser::from_args(&["--filter", "a**", "a.wado"]);
    assert_err(
        wado_cli::test::parse_args(parser),
        "invalid --filter pattern",
    );
}

#[test]
fn test_with_exclude_keeps_non_matching_explicit_file() {
    // `--exclude` extends the manifest-level [test].exclude list and is
    // applied to explicit file arguments too: `package-gale/**` does not
    // match `a.wado`, so the file survives.
    let parser = Parser::from_args(&["--exclude", "package-gale/**", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.package_runs[0].paths, vec!["a.wado"]);
}

#[test]
fn test_with_exclude_drops_matching_explicit_file() {
    // The matching counterpart: `drop/**` covers `drop/inner.wado` so
    // that file is filtered out, while `keep.wado` survives.
    let parser = Parser::from_args(&["--exclude", "drop/**", "drop/inner.wado", "keep.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.package_runs[0].paths, vec!["keep.wado"]);
}

#[test]
fn test_defaults_to_o1() {
    let parser = Parser::from_args(&["a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.opt_level, OptLevel::O1);
}

#[test]
fn test_opt_level_override() {
    let parser = Parser::from_args(&["-O2", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.opt_level, OptLevel::O2);
}

#[test]
fn test_with_parallel() {
    let parser = Parser::from_args(&["-p", "4", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.jobs, 4);
}

#[test]
fn test_parallel_is_capped() {
    let parser = Parser::from_args(&["-p", "600", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.jobs, wado_cli::test::MAX_JOBS);
}

#[test]
fn test_parallel_invalid() {
    let parser = Parser::from_args(&["-p", "0", "a.wado"]);
    assert_err(
        wado_cli::test::parse_args(parser),
        "--parallel requires a positive integer",
    );
}

#[test]
fn test_parallel_non_numeric() {
    let parser = Parser::from_args(&["-p", "abc", "a.wado"]);
    assert_err(
        wado_cli::test::parse_args(parser),
        "--parallel requires a positive integer",
    );
}

#[test]
fn test_help() {
    let parser = Parser::from_args(&["--help"]);
    let Err(err) = wado_cli::test::parse_args(parser) else {
        panic!("expected help exit");
    };
    assert_eq!(err.exit_code, 0);
    // Spot-check that the rendered help still mentions the headline flags
    // we want users to discover.
    for fragment in ["Usage: wado test", "--filter", "-p, --parallel", "--no-run"] {
        assert!(
            err.message.contains(fragment),
            "expected help to contain {fragment:?}, got {:?}",
            err.message
        );
    }
}

#[test]
fn test_log_level() {
    let parser = Parser::from_args(&["--log-level", "debug", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Debug);
}

#[test]
fn test_inline_threshold_growth_and_iterations() {
    let parser = Parser::from_args(&[
        "--optimize-inline-threshold",
        "42",
        "--optimize-inline-growth",
        "25",
        "--optimize-iterations",
        "7",
        "--optimize-specializations",
        "9",
        "a.wado",
    ]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.opt.inline_threshold, Some(42));
    assert_eq!(opts.knobs.opt.inline_growth, Some(25));
    assert_eq!(opts.knobs.opt.iterations, Some(7));
    assert_eq!(opts.knobs.opt.specializations, Some(9));
}

#[test]
fn test_predictable_branch_threshold_is_a_percentage() {
    let parser = Parser::from_args(&["--optimize-predictable-branch-threshold", "95", "a.wado"]);
    let opts = wado_cli::compile::parse_args(parser).unwrap();
    assert_eq!(
        opts.knobs.opt.predictable_branch_threshold,
        wado_compiler::pgo::Percent::new(95)
    );

    let parser = Parser::from_args(&["--optimize-predictable-branch-threshold", "101", "a.wado"]);
    let Err(err) = wado_cli::compile::parse_args(parser) else {
        panic!("a share above 100% parses");
    };
    assert!(
        err.message.contains("at most 100, got 101"),
        "{}",
        err.message
    );
}

#[test]
fn test_allocator() {
    let parser = Parser::from_args(&["--allocator", "freelist", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.allocator, Some("freelist".to_string()));
}

#[test]
fn test_no_run_defaults_to_false() {
    // Without the flag, `wado test` runs Phase 2 as usual.
    let parser = Parser::from_args(&["a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert!(!opts.no_run);
}

#[test]
fn test_no_run_flag() {
    // `--no-run` mirrors `cargo test --no-run`: compile (with Kiln
    // refresh as a side-effect) but skip the wasmtime execution phase.
    let parser = Parser::from_args(&["--no-run", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert!(opts.no_run);
}

// ---- format ----

#[test]
fn format_basic() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::format::parse_args(parser).unwrap();
    assert_eq!(opts.inputs, vec!["input.wado"]);
    assert!(!opts.apply);
    assert!(!opts.check);
}

#[test]
fn format_apply() {
    let parser = Parser::from_args(&["--apply", "input.wado"]);
    let opts = wado_cli::format::parse_args(parser).unwrap();
    assert!(opts.apply);
}

#[test]
fn format_check() {
    let parser = Parser::from_args(&["--check", "input.wado"]);
    let opts = wado_cli::format::parse_args(parser).unwrap();
    assert!(opts.check);
}

#[test]
fn format_apply_and_check_conflict() {
    let parser = Parser::from_args(&["--apply", "--check", "input.wado"]);
    assert_err(
        wado_cli::format::parse_args(parser),
        "--apply and --check exclude each other",
    );
}

#[test]
fn format_multiple_files_with_apply() {
    let parser = Parser::from_args(&["--apply", "a.wado", "b.wado"]);
    let opts = wado_cli::format::parse_args(parser).unwrap();
    assert_eq!(opts.inputs, vec!["a.wado", "b.wado"]);
}

#[test]
fn format_multiple_files_without_apply() {
    let parser = Parser::from_args(&["a.wado", "b.wado"]);
    assert_err(
        wado_cli::format::parse_args(parser),
        "multiple files require --apply or --check",
    );
}

#[test]
fn format_no_input() {
    let parser = Parser::from_args::<&[&str]>(&[]);
    assert_err(
        wado_cli::format::parse_args(parser),
        "no input file specified",
    );
}

#[test]
fn format_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(wado_cli::format::parse_args(parser), "Usage: wado format");
}

// ---- dump ----

#[test]
fn dump_basic() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert_eq!(opts.inputs, vec!["input.wado"]);
    // Default: show WIR only
    assert!(!opts.show_tokens);
    assert!(!opts.show_ast);
    assert!(!opts.show_nir);
    assert!(opts.show_wir);
}

#[test]
fn dump_single_phase() {
    let parser = Parser::from_args(&["--ast", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_ast);
    assert!(!opts.show_tokens);
    assert!(!opts.show_nir);
}

#[test]
fn dump_opt_level() {
    let parser = Parser::from_args(&["--nir", "-O3", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_nir);
    assert_eq!(opts.knobs.opt_level, OptLevel::O3);
}

/// Every compiling subcommand shares one `-O` parser, so the level is always
/// attached and always explicit — a bare `-O` is an error, not `-O0`.
#[test]
fn a_bare_dash_o_is_rejected_by_every_subcommand() {
    assert_err(
        compile::parse_args(Parser::from_args(&["-O", "input.wado"])),
        "-O requires a level",
    );
    assert_err(
        build::parse_args(Parser::from_args(&["-O"])),
        "-O requires a level",
    );
    assert_err(
        wado_cli::run::parse_args(Parser::from_args(&["-O", "input.wado"])),
        "-O requires a level",
    );
    assert_err(
        wado_cli::serve::parse_args(Parser::from_args(&["-O", "input.wado"])),
        "-O requires a level",
    );
    assert_err(
        wado_cli::test::parse_args(Parser::from_args(&["-O", "input.wado"])),
        "-O requires a level",
    );
    assert_err(
        wado_cli::dump::parse_args(Parser::from_args(&["-O", "input.wado"])),
        "-O requires a level",
    );
}

/// `-f` is the codegen feature flag in every subcommand that compiles, `test`
/// included; `--filter` is spelled long.
#[test]
fn dash_f_is_the_feature_flag_in_test() {
    let parser = Parser::from_args(&["-f", "no-branch-hinting", "a.wado"]);
    let opts = wado_cli::test::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.codegen_flags, vec!["no-branch-hinting"]);
    // The path argument survives: `-f` took its value, not the file.
    assert_eq!(opts.package_runs[0].paths, vec!["a.wado"]);
}

fn help_text<T>(result: Result<T, CliExit>) -> String {
    match result {
        Ok(_) => panic!("expected a help exit"),
        Err(err) => err.message,
    }
}

/// The column an option's description starts in, for a `  <label>  <desc>` line.
fn description_column(line: &str) -> usize {
    let gap = line[2..].find("  ").expect("option line has a label gap") + 2;
    line.len() - line[gap..].trim_start_matches(' ').len()
}

/// A subcommand draws its options from several enums; the description column
/// still lines up across all of them, so the help reads as one block.
#[test]
fn help_descriptions_share_one_column() {
    let help_args = &["--help"];
    for (name, help) in [
        (
            "compile",
            help_text(compile::parse_args(Parser::from_args(help_args))),
        ),
        (
            "build",
            help_text(build::parse_args(Parser::from_args(help_args))),
        ),
        (
            "check",
            help_text(check::parse_args(Parser::from_args(help_args))),
        ),
        (
            "run",
            help_text(wado_cli::run::parse_args(Parser::from_args(help_args))),
        ),
        (
            "serve",
            help_text(wado_cli::serve::parse_args(Parser::from_args(help_args))),
        ),
        (
            "test",
            help_text(wado_cli::test::parse_args(Parser::from_args(help_args))),
        ),
    ] {
        let columns: Vec<usize> = help
            .lines()
            .filter(|l| l.starts_with("  -"))
            .map(description_column)
            .collect();
        assert!(columns.len() > 1, "{name}: too few option lines to compare");
        assert!(
            columns.iter().all(|c| *c == columns[0]),
            "{name}: description column varies {columns:?}\n{help}"
        );
    }
}

/// `-O` appears once in the help, not once per group that mentions it.
#[test]
fn dump_documents_the_opt_level_once() {
    let help = help_text(wado_cli::dump::parse_args(Parser::from_args(&["--help"])));
    let mentions = help.lines().filter(|l| l.starts_with("  -O")).count();
    assert_eq!(mentions, 1, "-O documented {mentions} times:\n{help}");
}

#[test]
fn dump_takes_a_log_level() {
    let parser = Parser::from_args(&["--log-level", "debug", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert_eq!(opts.knobs.log_level, wado_compiler::LogLevel::Debug);
}

#[test]
fn dump_world_defaults_to_none() {
    let parser = Parser::from_args(&["input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert_eq!(opts.target_world, None);
}

#[test]
fn dump_world() {
    let parser = Parser::from_args(&["--tir-monomorphized", "--world", "test", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_tir_monomorphized);
    assert_eq!(opts.target_world.as_deref(), Some("test"));
}

#[test]
fn dump_tokens() {
    let parser = Parser::from_args(&["--tokens", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_tokens);
    assert!(!opts.show_ast);
    assert!(!opts.show_nir);
}

#[test]
fn dump_modules() {
    let parser = Parser::from_args(&["--modules", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_modules);
    assert!(!opts.show_symbols);
}

#[test]
fn dump_symbols() {
    let parser = Parser::from_args(&["--symbols", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_symbols);
    assert!(!opts.show_modules);
}

#[test]
fn dump_nir() {
    let parser = Parser::from_args(&["--nir", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_nir);
    assert!(!opts.show_wir);
}

#[test]
fn dump_tir_resolved() {
    let parser = Parser::from_args(&["--tir-resolved", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_tir_resolved);
    assert!(!opts.show_nir_lowered);
}

#[test]
fn dump_nir_lowered() {
    let parser = Parser::from_args(&["--nir-lowered", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_nir_lowered);
    assert!(!opts.show_tir_monomorphized);
}

#[test]
fn dump_wir() {
    let parser = Parser::from_args(&["--wir", "input.wado"]);
    let opts = wado_cli::dump::parse_args(parser).unwrap();
    assert!(opts.show_wir);
    assert!(!opts.show_nir);
}

#[test]
fn dump_no_input() {
    let parser = Parser::from_args::<&[&str]>(&[]);
    assert_err(
        wado_cli::dump::parse_args(parser),
        "no input file specified",
    );
}

#[test]
fn dump_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(wado_cli::dump::parse_args(parser), "Usage: wado dump");
}

// ---- syntax ----

#[test]
fn syntax_default() {
    let parser = Parser::from_args::<&[&str]>(&[]);
    let opts = wado_cli::syntax::parse_args(parser).unwrap();
    assert_eq!(opts.format, wado_cli::syntax::SyntaxFormat::TmLanguage);
    assert_eq!(opts.output, None);
}

#[test]
fn syntax_with_format() {
    let parser = Parser::from_args(&["--format", "language-config"]);
    let opts = wado_cli::syntax::parse_args(parser).unwrap();
    assert_eq!(opts.format, wado_cli::syntax::SyntaxFormat::LanguageConfig);
}

#[test]
fn syntax_with_json_format() {
    let parser = Parser::from_args(&["--format", "json"]);
    let opts = wado_cli::syntax::parse_args(parser).unwrap();
    assert_eq!(opts.format, wado_cli::syntax::SyntaxFormat::Json);
}

#[test]
fn syntax_with_output() {
    let parser = Parser::from_args(&["-o", "out.json"]);
    let opts = wado_cli::syntax::parse_args(parser).unwrap();
    assert_eq!(opts.output, Some("out.json".to_string()));
}

#[test]
fn syntax_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(wado_cli::syntax::parse_args(parser), "Usage: wado syntax");
}

#[test]
fn syntax_unexpected_positional() {
    let parser = Parser::from_args(&["foo"]);
    assert_err(wado_cli::syntax::parse_args(parser), "unexpected argument");
}

// ---- args helpers ----

#[test]
fn match_opt_long() {
    use wado_cli::args::{OptSpec, match_opt};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum TestOpt {
        Help,
        Verbose,
    }

    let specs: &[TestOpt] = &[TestOpt::Help, TestOpt::Verbose];
    let spec_fn = |o: &TestOpt| -> OptSpec {
        match o {
            TestOpt::Help => OptSpec {
                long: Some("help"),
                short: None,
                value: None,
                desc: "",
            },
            TestOpt::Verbose => OptSpec {
                long: Some("verbose"),
                short: Some('v'),
                value: None,
                desc: "",
            },
        }
    };

    let arg = lexopt::Arg::Long("help");
    assert_eq!(match_opt(&arg, specs, spec_fn), Some(TestOpt::Help));

    let arg = lexopt::Arg::Long("verbose");
    assert_eq!(match_opt(&arg, specs, spec_fn), Some(TestOpt::Verbose));

    let arg = lexopt::Arg::Long("unknown");
    assert_eq!(match_opt(&arg, specs, spec_fn), None);
}

#[test]
fn match_opt_short() {
    use wado_cli::args::{OptSpec, match_opt};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum TestOpt {
        Output,
    }

    let specs: &[TestOpt] = &[TestOpt::Output];
    let spec_fn = |_: &TestOpt| -> OptSpec {
        OptSpec {
            long: Some("output"),
            short: Some('o'),
            value: Some("<file>"),
            desc: "",
        }
    };

    let arg = lexopt::Arg::Short('o');
    assert_eq!(match_opt(&arg, specs, spec_fn), Some(TestOpt::Output));

    let arg = lexopt::Arg::Short('x');
    assert_eq!(match_opt(&arg, specs, spec_fn), None);
}

#[test]
fn format_opts_help_output() {
    use wado_cli::args::{OptSpec, format_opts_help};

    #[derive(Clone, Copy)]
    enum TestOpt {
        Help,
        Verbose,
    }

    let specs: &[TestOpt] = &[TestOpt::Help, TestOpt::Verbose];
    let spec_fn = |o: &TestOpt| -> OptSpec {
        match o {
            TestOpt::Help => OptSpec {
                long: Some("help"),
                short: None,
                value: None,
                desc: "Show help",
            },
            TestOpt::Verbose => OptSpec {
                long: Some("verbose"),
                short: Some('v'),
                value: None,
                desc: "Be verbose",
            },
        }
    };

    let output = format_opts_help(specs, spec_fn);
    assert!(output.contains("--help"), "should contain --help");
    assert!(
        output.contains("-v, --verbose"),
        "should contain -v, --verbose"
    );
    assert!(output.contains("Show help"), "should contain description");
}

#[test]
fn opt_level_maps_to_wasmtime_cranelift() {
    // Wado -O0 disables Cranelift codegen optimizations. -O1/-O2/-O3 all
    // collapse to wasmtime's `Speed` (wasmtime has no finer-grained level).
    // -Os hits `SpeedAndSize`, matching `wasmtime` CLI's own `-O s` mapping.
    use wasmtime::OptLevel as W;
    assert_eq!(OptLevel::O0.to_wasmtime(), W::None);
    assert_eq!(OptLevel::O1.to_wasmtime(), W::Speed);
    assert_eq!(OptLevel::O2.to_wasmtime(), W::Speed);
    assert_eq!(OptLevel::O3.to_wasmtime(), W::Speed);
    assert_eq!(OptLevel::Os.to_wasmtime(), W::SpeedAndSize);
}

#[test]
fn parse_log_level_valid() {
    let parse_log_level =
        |level| wado_cli::args::parse_log_level_arg(&mut Parser::from_args(&[level])).ok();
    assert_eq!(
        parse_log_level("debug"),
        Some(wado_compiler::LogLevel::Debug)
    );
    assert_eq!(parse_log_level("info"), Some(wado_compiler::LogLevel::Info));
    assert_eq!(parse_log_level("warn"), Some(wado_compiler::LogLevel::Warn));
    assert_eq!(
        parse_log_level("error"),
        Some(wado_compiler::LogLevel::Error)
    );
    assert_eq!(parse_log_level("off"), Some(wado_compiler::LogLevel::Off));
    assert_eq!(parse_log_level("invalid"), None);
}

// ---- lsp ----

#[test]
fn lsp_help() {
    let parser = Parser::from_args(&["--help"]);
    assert_help(lsp::parse_args(parser), "Usage: wado lsp");
}

#[test]
fn lsp_short_help() {
    let parser = Parser::from_args(&["-h"]);
    assert_help(lsp::parse_args(parser), "Usage: wado lsp");
}

#[test]
fn lsp_unknown_option() {
    let parser = Parser::from_args(&["--unknown"]);
    assert_err(lsp::parse_args(parser), "invalid option");
}

#[test]
fn lsp_no_args() {
    let parser = Parser::from_args(&[] as &[&str]);
    lsp::parse_args(parser).unwrap();
}
