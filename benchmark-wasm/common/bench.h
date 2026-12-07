// The timing loop every C benchmark here shares, native and Wasm alike. It
// mirrors `core:benchmark`: calibrate the iteration count toward a one-second
// run, then print one throughput line in the format `benchmark/logs.ts` reads.

#ifndef BENCH_H
#define BENCH_H

#include <stdio.h>
#include <time.h>

#define BENCH_TARGET_NS 1000000000LL

static long long bench_now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000000000LL + t.tv_nsec;
}

static long long bench_next_iters(long long n, long long elapsed) {
    long long e = elapsed > 0 ? elapsed : 1;
    long long est = n * BENCH_TARGET_NS / e;
    if (est > n * 100) est = n * 100;
    if (est > 1000000000LL) est = 1000000000LL;
    if (est < 1) est = 1;
    return est;
}

static void bench_report(double work_per_iter, const char *unit, long long n, long long elapsed_ns) {
    double rate = work_per_iter * (double)n / ((double)elapsed_ns / 1e9);
    const char *prefix = "";
    if (rate >= 1e9) { rate /= 1e9; prefix = "G "; }
    else if (rate >= 1e6) { rate /= 1e6; prefix = "M "; }
    else if (rate >= 1e3) { rate /= 1e3; prefix = "k "; }
    printf("  %.2f %s%s/s   (%.3f ms/iter, %lld iter)\n", rate, prefix, unit,
           (double)elapsed_ns / (double)n / 1e6, n);
}

// Tells the compiler something reads `*p`, so the work that produced it stays.
static inline void bench_escape(void *p) {
    __asm__ volatile("" : : "r"(p) : "memory");
}

// Marks the function a benchmark's `body` calls, as the Rust and Wado programs
// mark theirs. Each iteration is then one call that is never inlined into the
// timing loop: a body inlined into a loop that runs once stays in V8's baseline
// tier, which measures the harness rather than the body.
#define BENCH_FN __attribute__((noinline))

// Runs `body` once to warm up, then in batches until one takes the target
// time, reports that batch, and leaves the last iteration's result in `result`.
// `body` calls a `BENCH_FN` function, and must read its input through a
// `volatile`, or a compiler that sees it pure computes it once for the whole
// batch.
#define BENCH_RUN(work_per_iter, unit, result, body)                       \
    do {                                                                   \
        result = (body);                                                   \
        long long n_ = 1;                                                  \
        for (;;) {                                                         \
            long long start_ = bench_now_ns();                             \
            for (long long i_ = 0; i_ < n_; i_++) {                        \
                result = (body);                                           \
                bench_escape(&result);                                     \
            }                                                              \
            long long elapsed_ = bench_now_ns() - start_;                  \
            long long next_ = bench_next_iters(n_, elapsed_);              \
            if (elapsed_ >= BENCH_TARGET_NS || next_ <= n_) {              \
                bench_report((work_per_iter), (unit), n_, elapsed_);       \
                break;                                                     \
            }                                                              \
            n_ = next_;                                                    \
        }                                                                  \
    } while (0)

#endif
