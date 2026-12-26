---
name: eddy
description: "Applies to reviewing the branch with Eddy, the repository's own review bot (`package-eddy/`), ONLY when the user asks for it by name, never on your own initiative. Read this skill every time, rather than relying on memory of it."
---

# Reviewing the Branch with Eddy

Eddy reviews what the branch changes from its merge base with `origin/main`.
It reads the diff and a checkout of `HEAD`, so an uncommitted change is not
reviewed. Its reviewers may also write code into that checkout and run it with
`cargo`, `mise`, or a tool `mise` installed for the project.

1. Commit everything the review should see.
2. Run the conflict check of the `git-upstream-sync` skill, and resolve a
   conflict with that skill before going on. Resolving one changes the code, so
   a review of the conflicting branch reads code that will not be merged.
3. Run the review in the background, its output in files:

   ```sh
   mise run eddy-review > scratchpad/eddy.json 2> scratchpad/eddy.log
   ```

   It takes the lock the test tasks take, so no test runs beside it. With
   `no-run` as the skill's argument, add `--no-run`: the reviewers then only
   read, and it takes no lock.
4. Read `scratchpad/eddy.json`. A failed review exits other than 0, and the
   line of `scratchpad/eddy.log` that starts with `eddy:` gives the reason.
   The line that starts with `cost:` gives what the review cost, in total and
   for each model; tell the user. A line `eddy: nothing to review` means the
   branch touches only generated, vendored and Markdown files: say so and stop.
5. Push the record the run wrote, a file under `reviews/<head>/` in the wiki's
   clone `scratchpad/wiki`. That directory holds every review of the commit,
   and Eddy later learns from which of its findings were addressed. A rejected
   push takes `git -C scratchpad/wiki pull --rebase` first: every review adds
   its own file, so nothing conflicts.

   ```sh
   git -C scratchpad/wiki add reviews
   git -C scratchpad/wiki commit -qm "Record Eddy's review of $(git rev-parse HEAD)"
   git -C scratchpad/wiki push -q
   ```

   In a Claude Code cloud session the git proxy serves no wiki, so the push
   carries a token itself. The maintainer's cloud environment sets
   `GITHUB_TOKEN` to a personal access token for this; another environment
   has none unless its owner provides one:
   `git -C scratchpad/wiki -c http.extraheader="Authorization: Basic $(printf 'x-access-token:%s' "$GITHUB_TOKEN" | base64 -w0)" push -q`.
6. Answer the findings with the `code-review-response` skill. With no findings,
   say so and stop.

## Reading a Finding

A finding is a reviewer's claim: verify it as any other.

One review is not repeatable: on the evaluation set
(`package-eddy/eval/README.md`) the same change gets different findings from
run to run. So an empty list does not clear the branch.

## Requirements

- `CLAUDE_API_KEY` in the environment. `CLAUDE_MODEL` picks the reviewer.
- `git` and `rg` under `/usr/bin`.
- The main checkout, not a linked worktree: a child of `wado run` cannot reach
  a git directory outside the current one.
- Unless `--no-run`: the toolchain `rust-toolchain.toml` names and the crates
  `Cargo.lock` names, already installed and fetched, and the tools `mise.toml`
  names, already installed. The reviewer's `cargo` and `mise` cannot write
  the `cargo`, `rustup` and `mise` homes.
