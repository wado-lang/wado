// Mandelbrot set benchmark for JavaScript
// Counts total iterations across a grid of points
// Real-world use case: fractal rendering, GPU benchmarks
//
// Reports throughput (pixels rendered per second). The iteration count
// auto-calibrates so the timed loop runs for about a second.
//
// How to run:
//   mise run benchmark-mandelbrot
//
// Or manually:
//   node benchmark/mandelbrot/mandelbrot.js

const { bench } = require("../harness.cjs");

function mandelbrotIterations(cx, cy, maxIter) {
  let x = 0.0;
  let y = 0.0;
  let iter = 0;

  while (iter < maxIter) {
    const x2 = x * x;
    const y2 = y * y;

    if (x2 + y2 > 4.0) {
      return iter;
    }

    const xy = x * y;
    x = x2 - y2 + cx;
    y = 2.0 * xy + cy;
    iter += 1;
  }

  return maxIter;
}

function mandelbrotTotal(width, height, maxIter) {
  // Mandelbrot region: x in [-2.5, 1.0], y in [-1.0, 1.0]
  const xMin = -2.5;
  const xMax = 1.0;
  const yMin = -1.0;
  const yMax = 1.0;

  const dx = (xMax - xMin) / width;
  const dy = (yMax - yMin) / height;

  let totalIterations = 0;

  for (let py = 0; py < height; py++) {
    const cy = yMin + py * dy;

    for (let px = 0; px < width; px++) {
      const cx = xMin + px * dx;
      totalIterations += mandelbrotIterations(cx, cy, maxIter);
    }
  }

  return totalIterations;
}

function main() {
  const width = 1024;
  const height = 768;
  const maxIter = 256;

  console.log(`Mandelbrot ${width}x${height}, max_iter=${maxIter}`);
  const total = bench("mandelbrot", "", width * height, "px", () =>
    mandelbrotTotal(width, height, maxIter),
  );
  console.log(`Total iterations: ${total}`);
}

main();
