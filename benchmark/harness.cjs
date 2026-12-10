// The timing loop and the record of the JavaScript rows, as `core:benchmark`
// has them: one warmup, then calibrate the iteration count toward a one-second
// batch, and print one JSON line per phase. CommonJS, so both the CommonJS and
// the ES module benchmarks load it.

const TARGET_NS = 1_000_000_000;

function nowNs() {
  return Math.round(performance.now() * 1e6);
}

function nextIters(n, elapsedNs) {
  const estimate = Math.floor((n * TARGET_NS) / Math.max(elapsedNs, 1));
  return Math.max(1, Math.min(estimate, n * 100, 1_000_000_000));
}

// `impl` names the row where one program times several implementations;
// otherwise the script that runs the program names it.
function report(benchmark, phase, workPerIter, iterations, elapsedNs, unit, impl) {
  const record = {
    benchmark,
    phase,
    iterations,
    elapsed_ns: elapsedNs,
    work_per_iter: workPerIter,
    unit,
  };
  if (impl !== undefined) record.impl = impl;
  console.log(JSON.stringify(record));
}

// Calibrates `f` to run for about TARGET_NS, reports it, and returns the last
// iteration's result.
function bench(benchmark, phase, workPerIter, unit, f, impl) {
  let result = f();
  let iters = 1;
  for (;;) {
    const start = nowNs();
    for (let i = 0; i < iters; i++) {
      result = f();
    }
    const elapsed = nowNs() - start;
    const next = nextIters(iters, elapsed);
    if (elapsed >= TARGET_NS || next <= iters) {
      report(benchmark, phase, workPerIter, iters, elapsed, unit, impl);
      return result;
    }
    iters = next;
  }
}

module.exports = { nowNs, report, bench };
