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
   a finding that breaks a cited project rule, or whose path an ordinary use
   takes: name that use. That a path can be reached is not enough. One that
   only a setup built to reach it takes is not worth polishing, however cheap
   the fix: skip it and say so. Code for a case almost nobody meets tells the
   next reader it matters.
2. Find the class. Write the rule the code must obey. Search for every place
   that decides what the rule constrains, matching how it decides, not the
   name the finding used. Post the search command and its output.
3. Plan. Name the one place that will decide, and how every other hit will
   call it. The plan is right only if a caller written tomorrow, in today's
   style, cannot break the rule.
4. Fix. Write a test that fails against the defect, then make the change.
   Rerun step 2's search: every hit must be the deciding place or a caller of
   it.
5. Weigh the smell. Report the smells the response removed and the ones it
   added. Remove every smell it added. Then weigh the whole branch the same
   way. A response that adds more smell than it removes is worse than none:
   revert it.
6. Commit, invoke `/distill`, run the tests. The final report ends with these
   two sentences, and with no others: "Every place that decides what the rule
   constrains now calls the one that decides it. Neither the branch nor the
   review response added a smell."

A finding that comes back means step 2's search missed: redo it from there.

## What goes to the user

Only what no rule decides, or work beyond the branch's goal. Give a
recommendation and wait.
