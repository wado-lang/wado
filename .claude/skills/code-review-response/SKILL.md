---
name: code-review-response
description: "Applies to answering any code review finding, from any reviewer: review comments on a pull request, or the findings of a /code-review run. Read this skill every time, rather than relying on memory of it."
---

# Answering a code review

A finding is a claim to verify, and a sample of a class. Fix the class, so no
review finds it again.

## Steps

Post each step's output before starting the next. Edit no code before step 3
is posted.

1. Verify. For each finding, quote the primary source that settles it. Act on
   a finding that an ordinary use runs into, naming that use, or that breaks a
   cited project rule. Skip the rest and say why: a path that only a setup
   built to reach it takes is not worth polishing, however cheap the fix.
2. Find the class. Write the rule the code must obey. Search for every place
   that decides what the rule constrains, matching how it decides, not the
   name the finding used. Post the search command and its output.
3. Plan. Write the code as if the finding had been known before its first
   line. Name the one place that decides, how every other hit calls it, and
   the assumption in today's code that made the finding possible. The plan
   removes that assumption. One that keeps it and handles the case it missed
   is an exception: plan again. The plan is right only if a caller written
   tomorrow, in today's style, cannot break the rule.
4. Fix. Write a test that fails against the defect, then make the change.
   Rerun step 2's search: every hit must be the deciding place or a caller of
   it. Commit.
5. Reread `git diff origin/main...HEAD` as the person who changes this code
   next. Name the place most likely to mislead them, and the wrong code they
   would write there. If the branch made or spread it, it is a finding: take
   it through step 2. Go on once the worst place left is not the branch's.
6. Invoke `/distill`, run the tests.

A finding that comes back means step 2's search missed: redo it from there.

## What goes to the user

Only what no rule decides, or work beyond the branch's goal. Give a
recommendation and wait.
