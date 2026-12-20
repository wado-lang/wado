// The record `core:benchmark` prints for one phase, for the C rows. The tools
// that read the results key a row by `benchmark` and `phase`.

#ifndef BENCHMARK_RECORD_H
#define BENCHMARK_RECORD_H

#include <stdio.h>

static void report(const char *benchmark, const char *phase, double work_per_iter, long long iterations,
                   long long elapsed_ns, const char *unit) {
    printf("{\"benchmark\":\"%s\",\"phase\":\"%s\",\"iterations\":%lld,\"elapsed_ns\":%lld,"
           "\"work_per_iter\":%.17g,\"unit\":\"%s\"}\n",
           benchmark, phase, iterations, elapsed_ns, work_per_iter, unit);
}

#endif
