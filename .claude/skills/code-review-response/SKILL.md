---
name: code-review-response
description: "How to answer code review feedback, from any reviewer. A fixed sequence: verify each finding against a primary source, find its class by search, close the class at the one place that decides, then /distill and the replies. Invoke when responding to review comments on a pull request, or to the findings of a /code-review run."
---

# Answering a code review

A finding is a claim to verify, and a sample of a class. Fix the class, so no
review finds it again.

## Steps

Post each step's output before starting the next. Edit no code before step 3
is posted.

1. Verify. For each finding, quote the primary source that settles it. Act on
   a finding that a caller can reach or that breaks a cited project rule. Skip
   the rest and say why. A path no caller reaches gets no handling, however
   cheap: code for a case that cannot happen tells the next reader it can.
2. Find the class. Write the rule the code must obey. Search for every place
   that decides what the rule constrains, matching how it decides, not the
   name the finding used. Post the search command and its output.
3. Plan. Name the one place that will decide, and how every other hit will
   call it. The plan is right only if a caller written tomorrow, in today's
   style, cannot break the rule.
4. Fix. Write a test that fails against the defect, then make the change.
   Rerun step 2's search: every hit must be the deciding place or a caller of
   it.
5. Commit, invoke `/distill`, run the tests.
6. Reply to each finding with what was done, or why nothing was. Give the user
   the same account, skips included.
7. Weigh the smell. Report the smells the response removed and the ones it
   added. Remove every smell it added. Then weigh the whole branch the same
   way. A response that adds more smell than it removes is worse than none:
   revert it, and correct its reply. The final report ends with this sentence,
   and with no other: "このブランチおよびレビュー対応で増えたsmellはありません".

A finding that comes back means step 2's search missed: redo it from there.

## What goes to the user

Only what no rule decides, or work beyond the branch's goal. Give a
recommendation and wait.
