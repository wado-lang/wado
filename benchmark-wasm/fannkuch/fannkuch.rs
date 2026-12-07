// Fannkuch-redux: every permutation of 1..n, each flipped until 1 is first.
// Small integer arrays, short data-dependent loops, and many branches.

#[path = "../common/bench.rs"]
mod bench;

use std::hint::black_box;

fn fannkuch(n: usize) -> (i32, i32) {
    let mut perm1: Vec<usize> = (0..n).collect();
    let mut perm = vec![0; n];
    let mut count = vec![0; n];
    let (mut max_flips, mut checksum, mut perm_count) = (0, 0, 0);
    let mut r = n;
    loop {
        while r != 1 {
            count[r - 1] = r;
            r -= 1;
        }
        perm.copy_from_slice(&perm1);
        let mut flips = 0;
        loop {
            let k = perm[0];
            if k == 0 {
                break;
            }
            perm[..=k].reverse();
            flips += 1;
        }
        max_flips = max_flips.max(flips);
        checksum += if perm_count % 2 == 0 { flips } else { -flips };
        loop {
            if r == n {
                return (checksum, max_flips);
            }
            perm1[..=r].rotate_left(1);
            count[r] -= 1;
            if count[r] > 0 {
                break;
            }
            r += 1;
        }
        perm_count += 1;
    }
}

fn main() {
    let n = 9;
    let perms: usize = (2..=n).product();
    let (checksum, max_flips) = bench::run(perms as f64, "perms", || fannkuch(black_box(n)));
    println!("  result: {checksum} {max_flips}");
}
