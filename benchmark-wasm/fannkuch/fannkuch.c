// Fannkuch-redux: every permutation of 1..n, each flipped until 1 is first.
// Small integer arrays, short data-dependent loops, and many branches.

#include <stdio.h>

#include "../common/bench.h"

#define MAX_N 16

typedef struct {
    int checksum;
    int max_flips;
} Result;

BENCH_FN static Result fannkuch(int n) {
    int perm1[MAX_N], perm[MAX_N], count[MAX_N];
    int max_flips = 0, checksum = 0, perm_count = 0;
    int r = n;
    for (int i = 0; i < n; i++) perm1[i] = i;
    for (;;) {
        for (; r != 1; r--) count[r - 1] = r;
        for (int i = 0; i < n; i++) perm[i] = perm1[i];
        int flips = 0;
        for (int k = perm[0]; k != 0; k = perm[0]) {
            for (int i = 0, j = k; i < j; i++, j--) {
                int t = perm[i];
                perm[i] = perm[j];
                perm[j] = t;
            }
            flips++;
        }
        if (flips > max_flips) max_flips = flips;
        checksum += perm_count % 2 == 0 ? flips : -flips;
        for (;;) {
            if (r == n) return (Result){checksum, max_flips};
            int first = perm1[0];
            for (int i = 0; i < r; i++) perm1[i] = perm1[i + 1];
            perm1[r] = first;
            if (--count[r] > 0) break;
            r++;
        }
        perm_count++;
    }
}

int main(void) {
    volatile int n = 9;
    int perms = 1;
    for (int i = 2; i <= n; i++) perms *= i;
    Result res = {0, 0};
    BENCH_RUN((double)perms, "perms", res, fannkuch(n));
    printf("  result: %d %d\n", res.checksum, res.max_flips);
    return 0;
}
