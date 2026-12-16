---
name: coverage-investigation
description: Applies to any question about what the wado-compiler crate's tests do and do not reach, dead code included, and to improving that coverage. Read this skill every time, rather than relying on memory of it.
---

## Coverage Investigation Methodology

### Step 1: Collect Coverage Data

Use `cargo-llvm-cov` to generate line-level coverage. The tool must be installed via `cargo install cargo-llvm-cov`.

Each `cargo llvm-cov` that is not `report` runs the whole test suite again, so
run the tests once and read every report from that run:

```sh
cargo llvm-cov clean --workspace   # a stale profile would merge into this run
cargo llvm-cov --no-report -p wado-compiler -p wado-compiler-tests
cargo llvm-cov report --html                                   # target/llvm-cov/html/
cargo llvm-cov report --json --output-path scratchpad/cov.json
jq '.data[0].totals.lines' scratchpad/cov.json                  # overall
```

### Step 2: Identify Low-Coverage Files

Sort files by uncovered line count to find the biggest improvement opportunities:

```sh
jq -r '.data[0].files[] | "\(.summary.lines.count - .summary.lines.covered)\t\(.summary.lines.percent | round)%\t\(.filename)"' \
  scratchpad/cov.json | sort -rn | head -30
```

### Step 3: Classify Coverage Gaps

For each low-coverage file, classify gaps into categories:

| Category                   | Action                                  | Coverage Impact                       |
| -------------------------- | --------------------------------------- | ------------------------------------- |
| Dead code                  | Delete it                               | Immediate improvement, no test needed |
| Untested language features | Add e2e test fixtures                   | Medium effort, high impact            |
| Error handling paths       | Add `compile_error` test fixtures       | Low effort                            |
| Optimizer-specific paths   | Add `wir_expect`/`wir_not_expect` tests | Medium effort                         |
| Edge cases in codegen      | Add targeted e2e tests                  | Varies                                |

### Step 4: Analyze a Specific File

To see exactly which lines are uncovered in a file:

```sh
cargo llvm-cov report --lcov --output-path scratchpad/lcov.info   # from the same run
```

The HTML report from Step 1 shows the same per line.

### Step 5: Add E2E Tests

`wado-compiler/AGENTS.md` says how to write a fixture.

### Step 6: Verify Improvement

After changes, run Step 1 again and compare
`jq '.data[0].totals.lines.percent' scratchpad/cov.json` with the earlier total.
Locally only O0 and O2 run unless `WADO_FULL_TEST=1`; CI runs every level.
