// The timing loop and the record of the Rust rows, as `core:benchmark` has
// them: one warmup, then calibrate the iteration count toward a one-second
// batch, and print one JSON line per phase. A crate takes it in with
// `#[path = "../harness.rs"] mod harness;`.

#![allow(dead_code)]

use std::time::Instant;

const TARGET_NS: u128 = 1_000_000_000;

fn next_iters(n: u64, elapsed_ns: u128) -> u64 {
    (n as u128 * TARGET_NS / elapsed_ns.max(1)).clamp(1, (n as u128 * 100).min(1_000_000_000)) as u64
}

pub fn report(benchmark: &str, phase: &str, work_per_iter: f64, iterations: u64, elapsed_ns: u128, unit: &str) {
    println!(
        "{{\"benchmark\":\"{benchmark}\",\"phase\":\"{phase}\",\"iterations\":{iterations},\
         \"elapsed_ns\":{elapsed_ns},\"work_per_iter\":{work_per_iter},\"unit\":\"{unit}\"}}"
    );
}

/// Calibrates `f` to run for about `TARGET_NS`, reports it, and returns the
/// last iteration's result.
pub fn bench<T, F: FnMut() -> T>(benchmark: &str, phase: &str, work_per_iter: f64, unit: &str, mut f: F) -> T {
    let mut result = f();
    let mut iters: u64 = 1;
    loop {
        let start = Instant::now();
        for _ in 0..iters {
            result = f();
        }
        let elapsed = start.elapsed().as_nanos();
        let next = next_iters(iters, elapsed);
        if elapsed >= TARGET_NS || next <= iters {
            report(benchmark, phase, work_per_iter, iters, elapsed, unit);
            return result;
        }
        iters = next;
    }
}
