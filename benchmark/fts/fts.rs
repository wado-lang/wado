// Float-to-string benchmark
// Converts 1M random f64 values to decimal strings using {:.6} format.
// Uses a linear congruential generator for deterministic float sequence.
//
// Reports throughput (conversions per second). The iteration count
// auto-calibrates so the timed loop runs for about a second.
//
// How to run:
//   mise run benchmark-fts

use std::fmt::Write;

#[path = "../harness.rs"]
mod harness;
use harness::bench;

// Convert `n` LCG-derived f64 values to "{:.6}" strings, returning
// (total_bytes, byte_sum) so the conversions are not optimized away.
fn fts_run(n: u32) -> (u64, u64) {
    let mut state: u32 = 42;
    let mut total_bytes: u64 = 0;
    let mut byte_sum: u64 = 0;
    let mut buf = String::with_capacity(16);

    for _ in 0..n {
        state = (state.wrapping_mul(1103515245).wrapping_add(12345)) & 0x7FFFFFFF;
        let x = state as f64 / 2147483648.0;
        buf.clear();
        write!(buf, "{:.6}", x).unwrap();
        total_bytes += buf.len() as u64;
        for b in buf.bytes() {
            byte_sum += b as u64;
        }
    }

    (total_bytes, byte_sum)
}

fn main() {
    let n = 1_000_000u32;
    println!("fts: {n} f64 conversions (%.6f)");
    let (total_bytes, byte_sum) = bench("fts", "", n as f64, "conversions", || fts_run(n));
    println!("Total bytes: {total_bytes}, byte sum: {byte_sum}");
}
