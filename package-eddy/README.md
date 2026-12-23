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
mise run eddy-review             # the reviewers read, and may write and run code
mise run eddy-review --no-run    # the reviewers only read
```

A review takes two steps:

1. Search. Eddy cuts the change into units: each definition it touched, read
   whole from the head with the lines it added and removed marked, and the
   functions it calls in the same file. The definitions of a Rust or Wado file
   come from its parser (`package-gale-rust`, `package-wado`); a file in
   another language, or one that does not parse, is read in windows around its
   changed lines. The code comes before the tests and the most changed first.
   Up to `--reviewers` reviewers each read a batch of them, and the units past
   the last batch go unread. The most changed units are read twice, in two
   batches. Each reviewer reviews the logic as it stands, so a defect the
   change left in place is a candidate too, and reports candidates, the
   uncertain ones included. Wado is young and its documentation leaves much
   unsaid, so a reviewer may write a test or a small program into the checkout
   and run it with `cargo`, `mise` for a task of the project, or a tool `mise`
   installed for it, to see what the code does. Each reviewer starts from the
   checkout as committed. Before the review Eddy builds the `wado` binary and
   the tests of each package the change touches, so a run does not build for
   longer than the API keeps its cache. `tools/units.wado` prints the units of
   a merge.
2. Triage. One call merges the candidates that name one defect and keeps the
   most severe as the findings. It reads the candidates alone, not the diff,
   and judges none of them right or wrong. Where the call fails, the first
   candidates as the searches found them go on.

The findings go to stdout as JSON. Each is also written under
`scratchpad/eddy/<head>/`, numbered from 1:

- `<n>.md` is the body of a pull request comment for the finding.
- `review.md` is one comment for the whole review: a table of the findings and
  what the review cost, then each finding's comment folded. It names each kind
  of step that did not finish, and it is written when the review fails too,
  with the error. A review fails when every search did.

Eddy reads no generated, vendored or Markdown file. A change that touches only
those is not reviewed: `review.md` says so, the report holds no finding, and
the run records nothing and prints no cost.

A finding's `line` is a line the diff shows, which is where a pull request
takes a comment on a line, or 0.

The reviewers are not asked for it. Their instructions hold the review alone:
what to look for. A second, smaller model (`--reporter`) then reads the
findings and the diff and names each finding's line. Anything about how a
finding is reported goes into that second prompt, so it cannot cost the review
its attention. `--report-again` reports the last recorded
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

In a Claude Code session the `eddy` skill runs the review and hands the
findings to `code-review-response`.

## Reviewing a Pull Request

A person with write access to the repository comments `@wado-bot review` on a
pull request, or dispatches the `Eddy` workflow with its number. The workflow
also starts by itself on such a person's pull request, when CodeRabbit's
commit status says that its review of the head was rate limited, skipped or
paused, whatever the reason. A comment then says that the review started, and
why. A head that already carries an `Eddy` check is not started again this way.

The `Eddy` check on a head says whether a review ran, not what it found:

| Check       | Meaning                                                     |
| ----------- | ----------------------------------------------------------- |
| Skipped     | CodeRabbit left it unreviewed; its author cannot write.     |
| In progress | A review is queued or running.                              |
| Success     | Eddy finished and its comment is posted, whatever it found. |
| Failure     | Eddy itself failed, an API account out of credit included.  |
| Cancelled   | The review was cancelled, or a newer one took its place.    |

The workflow reviews the pull request's head and posts `review.md` as a
comment. Eddy itself, `mise.toml` and every script come from the default
branch, so the pull request's code runs only inside Eddy's confinement. The
workflow pushes the record to the wiki, and the findings' comments stay in the
run's artifact for 90 days, as `eddy-<pr>-<head>`.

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
