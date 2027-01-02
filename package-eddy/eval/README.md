# Evaluation Set

Candidate entries for Eddy's offline evaluation set, mined from this
repository's own history. This repository fixes forward and almost never
reverts, so the defects come from fix pull requests rather than reverts.

## Files

- `szz.json` is the SZZ census. For every pull request titled `fix` that
  merged into `main`, it holds the pull requests that last wrote the lines the
  fix changed, by `git blame -w`, with line counts. `addsTest` says whether the
  fix touched a test. Generated and vendored files, tests and Markdown are left
  out of the blame.
- `judged.json` (Claude Opus 5.5) and `judged-sonnet.json` (Claude Sonnet 5.5)
  hold a model's verdict on each pair whose top pull request holds at least
  half of the blamed lines. Each verdict says whether the fix corrects a
  defect, whether the blamed pull request introduced it, and whether a reviewer
  reading only that pull request's diff could have pointed at it.
- `checked.json` holds a second check of the 26 pairs both judges call usable,
  by Claude reading the diffs and the repository history. Each answer is
  `yes`, `no`, `unsure` (left for a person), or `na`. An `unsure` pair carries
  the `ask` class that kept it open.
- `baseline.json` holds a one-pass review of each of the 15 usable entries,
  three runs each: the reviewer reads the culprit pull request's whole diff,
  and a grader says whether a finding names the defect the fix corrected.
- `agentic.json` holds the same review by an agent that also reads the
  repository as it stood once the culprit merged, through Eddy's Read, Grep and
  Glob tools. Each run records the tool calls and the token usage.
- `symbols.json` holds the agent's review with FindSymbol and FindReferences
  added. The review prompt names them and says what they are for.
- `run.json` holds the agent's review with Write and Run added, on the three
  entries no review had found. Each Run call keeps its output.
- `reproduce.json` holds the same review of #1697 and #1680 with a prompt that
  has the reviewer reproduce every finding before it reports one, within a
  budget of Run calls.
- `run-confirmed.json` and `reproduce-confirmed.json` say, for each finding
  of those reviews, whether one of its own runs reproduced it, as
  `confirm.wado` graded it from the runs' output.

The model reads both diffs whole, generated, vendored and Markdown files left
out. A pair with a diff past `diff_limit` (2,000,000 bytes) gets an error
instead of a verdict, since clipping it may cut the part that shows the defect.
Every pair fits under that limit. A rerun judges only the pairs left unsettled.

An entry is usable when all three verdicts hold. Its review input is the
culprit's diff, and its expected finding is the defect the fix names.

## Reproducing

From the repository root:

```sh
git fetch --unshallow origin main   # in a shallow clone
wado run package-eddy/tools/szz.wado -- package-eddy/eval/szz.json
CLAUDE_API_KEY=... wado run package-eddy/tools/judge.wado -- \
    package-eddy/eval/szz.json 0.5 package-eddy/eval/judged.json
CLAUDE_API_KEY=... CLAUDE_MODEL=claude-sonnet-5-5 wado run package-eddy/tools/judge.wado -- \
    package-eddy/eval/szz.json 0.5 package-eddy/eval/judged-sonnet.json
CLAUDE_API_KEY=... wado run package-eddy/tools/baseline.wado -- \
    package-eddy/eval/szz.json package-eddy/eval/checked.json \
    package-eddy/eval/judged.json package-eddy/eval/baseline.json
CLAUDE_API_KEY=... wado run -D tools=true package-eddy/tools/baseline.wado -- \
    package-eddy/eval/szz.json package-eddy/eval/checked.json \
    package-eddy/eval/judged.json package-eddy/eval/agentic.json
CLAUDE_API_KEY=... PATH=/usr/bin:$PATH wado run --net all \
    --process-read "$HOME/.cargo" --process-read "$HOME/.rustup" \
    -D tools=true -D symbols=true package-eddy/tools/baseline.wado -- \
    package-eddy/eval/szz.json package-eddy/eval/checked.json \
    package-eddy/eval/judged.json package-eddy/eval/symbols.json
CLAUDE_API_KEY=... PATH=/usr/bin:$PATH wado run --net all \
    --process-read "$HOME/.cargo" --process-read "$HOME/.rustup" \
    -D tools=true -D run=true -D only=1915 package-eddy/tools/baseline.wado -- \
    package-eddy/eval/szz.json package-eddy/eval/checked.json \
    package-eddy/eval/judged.json scratchpad/run-1915.json
```

`run.json` joins three such runs, `only` set to 1915, 1697 and 1680, and
`reproduce.json` two, 1697 and 1680. Both ran the prompt as it stood before a
finding carried a `repro`, so a rerun does not give these files back. Each
`*-confirmed.json` is `confirm.wado` over one of them:

```sh
CLAUDE_API_KEY=... wado run package-eddy/tools/confirm.wado -- \
    package-eddy/eval/reproduce.json package-eddy/eval/reproduce-confirmed.json
```

Run
builds the tree with the toolchain its `rust-toolchain.toml` names. A child
cannot write `~/.cargo` or `~/.rustup`, so first run `cargo fetch` in a
checkout of each culprit's merge, which installs that toolchain too.

They run `git` and `rg` through `core:process`, which needs no flag: the
repository is the directory `wado run` grants. Both must be installed system
wide, such as under `/usr/bin`: a child may run only programs in the system
baseline, not one under `$HOME`. A `PATH` that finds a shim first, such as
mise's `rg`, leaves every Grep call failing, hence `/usr/bin` ahead of it. The
symbol run also runs `rust-analyzer`, which lives under `$HOME/.cargo` and
reads the toolchain under `$HOME/.rustup`. A rerun tops each entry up to its
run count but does not compare the prompt, so a prompt change needs a new
output file. The
agent's tree is one `git worktree`, `scratchpad/eddy-tree`, checked out again
for each entry, so `cargo`'s build of the files two entries share stays fresh.

## Findings So Far

- Blame alone is wrong more often than right. Of the pairs above the 50% share,
  most "fix" pull requests do correct a defect, but about half blame a pull
  request that only moved or reformatted the lines, such as a refactor that
  relocated a function.
- `git blame -M -C`, which follows moved and copied lines, does not take the
  movers out. It changes the top culprit of 26 fix pull requests but only 3 of
  the 54 pairs a run over all 97, long diffs clipped, found moved rather than
  introduced, and it shrinks the
  pairs above a 50% share from 97 to 84. The census blames with `-w` alone.
- The usable yield is about the same at a 50% share as at 80%, so the share
  threshold does little; the model check is what filters.
- The judge is not deterministic. Two runs over the 43 pairs above an 80% share
  found 16 and 17 usable entries, and three entries changed sides. Its verdicts
  need a human sample before they count.
- The two models agree on the yield but not on the entries. The table counts
  the 96 pairs both models judged. They disagree mostly on whether the culprit
  introduced the defect and whether its diff shows it, rarely on whether the
  fix fixes a defect (7 pairs).

  | Pairs                       | Opus 5.5 | Sonnet 5.5 | Both |
  | --------------------------- | -------: | ---------: | ---: |
  | Defect fix                  |       83 |         90 |      |
  | Introduced by the culprit   |       46 |         61 |      |
  | Visible in the culprit diff |       47 |         44 |      |
  | Usable                      |       38 |         43 |   26 |
  | Usable, fix adds a test     |       30 |         29 |   18 |

  The models give the same usable-or-not answer on 67 of the 96, while each
  model alone keeps its answer on 86 (Opus) and 84 (Sonnet) of the 96 across
  two runs, one of them on diffs that ignored whitespace. The 26 both call
  usable are the strongest candidates for the human sample.
- The history check finds what the judges cannot. They read two diffs, so
  they take a culprit's lines as its own work. Of the 26, the check keeps 15,
  rejects 4 and leaves 7 open:

  | Pairs                                                                                         | Count |
  | --------------------------------------------------------------------------------------------- | ----: |
  | Usable                                                                                        |    15 |
  | Not a defect fix (a feature)                                                                  |     1 |
  | Defect from another pull request (a later redesign, refactor, or code the culprit only moved) |     3 |
  | Open: the culprit's new check left a gap that predates it                                     |     3 |
  | Open: a dev-environment cache miss, not wrong behaviour                                       |     2 |
  | Open: a conformance sweep fixing several defects at once                                      |     2 |

  The open pairs are not noise. They mark the cases a single-diff verdict cannot
  settle, so they stay as data whichever way a person decides them.
- Sonnet 5.5 sometimes answers with malformed JSON, such as a field given
  twice. Such a pair gets an error, and a rerun judges it again.
- A one-pass review by Opus 5.5 finds the defect in 23 of 45 runs, and in 10
  of the 15 entries at least once. It reported 200 findings in all, about 4 a
  run. The table counts runs that hit, out of 3:

  | Hits | Entries                                 |
  | ---: | --------------------------------------- |
  |    3 | #686, #1142, #1190, #1204, #1529, #1915 |
  |    2 | #1672                                   |
  |    1 | #1223, #1585, #2310                     |
  |    0 | #1088, #1112, #1313, #1680, #1697       |

  A miss is not one kind. On #1112 and #1313 the defect needs knowledge outside
  the diff: tagpr's config format, and the names the wasm-size runner writes.
  On #2310 the reviewer fills its 10 slots with other formatter bugs. Only one
  run in three hits for a third of the entries, so a single run says little
  about a change to the reviewer. Whether the other findings are real is not
  measured yet.
- An agent that reads the tree with tools finds the defect in 29 of 45 runs,
  and in 12 of the 15 entries at least once, against 23 and 10 for one pass.
  Both reviews ran Opus 5.5 at its default effort, once each over the set. The
  table counts runs that hit, out of 3:

  | Entry | One pass | Agent |
  | ----- | -------: | ----: |
  | #686  |        3 |     3 |
  | #1088 |        0 |     1 |
  | #1112 |        0 |     1 |
  | #1142 |        3 |     3 |
  | #1190 |        3 |     3 |
  | #1204 |        3 |     3 |
  | #1223 |        1 |     3 |
  | #1313 |        0 |     3 |
  | #1529 |        3 |     3 |
  | #1585 |        1 |     2 |
  | #1672 |        2 |     2 |
  | #1680 |        0 |     0 |
  | #1697 |        0 |     0 |
  | #1915 |        3 |     0 |
  | #2310 |        1 |     2 |

  The agent made 384 tool calls over 373 turns, most of them Grep, and the
  45 runs read 37 million cached input tokens. #1313 turns from never to always:
  the names the wasm-size runner writes are in the tree, not the diff. #1915
  turns the other way. Its runs spend over 20 calls each tracing how a call
  passes its receiver, and then report only one or two findings, none of them
  the shifted labels. Reading can talk the reviewer out of a finding that was
  right.
- FindSymbol and FindReferences do not raise the hit rate. With them the agent
  finds the defect in 28 of 45 runs, and in the same 12 of the 15 entries.
  The table counts runs that hit, out of 3:

  | Entry | Agent | With symbols |
  | ----- | ----: | -----------: |
  | #1088 |     1 |            1 |
  | #1112 |     1 |            3 |
  | #1223 |     3 |            2 |
  | #1585 |     2 |            1 |
  | #1672 |     2 |            2 |
  | #2310 |     2 |            1 |

  The other nine entries score the same: 3 each, except 0 for #1680, #1697
  and #1915. The differences are within what three runs vary by. The agent
  made 358 tool calls over 345 turns. Of them, 18 were FindSymbol or
  FindReferences, in 12 of the 45 runs, and 181 were Grep. Without the prompt
  naming them, one run over the set called them 10 times. The runs read 32
  million cached input tokens. The three entries no review finds are missed in
  reasoning about the change, not in locating a definition or its uses.
- Running the code turns #1915 from never to always. With Write and Run, the
  agent writes a test into `wado-lsp/tests/`, runs it, and reports the shifted
  labels as what it saw: the hint `k:` on `&p` in `P::sum(&p, 2)`. Without
  Run, reading talked it out of that finding. The table counts runs that hit,
  out of 3:

  | Entry | Agent | With symbols | With Run | Runs that called Run |
  | ----- | ----: | -----------: | -------: | -------------------: |
  | #1680 |     0 |            0 |        0 |                    0 |
  | #1697 |     0 |            0 |        1 |                    0 |
  | #1915 |     0 |            0 |        3 |                    3 |

  #1697's hit came from reading alone. Neither its runs nor #1680's called Run:
  #1697 is a parser generator's lowering, where a check needs a grammar that
  reaches the case, and #1680 is a race with a concurrent delete. The #1680
  runs end in 3 to 5 turns.
- Asked to reproduce every finding, the reviewer runs code on every entry, and
  what it reports is what it saw. It still misses #1697's and #1680's known
  defects, but finds other defects of those changes and shows each one:

  | Entry | Findings | Reproduced | Distinct defects reproduced |
  | ----- | -------: | ---------: | --------------------------: |
  | #1697 |        5 |          5 |                           2 |
  | #1680 |       15 |         13 |                           7 |
  | #1915 |        6 |          6 |                           5 |

  #1915's row counts `run.json`'s second and third runs, which kept their
  output, and includes the known defect, reproduced in both. #1697's two are a
  required `(a|b)+` group that matches nothing without an error and an empty
  rule's reversed span, and the first one's test passes on today's `main`, so a
  later change fixed it. #1680's are in
  Kiln's output reconcile and cache: a nested output directory's files
  deleted, a cache hit across a generator or output-directory change, and
  `read-file` reading outside the project. The grader counts only the known
  defect, so these earn nothing there.

## To Do

- [ ] Mine `fix:` commits inside other pull requests, not only pull requests
  titled `fix`.
- [ ] Have a person settle the open pairs in `checked.json`, then sample the
  ones Claude settled.
- [ ] Split off the held-out part that learning never sees.
- [ ] Measure the precision of the baseline's other findings, not only whether
  it hits the known defect. `confirm.wado` does it for a review that runs code.
- [ ] Score a review by the defects it reproduces as well as the known one.
- [x] Give the agent a tool over the language service, and measure it against
  `agentic.json`.
- [ ] Find why #1680 and #1697 are missed by every review.
- [ ] Run the whole set with Run, to see whether running costs the entries
  reading already finds.
- [ ] Keep a reviewer's test from reaching past the tree: Run's child may read
  the whole repository, so a test that runs `git log` sees the later commits,
  and one that reads `package-eddy/eval/` sees the known defects. Run's child
  needs a grant of the snapshot alone.
