---
name: pull-request
description: Applies to creating or editing any pull request. Read this skill every time, rather than relying on memory of it.
---

## Prerequisites

- The branch has been through `/cr` at least once. Run it before opening the
  pull request, not after: a review answered once the PR is up lets a branch
  that is still changing be merged.

## First: a question you asked is a stop

If even one question you put to the user is still unanswered, stop here. Do not
open a pull request, do not edit one, do not write a title or a description.
End the turn by asking each question again in full: what it is about, the
options, and your recommendation. The user may not remember it, and "the open
question" or a count of them gives nothing to answer.

A pull request never goes out with an open question behind it. "The rest is
ready" is not a reason to proceed, and neither is a question that looks minor:
the user decides what is minor.

## Check mergeability

Run the conflict check of the `git-upstream-sync` skill before any step below,
and resolve a conflict with that skill.

## Before writing

Read the branch's own changes, generated files left out:

```sh
git diff origin/main...HEAD -- $(tools/changed-sources.sh)
```

The title and description come from that diff and the user's decisions
(§ Description), and from nothing else in the session.
`tools/changed-sources.sh` drops what `.gitattributes` marks
`linguist-generated` or `linguist-vendored`, which is where a regenerated corpus
or a fetched one would otherwise bury the change the PR is actually about. Say
in the description that the generated output was regenerated, not what moved
inside it.

## Title

A short summary of the value the branch creates, not of what was edited or how
it works. A reader scanning a list of PRs is deciding whether to care. A gain
that was measured is stated with its size.

`<type>(<scope>): <the value>`

If the branch is worth more than one thing, name the largest and leave the rest
to the description.

`type` is one of these, with `!` for a breaking change. The scope is optional.
`.claude/hooks/pr-conventions.mts` reads the types from this list.

- `feat`
- `fix`
- `docs`
- `perf`
- `refactor`
- `chore`

## Description

Write about the value the branch creates, and nothing about the trial and error
of the session that made it.

Open with that value, in a paragraph a reader can stop after: what is better
once this is merged, and by how much. `main` before and after the branch is what
shows it, so compare the two. Mechanism comes after, under headings.

What the session tried, dropped, got wrong or changed in review is not in the
branch's value, and the commit history holds it. Cut each sentence that only
someone who followed the session would miss.

The user's decisions are the exception. State each decision about this branch
that the user gave a reason for, and the reason, even if the decision was to
leave something unchanged. The diff does not show the reason. Never invent one.

If the branch obviously closes a known issue, add a closing keyword
(`Closes #N`). Do not go looking for one to attach.

No need to include a test section. CI runs the full test suite.

Angle brackets need nothing but a code span: `` `t_<Name>` `` renders as
written. The GitHub MCP server drops them and HTML-escapes quotes in the text it
reads back. Check `gh pr view <N>` before believing the description is broken,
and never rewrite prose to work around it.

## Review the draft

A first draft follows the shape of the work: a heading for each thing that
happened, at the length it took to do. Write the draft to a file, and open or
edit nothing until this review is posted in the chat:

1. The title alone, and what a reader who knows nothing of the branch learns
   from it: what gets better, for whom, and by how much. If the answer needs
   the description or the diff, rewrite the title and answer again.
2. The same for the description's first sentence.
3. The sentences cut because they tell the session's story, or because a reader
   would skip them.
4. Each of the user's decisions, and the sentence that states it with its
   reason. Reread the user's messages to find them.

## Just before opening

Check mergeability again, as above: `main` moves while these steps run.

Then run `mise run update-baselines` and commit the update, the released
packages' profiles included. CI's `tidy` job records the fuel and the profiles
again on every push, but only this step updates the coverage baseline. CI fails
on any difference from either one: the stdlib coverage, a region a test now
reaches included, and the fuel benchmarks.
`wado-compiler/lib/AGENTS.md` says what the coverage baseline may change.

## After opening

Read the title and description back with `gh pr view <N>`, after opening the
PR, after each edit of either and after each later decision of the user. Read
what GitHub holds, not the draft: a reused `--body-file` posts whatever it last
held. Check the text against this branch's diff and the user's decisions, and
correct a mismatch with `gh pr edit <N>`.

Subscribe to the PR with `subscribe_pr_activity`. Handle every event it
delivers; skipping one is a decision you state.

If the tool is unavailable, check the PR status and its review comments every
10 minutes instead. Stop once the review has settled and CI passes.

Keep checking mergeability (`mergeable_state`). Who resolves a conflict depends
on the files `tools/merge-conflicts.sh` lists:

- Only files that `git check-attr merge` calls `regenerated`: `merge-main.yml`
  does, on each push to `main`. It merges `main` into the branch, and `tidy`
  writes the files again. Leave it to them, and pull before your next push. If
  the workflow's run for that push has ended and the conflict is still there,
  its log says why, and the conflict is yours.
- Any other file among them: you do, with the `git-upstream-sync` skill.

The user puts the PR into the merge queue, and a conflict takes it out: nothing
resolves one inside the queue. Once it is resolved and pushed, by you or by the
workflow, put the PR back by turning auto-merge on:
`gh api -X PUT repos/{owner}/{repo}/pulls/<N>/ccr/auto_merge -f merge_method=merge`.
Do so only for a PR the user had queued and only where the conflict is why it
left. One that left for a failed test, or that a person took out, stays out. If
the resolution needed a design decision, ask the user first.

Answer a review, human or bot, with the `code-review-response` skill.

Turn the PR back into a draft while you answer a review, so nobody merges a
branch that is still changing. Make it a draft before the first fix, and mark
it ready once the fixes are pushed and the reply is posted: with
`mcp__github__update_pull_request` (`draft: true`, then `false`), or
`gh pr ready --undo <N>` and `gh pr ready <N>` where `gh` reaches GraphQL.
Answer a review thread with `mcp__github__add_reply_to_pull_request_comment`.
A PR that was already a draft stays one: whoever made it a draft marks it
ready.
