---
name: benchmark
description: Measure Wado's performance or the size of the Wasm it generates, and refresh the benchmark/ and wasm-size/ README files. Use for any benchmarking or size-measurement request, whichever benchmark it names.
---

# Benchmark

Run the benchmarks and update `benchmark/README.md` (and `wasm-size/README.md`).

## Prerequisites

```sh
mise run on-task-started
```

- Measure on an idle host: check `ps` first.
- `vendor/wasmtime` submodule must exist (the SessionStart hook handles it;
  otherwise `git submodule update --init --recommend-shallow vendor/wasmtime`).
- http-routing needs `oha` (`cargo install oha`); `bun` is mise-managed.
- gale-gen's and sqlite-parse's ANTLR4 references need `java` and `javac`, which
  `benchmark/mise.toml` provides; the jar is fetched to `~/.cache/gale`. Those
  rows are skipped if the tool is absent.
- wasm-size needs `rustup target add wasm32-wasip1` and Moonbit
  (`curl -fsSL https://cli.moonbitlang.com/install/unix.sh | bash`, then
  `moon update` in each `wasm-size/*` dir).

## Procedure

1. Record the PGO profiles again first:
   `tools/dev-bin.sh wado test --pgo benchmark package-gale-highlight-html`,
   and commit the profiles it rewrites.
2. Run `mise run benchmark-all` **three times**. Each run appends its records
   to a file of its own, `benchmark/results/<time>-<pid>.jsonl`, and names it on
   stderr. Which benchmarks run, and in what order, is `benchmark/mise.toml`'s
   `all` task.
3. Run http-routing only when the user names it: its time is in the host, so a
   compiler change barely moves it, and its tables keep their last figures
   otherwise. It runs separately (needs `oha` + pinned cores):
   `SLICE=10 ROUNDS=3 SHAPES="1 4" mise run benchmark-http-routing`. It keeps
   the per-(server, request) max internally, so one invocation suffices, and it
   measures one worker shape per entry in `SHAPES`. Add `HEADROOM_CHECK=1` when
   `CONNECTIONS_PER_WORKER`, `OHA_CORE_COUNT` or `SHAPES` changed, to confirm
   `oha` was not the ceiling.
4. Refresh the README Environment line versions: `mise exec -- node --version`,
   `mise -C benchmark exec -- bun --version`, `rustc --version`,
   `cc --version | head -1`. `mise -C benchmark ls` names wasi-sdk, and wasmtime's
   version is the `vendor/wasmtime` workspace version.
5. Rewrite the tables from the best of the three runs:
   `mise run -C benchmark update-readme results/<run1>.jsonl results/<run2>.jsonl results/<run3>.jsonl`.
   It replaces each table between `<!-- BEGIN GENERATED: <id> -->` and
   `<!-- END GENERATED -->`, and the PGO table, choosing per row the run with
   the lowest ms/iter (throttling only ever slows things down).
   `benchmark/tools/pick.wado` prints the same choice as text. http-routing's
   tables are written by hand: req/s (higher is better), one table per worker
   shape. Keep measured figures inside tables — prose around them is not
   re-measured and drifts. An input size in the prose comes from the program's
   output, such as `gale-gen (Rust): 42786 bytes`, so compare each one with the
   run.
6. wasm-size: `mise run report-wasm-size`, then update `wasm-size/README.md`.
   `mise -C wasm-size ls` names Zig, and `moon version` names Moonbit.
7. Compare every Wado row with the README's previous figure, and report the
   ones that moved by 5% or more. Investigate one only when the user asks
   ([PGO](#pgo) says how).

## PGO

A Wado row in the procedure is a PGO build: `wado run` and `wado compile` apply
the profile in the benchmark's `pgo/` by default. `benchmark-all` runs each one
again as its `(no-pgo)` row, which `wado_rows` in `benchmark/wado.sh` records, and
the tables list both. http-routing has no such row, and the README says so.
wasm-size has no profile, so a size change is the compiler's or the program's.

The README's PGO section compares the two builds by wall clock. It records no
fuel: `benchmark/fuel.json` is the one record of that.

`update-readme` writes that table from the same runs, by the verdict
`benchmark/tools/ab.wado` gives: `noise` where the two builds' ranges overlap.

A profile can move a row through what the program allocates, because a change of
allocation moves where collections land. `wado run --gc-log` shows that, and
`microgpt` needs a new heap sweep when it happens.

Two figures from different sessions can differ by noise alone, so a row the
user asks about is attributed by an A/B in one session: the compiler that
measured the README against this one, with `WADO_BIN` and `ab.wado` (see the
`wado-performance` skill). If the verdict is `noise`, the A/B cannot tell the
two apart, and there is nothing to attribute. Otherwise read the verdict on its `(no-pgo)` row. If that moved too, the
compiler moved it apart from PGO. If not, PGO moved it: either the row's `pgo/`
file, or how the compiler uses a profile, such as the thresholds in `pgo.rs` or
the inliner's hot price. `git log` on each shows what changed, and when both
did, isolate them before naming one. http-routing has no `(no-pgo)` row, so its
A/B, which `benchmark/http_routing/README.md` states, ends at the first verdict.

`mise run update-baselines` records the profiles again, so a branch's
profiles match its code once it goes up for review.

## Sweeping a compiler knob

`WADO_BENCH_FLAGS` is appended to every `wado compile` / `wado run` the harness
issues, so an arm costs a benchmark run rather than a rebuild:

```sh
set -e  # a failed arm would leave pick.wado choosing among the rest
for t in 13 20 32; do
  BENCH_OUT=results/thr$t.jsonl WADO_BENCH_FLAGS="--optimize-inline-threshold $t" mise run benchmark-all > scratchpad/thr$t.log 2>&1
done
cd benchmark && wado run tools/pick.wado -- results/thr{13,20,32}.jsonl
```

Read the sweep with `pick.wado` the same way as a best-of-three: it keys rows by
(benchmark, implementation, phase), so its `runN` column names the winning arm
per row, in the order the files were given. Only a knob both `wado compile` and `wado run` accept can be swept this
way, since the harness passes the flags to both. A knob only the engine reads,
such as `--function-alignment`, goes in `WADO_RUN_FLAGS`, which the harness
appends to `wado run` and `wado serve` alone. The knob a sweep settles on is
a default in `optimize.rs`, not a flag the README's numbers were taken under —
re-run the suite unflagged before updating the tables.

Comparing the settled default against `origin/main` is a different measurement,
and `WADO_BIN` plus `ab.wado` is how: see the `wado-performance` skill.

## Reading output

Each program prints one JSON record per phase, as `core:benchmark` does:
`benchmark`, `phase`, `iterations`, `elapsed_ns`, `work_per_iter` and `unit`
(zlib has two phases, `compress` and `decompress`). The rows of one comparison
share `benchmark`, and `benchmark/wado.sh` adds `impl` and `wado` as it
records them. The iteration count auto-calibrates to ~1s, so there is no total
to report. `-D benchmark.format=text` makes a Wado program print the rate and
ms/iter for a person instead. The unit is the benchmark's own (numbers, px,
conversions, `B` for bytes); `vs best` = this row's ms/iter / the fastest
row's.

Report a change between two measurements with improvement as positive: `+9%`
means faster, `-13%` slower. This is the sign `ab.wado` prints.

Each benchmark prints the implementations it compared, so read them off the run
rather than from a list here. Two are conditional: the ANTLR4 rows for
`sqlite-parse` and `gale-gen` are skipped when `java` is absent, and the run
says `SKIP:` when it drops one.

## Workload sizing

Benchmarks auto-calibrate their iteration count to run ~1s, so no manual
denomination is needed. A workload whose single iteration approaches that
reports one iteration and stops averaging — shrink its problem size, across
every language implementation of that benchmark, until it calibrates again.

## Notes

- Tool versions come from mise, not the system.
- Cloud VMs are noisy; best-of-three absorbs the drift.
