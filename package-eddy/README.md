# Eddy

Eddy is a code review bot written in Wado. It runs on the Anthropic API for
now; later, models from several providers will review a change together,
exchanging opinions.

What runs today is one model over one branch, from the command line; the
rest of the pipeline [the design notes](./docs/design.md) describe is not
implemented yet.

## Reviewing a Branch

From the repository root, with `CLAUDE_API_KEY` set and the branch committed:

```sh
mise run eddy-review             # the reviewers read; a reproducer per candidate writes a test and runs it
mise run eddy-review --no-run    # the candidates are reported unreproduced
```

A review takes three steps:

1. Search. Eddy cuts the change into units: each definition it touched, read
   whole from the head with the lines it added and removed marked, and the
   functions it calls in the same file. The definitions of a Rust or Wado file
   come from its parser (`package-gale-rust`, `package-wado`); a file in
   another language, or one that does not parse, is read in windows around its
   changed lines. The code comes before the tests and the most changed first.
   Up to `--reviewers` reviewers (20) each read a batch of about 7k tokens of
   them, and the units past the last batch go unread. The ten most changed
   units are read twice, in two batches. Each reviewer reviews the logic as it
   stands, so a defect the change left in place is a candidate too. They run nothing and report candidates, the
   uncertain ones included. `tools/units.wado` prints the units of a merge.
2. Triage. One call merges the candidates that name one defect and keeps the
   twenty most severe. It reads the candidates alone, not the diff, and judges
   none of them right or wrong. Where the call fails, the first twenty as the
   searches found them go on.
3. Reproduce. A reproducer per candidate kept reads the diff of the
   candidate's file and has three runs to show it with a test. Reading settles
   nothing: a candidate no run shows is not reported. Before the review Eddy
   builds the tests of each package the change touches and the `wado` binary.
   A Run that builds for longer than the API keeps its cache would otherwise
   have the whole conversation written to the cache again.

The steps run one after another, so a review takes longer than a single
reviewer would.

The findings go to stdout as JSON. Each carries its `repro`, and only a finding
whose test reproduced it again alone is reported; the record keeps the others.
Under `--no-run` the candidates are reported unreproduced. A `repro` holds:

- `patch` is the test it wrote, as a diff against the reviewed commit.
- `run` is the command that runs it: `cargo`, `mise` for a task of the
  project, or a tool `mise` installed for it such as `node`, and its
  arguments.
- `expect` is a text the failing run prints. It tells an assertion that failed
  from a test that did not compile.
- `verified` says whether the run failed with that text when Eddy tried the
  patch alone in a clean checkout, after the review. The reviewer's word is not
  taken for it.
- `output` is what that run reported.

The test asserts the right behaviour, so `git apply` and that command give
the failing test to fix against.

Each finding is also written under `scratchpad/eddy/<head>/`, numbered from 1:

- `<n>.patch` is that patch, for `git apply`.
- `<n>.md` is the body of a pull request comment for the finding. It says
  whether the finding was reproduced, and holds one shell block that checks
  out the reviewed commit, applies the patch and runs the test, so a reader
  with the repository alone reproduces it.
- `review.md` is one comment for the whole review: a table of the findings and
  what the review cost, then each finding's comment folded. It names each kind
  of step that did not finish, and it is written when the review fails too,
  with the error. A review fails when every search or every reproduction did.

Eddy reads no generated, vendored or Markdown file. A change that touches only
those is not reviewed: `review.md` says so, the report holds no finding, and
the run records nothing and prints no cost.

A finding's `line` is a line the diff shows, which is where a pull request
takes a comment on a line, or 0.

The reviewers are asked for none of this. Their instructions hold the review
alone: what to look for, and for a reproducer, to show a candidate with a test
that asserts the right behaviour. A second, smaller model (`--reporter`, Claude Haiku 5.5)
then reads each reproducer's finding, the files it wrote and the runs it made,
and names the finding's line, its test and the run that failed. Anything
about how a finding is reported goes into that second prompt, so it cannot
cost the review its attention. `--report-again` reports the last recorded
review of a commit once more, which tries another reporter on the same
findings.

Each run is also recorded as a file of its own under `reviews/<head>/` in the
repository's wiki, which holds every review of that commit: outcomes are what
Eddy learns from, and an outcome needs the finding it answers.
`mise run eddy-review` clones the wiki into `scratchpad/wiki` and writes the
record there. It pushes nothing; the
[`eddy` skill](../.claude/skills/eddy/SKILL.md)'s steps push the record.

A run ends by printing what it cost to stderr, the total and each model's
share, in US dollars:

```text
cost: $0.6020 (claude-opus-5-5 $0.6000, claude-haiku-5-5 $0.0020)
```

The record holds the tokens each model took, not the dollars: `src/cost.wado`
prices them at Anthropic's list prices when the line is printed, so a price
that changes is corrected in one table. A model the table does not list is
named as unpriced, and the total is then a lower bound.

The lines after it say where the money went: each reviewer's cost, split
into its output, its prompt, and the results of each tool it called. A
result is charged for its cache write and for every later turn that reads it
back, so a large result read early shows as the expensive one.
`tools/spend.wado` prints the same for a recorded review or an evaluation
file:

```sh
wado run package-eddy/tools/spend.wado -- scratchpad/wiki/reviews/<head>/<review>.json
```

In a Claude Code session the `eddy` skill runs
the review and hands the findings to `code-review-response`.

## Reviewing a Pull Request

A person with write access to the repository comments `@wado-bot review` on a
pull request, or dispatches the `Eddy` workflow with its number. The workflow
also starts by itself on such a person's pull request, when CodeRabbit's
commit status says its review of the head was rate limited. A head that
already carries an `Eddy` check is not started again this way.

The `Eddy` check on a head says whether a review ran, not what it found:

| Check       | Meaning                                                     |
| ----------- | ----------------------------------------------------------- |
| Skipped     | The head was rate limited, and its author cannot write.     |
| In progress | A review is queued or running.                              |
| Success     | Eddy finished and its comment is posted, whatever it found. |
| Failure     | Eddy itself failed, an API account out of credit included.  |
| Cancelled   | The review was cancelled, or a newer one took its place.    |

The workflow reviews the pull request's head and posts `review.md` as a
comment. Eddy itself, `mise.toml` and every script come from the default
branch, so the pull request's code runs only inside Eddy's confinement. The
workflow pushes the record to the wiki, and the patches stay in the run's
artifact for 90 days, as `eddy-<pr>-<head>`.

The workflow holds no API key. With `ANTHROPIC_FEDERATION_RULE_ID` and the
rest of a Workload Identity Federation rule in its environment, Eddy trades
the job's GitHub OIDC token for a short-lived one, which the rule grants only
to `eddy.yml` on main, and mints the next before each one expires. Its
children, the reviewed code among them, get none of its environment, so they
cannot mint one.

`src/main.wado` states the options.

- [Design notes](./docs/design.md): the decisions taken, the leanings not yet
  settled, and the directions the research points.
- [Research](./docs/research-code-review-bots.md): the evidence behind them,
  from work published since August 2026.
- [Tools](./docs/tools.md): what a reviewer agent reads and checks a change
  with, built and wanted.
- [TODO](./TODO.md): open work that is not a direction, such as performance.
