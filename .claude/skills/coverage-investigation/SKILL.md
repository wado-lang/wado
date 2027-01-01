---
name: coverage-investigation
description: Applies to any question about what the wado-compiler crate's tests do and do not reach, dead code included, and to improving that coverage. Read this skill every time, rather than relying on memory of it.
---

# Coverage Investigation

## Measure

```sh
cargo install cargo-llvm-cov && rustup component add llvm-tools   # once
cargo llvm-cov clean --workspace   # an earlier profile would merge into this one

# Each a background job, one at a time; the profiles add up. e2e takes over an hour.
cargo llvm-cov --no-report --ignore-run-fail -p wado-compiler > scratchpad/cov-unit.log 2>&1
cargo llvm-cov --no-report --ignore-run-fail -p wado-compiler-tests --test e2e > scratchpad/cov-e2e.log 2>&1
cargo llvm-cov --no-report --ignore-run-fail -p wado-compiler-tests \
  --test integration --test format --test emi > scratchpad/cov-rest.log 2>&1

cargo llvm-cov report --json --skip-functions --output-path scratchpad/cov.json
cargo llvm-cov report --lcov --output-path scratchpad/cov.lcov
```

- `--ignore-run-fail` measures past a failing test, so read the logs for failures.
- Edit no source until you have read the reports: they name its lines.
- The fixtures run at `-O2`. To add another level, append
  `-- --include-ignored fixture_test_o0` to the e2e command and run it as well.

## Read

The compiler's total. The report's own `totals` counts other crates too:

```sh
jq '[.data[0].files[] | select(.filename | contains("/wado-compiler/src/")) | .summary.lines]
  | {count: map(.count) | add, covered: map(.covered) | add}' scratchpad/cov.json
```

The files with the most uncovered lines:

```sh
jq -r '.data[0].files[] | select(.filename | contains("/wado-compiler/src/"))
  | "\(.summary.lines.count - .summary.lines.covered)\t\(.summary.lines.percent | round)%\t\(.filename)"' \
  scratchpad/cov.json | sort -rn | head -30
```

The uncovered lines of one file:

```sh
F=wado-compiler/src/tir_place.rs
awk -F'[:,]' -v f="/$F" '/^SF:/ { on = substr($0, length($0) - length(f) + 1) == f }
  on && /^DA:/ && $3 == 0 { print $2 }' scratchpad/cov.lcov |
  while read -r n; do sed -n "${n}{=;p}" "$F" | paste - -; done
```

## Act

| What reaches the uncovered line        | Do                                |
| -------------------------------------- | --------------------------------- |
| Nothing                                | Delete it; keep an `unreachable!` |
| A program the compiler accepts         | Add a fixture that runs it        |
| A program the compiler rejects         | Add a `compile_error` fixture     |
| Only another optimization level        | Leave it: CI runs every level     |
| Only another crate, such as `wado-cli` | Leave it to that crate's tests    |

"Nothing" is shown from the line's callers, never from the report.
`wado-compiler/AGENTS.md` says how to write a fixture.
