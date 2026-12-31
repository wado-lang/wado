---
name: ci-timing
description: Applies to any question about how long GitHub Actions jobs and steps took, and which pull request made CI slower. Read this skill every time, rather than relying on memory of it.
---

# CI Timing

`ci-times.mjs` reads run, job and step timings from the GitHub API with `gh`.
Run it with mise's Node, and redirect its output to a file in `scratchpad/`:
a sweep over a month makes hundreds of API calls.

## Find When a Job Got Slower

Sweep the merge queue's runs, one row per run, oldest first:

```sh
mise exec -- node .claude/skills/ci-timing/ci-times.mjs \
  --since 2026-09-01 --job '^Test \(' --step stdlib \
  > scratchpad/ci-times.tsv
```

The test jobs are the shards of `tools/test_targets.wado`, named by number, so
the same name holds other targets after a rebalance. Sweep by `--step` across
one: a step belongs to a target, wherever that runs. Before 2027, a job was
named by what it held, such as `Test (Rust)` and `Test (O2)`.

Each matched job prints as `name=STEP/JOB` in seconds. `-` means the step did
not run or there was no `--step`. The row ends with the pull
request, by its number in the queue or by the title of a run on `main`. Look for the row where a job's total steps up
and stays up.

Only the queue's runs give a clean timeline: each one is a single merge. A
`cancelled` one was replaced, so skip it. The queue began on 2026-12-29. Before
that, sweep `--branch main --event push`, whose runs have tested only what came
around the queue since.

## Find Which Step Grew

The job total can grow while the step you guessed stays flat. A step that a
pull request added is invisible to `--step`. Print every step of the runs on
either side of the jump and compare them:

```sh
mise exec -- node .claude/skills/ci-timing/ci-times.mjs --sha <before> --job 'Test \(7/10\)'
mise exec -- node .claude/skills/ci-timing/ci-times.mjs --sha <after>  --job 'Test \(7/10\)'
```

`--sha` finds the queue's run; before 2026-12-29 it needs `--event push`.
`--run <run id>` does the same for any run.

## Read the Numbers

- Hosted runners vary from run to run. Several runs on each side of a jump
  show a real change. A single run does not.
- The slowest job sets how long CI takes. A step that grew in a job that
  finishes early does not slow CI down.
- A test step grows as tests are added. Compare its growth with the growth in
  the count of what it runs (`wado-compiler/tests/fixtures/*.wado`, `test`
  blocks under `wado-compiler/lib/`) before calling it a regression.
