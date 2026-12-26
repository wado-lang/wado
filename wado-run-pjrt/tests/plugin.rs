//! Runs programs on XLA's CPU plugin, which `wado-run-pjrt` fetches when no
//! plugin is named, through the same `wado-run-pjrt` a real invocation reaches.
//! `mise run test-pjrt` sets `WADO` and fetches the TPU plugin as well; those
//! that need a plugin are ignored by a plain `cargo test`, which would
//! otherwise download them.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use wado_host::test_protocol::{FLAG, SILENCE, ToRunner, VERSION, send};

/// How far a program may sit from Loam's `CpuBackend`: a product summed in
/// another order, and `erf` as XLA approximates it.
const LOAM_TOLERANCE: f32 = 1e-4;

/// How far `held_experts.wado`'s held passes may sit from its whole ones. Its
/// second token is ill-conditioned: its layers clamp and cancel, so the order
/// a held pass sums its experts in moves it by up to 1.7e-4.
const HELD_EXPERTS_TOLERANCE: f32 = 4e-4;

fn loam_tolerance(line: &str) -> f32 {
    if line.starts_with("compiled experts held by half") {
        HELD_EXPERTS_TOLERANCE
    } else {
        LOAM_TOLERANCE
    }
}

/// How the program at `path`, from this crate, ends under `command`.
fn output_of(mut command: Command, path: &str) -> Output {
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
        .output()
        .expect("wado-run-pjrt runs")
}

/// What the program at `path` prints under `command`.
fn printed_by(command: Command, path: &str) -> String {
    let output = output_of(command, path);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    String::from_utf8(output.stdout).expect("the program prints text")
}

/// What `wado test --on` this crate's runner reports of the tests at `paths`,
/// which pass. A failed test is on stdout, and a runner that cannot start on
/// stderr.
fn tested_on_the_runner(args: &[&str], paths: &[PathBuf]) -> String {
    let mut command =
        Command::new(std::env::var_os("WADO").expect("`mise run test-pjrt` sets WADO"));
    command
        .arg("test")
        .args(args)
        .arg("--on")
        .arg(env!("CARGO_BIN_EXE_wado-run-pjrt"))
        .args(paths);
    let output = command.output().expect("running wado test");
    let stdout = String::from_utf8(output.stdout).expect("the report is text");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    stdout
}

fn run(path: &str) -> String {
    printed_by(Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt")), path)
}

#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_program_compiles_and_runs_on_the_device() {
    let printed = run("tests/fixtures/add.wado");
    let mut lines = printed.lines();
    assert_eq!(lines.next(), Some("cpu"));
    // 1.75 and 5.0, little-endian.
    assert_eq!(
        lines.next(),
        Some("[0, 0, 224, 63, 0, 0, 160, 64] as ByteList")
    );
}

/// A newer plugin may stop checking one of these, which then crashes the process
/// here rather than in a program.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_plugin_refuses_what_a_guest_gets_wrong() {
    let printed = run("tests/fixtures/malformed.wado");
    assert!(
        !printed.trim().is_empty(),
        "the program prints a line a case"
    );
    assert!(printed.lines().all(|line| line == "true"), "{printed}");
}

#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn an_exit_status_is_the_programs_own() {
    for status in [0, 3] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt"));
        command
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/exit.wado"))
            .arg(status.to_string());
        let output = command.output().expect("wado-run-pjrt runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(status), "{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
    }
}

#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_program_reaches_what_it_reaches_under_wado_run() {
    const SERVED: &str = "../wado-host/tests/fixtures/served.wado";
    let wado = std::env::var_os("WADO").expect("`mise run test-pjrt` sets WADO");
    let mut under_wado_run = Command::new(wado);
    under_wado_run.arg("run").args(["-D", "ANSWER=42"]);
    let mut under_the_plugin = Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt"));
    under_the_plugin.args(["-D", "ANSWER=42"]);

    assert_eq!(
        printed_by(under_the_plugin, SERVED),
        printed_by(under_wado_run, SERVED)
    );
}

/// `wado test --on` runs each test, and each program one evaluates, on the
/// runner's device.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_test_handed_to_the_runner_reaches_the_device() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/device/device_test.wado");
    let stdout = tested_on_the_runner(&[], &[path]);
    assert!(stdout.contains("5 passed, 0 failed"), "{stdout}");
}

/// A runner that cannot set up exits, though `wado` still holds its stdin
/// open and nothing more arrives there to end the read of it.
#[tokio::test]
async fn a_runner_that_cannot_set_up_exits_with_its_stdin_open() {
    let mut runner = Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt"))
        .args(["--plugin", "/nonexistent/plugin.so", FLAG])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wado-run-pjrt runs");
    let mut hello = Vec::new();
    let version = VERSION.to_string();
    send(&mut hello, &ToRunner::Hello { version })
        .await
        .expect("a Vec takes every write");
    let mut stdin = runner.stdin.take().expect("stdin is piped");
    stdin.write_all(&hello).expect("the runner reads its Hello");

    // Short of the silence that would end it by itself.
    let deadline = Instant::now() + SILENCE / 2;
    while runner.try_wait().expect("the runner is a child").is_none() {
        if Instant::now() > deadline {
            runner.kill().expect("the runner is killed");
            panic!("the runner did not exit");
        }
        sleep(Duration::from_millis(20));
    }
    let output = runner.wait_with_output().expect("the runner has exited");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("/nonexistent/plugin.so"), "{stderr}");
}

/// An import outside what a runner serves stops the program at its call, as
/// under `wado run`, and not before it starts.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn an_import_nothing_serves_traps_where_it_is_called() {
    let output = output_of(
        Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt")),
        "tests/fixtures/unserved.wado",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "instantiated\n");
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("unknown import"), "{stderr}");
}

/// Every operation a recorded pass holds, a chain stored in each half, the
/// composite decomposed over rows of
/// different pasts, `compute` over models with a cache and an `If`, one compile
/// per shape class, a counted loop, a decoding program under each kind of
/// sampler, alone and for requests in slots, and experts fetched into pools at
/// a host step, in a loop or a branch too.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn loams_programs_compute_what_its_cpu_graph_does() {
    let printed = run("../package-loam/tests/conformance/pjrt_graph.wado");
    assert!(
        !printed.trim().is_empty(),
        "the program prints a line a case"
    );
    for line in printed.lines() {
        let deviation: f32 = line
            .rsplit(' ')
            .next()
            .and_then(|d| d.parse().ok())
            .unwrap_or_else(|| panic!("no deviation in {line:?}"));
        assert!(deviation <= loam_tolerance(line), "{line}");
    }
}

/// Each operator case `StableHLO` settles computes on the device what onnxruntime
/// does. Unoptimized, which compiles the files in under half the time.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn loams_operators_compute_what_onnxruntime_does() {
    let operators =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../package-loam/tests/conformance/operators");
    let files: Vec<PathBuf> = std::fs::read_dir(operators)
        .expect("Loam's operator tests are there")
        .map(|entry| entry.expect("a readable entry").path())
        .filter(|path| path.to_string_lossy().ends_with("_pjrt_test.wado"))
        .collect();
    assert!(
        !files.is_empty(),
        "the oracle writes a file for each family"
    );
    tested_on_the_runner(&["-O0"], &files);
}

/// A checkpoint larger than the guest may grow to, over two files, loads onto
/// the device a tensor at a time.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_checkpoint_larger_than_the_guest_loads_onto_the_device() {
    let conformance =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../package-loam/tests/conformance");
    let written = Command::new(std::env::var_os("WADO").expect("`mise run test-pjrt` sets it"))
        .args(["run", "large/write.wado"])
        .current_dir(&conformance)
        .output()
        .expect("running wado");
    assert!(
        written.status.success(),
        "{}",
        String::from_utf8_lossy(&written.stderr)
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt"));
    command
        .args(["--max-memory", "32m"])
        .current_dir(&conformance);
    assert_eq!(
        printed_by(command, "../package-loam/tests/conformance/large/pjrt.wado"),
        "misplaced 0\n"
    );
}

/// A freed slot holds another tensor by the time this reads the one it held.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn a_tensor_of_an_ended_pass_is_refused() {
    let output = output_of(
        Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt")),
        "../package-loam/tests/conformance/pjrt_stale.wado",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("is no longer held"), "{stderr}");
}

/// The same programs compiled for a TPU topology, by `libtpu.so`, on a machine
/// with no TPU. `TPU_SKIP_MDS_QUERY` stops it asking a cloud's metadata server
/// where it runs.
#[test]
#[ignore = "needs a plugin: run `mise run test-pjrt`"]
fn loams_programs_compile_for_a_tpu() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wado-run-pjrt"));
    command
        .env(
            "WADO_PJRT_PLUGIN",
            std::env::var_os("WADO_PJRT_TPU_PLUGIN").expect("`mise run test-pjrt` sets it"),
        )
        .env("TPU_SKIP_MDS_QUERY", "1");
    let printed = printed_by(
        command,
        "../package-loam/tests/conformance/pjrt_topology.wado",
    );
    assert!(
        !printed.trim().is_empty(),
        "the program prints a line a case"
    );
    for line in printed.lines() {
        assert!(line.contains("optimal seconds"), "{line}");
    }
}
