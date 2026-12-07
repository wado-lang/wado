// The timing loop every Rust benchmark here shares, native and Wasm alike. It
// mirrors `core:benchmark`: one warmup, then calibrate the iteration count
// toward a one-second batch, and print one throughput line in the format
// `benchmark/logs.ts` reads. `f` must pass its input through `black_box`, or
// a compiler that sees it pure computes it once for the whole batch.

use std::hint::black_box;
use std::time::Instant;

const TARGET_NS: u128 = 1_000_000_000;

fn next_iters(n: u128, elapsed: u128) -> u128 {
    (n * TARGET_NS / elapsed.max(1)).clamp(1, (n * 100).min(1_000_000_000))
}

fn report(work_per_iter: f64, unit: &str, n: u128, elapsed_ns: u128) {
    let mut rate = work_per_iter * n as f64 / (elapsed_ns as f64 / 1e9);
    let mut prefix = "";
    for (scale, p) in [(1e9, "G "), (1e6, "M "), (1e3, "k ")] {
        if rate >= scale {
            rate /= scale;
            prefix = p;
            break;
        }
    }
    let per_ms = elapsed_ns as f64 / n as f64 / 1e6;
    println!("  {rate:.2} {prefix}{unit}/s   ({per_ms:.3} ms/iter, {n} iter)");
}

// Each iteration is one call that is never inlined into the timing loop, as
// `core:benchmark` calls its closure: a body inlined into a loop that runs once
// stays in V8's baseline tier, which measures the harness rather than the body.
#[inline(never)]
fn call<T>(f: &mut impl FnMut() -> T) -> T {
    f()
}

pub fn run<T>(work_per_iter: f64, unit: &str, mut f: impl FnMut() -> T) -> T {
    let mut result = black_box(call(&mut f));
    let mut n: u128 = 1;
    loop {
        let start = Instant::now();
        for _ in 0..n {
            result = black_box(call(&mut f));
        }
        let elapsed = start.elapsed().as_nanos();
        let next = next_iters(n, elapsed);
        if elapsed >= TARGET_NS || next <= n {
            report(work_per_iter, unit, n, elapsed);
            return result;
        }
        n = next;
    }
}
