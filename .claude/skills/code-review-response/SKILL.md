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
   the rest and say why.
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

<<<<<<< HEAD
A finding that comes back means step 2's search missed: redo it from there.
||||||| 19dc66ee2
1. History. One row per finding: the finding, named by its file and defect; the
   function or type it lands in; the findings that earlier rounds on this
   branch raised there, fixed or skipped. A non-empty last column means the
   earlier answer was wrong, and § Repeats applies.
2. Verification. For each finding, the primary source that settles it, quoted:
   the code, a run, a tool's output, a specification. Reasoning and memory are
   not a source. A finding without a quote is reported as unverified.
3. Verdict. Act on a finding where it gains something on a path a caller
   reaches, or where the code breaks a project rule, cited. Skip any other,
   with the reason. Who introduced the defect does not enter into it. A finding
   is weighed against the guarantee it tests, not the site it names. Where
   keeping the guarantee costs more than it is worth, narrowing it is a design
   decision for the user.
4. Classes. State each class as a rule the code must obey, then find every
   place the rule governs: the findings are a sample of it, not its extent. For
   each class, post the rule, the places, and the one change that closes it,
   made where the rule can be broken, so that no caller can break it again.

   Before posting, ask of each change whether it is a smell, or spreads one the
   code already has. Either makes it a defect, not an improvement. Redo the
   analysis and ask again until no change is either, then post.

   This is the plan, not a request: then start.
5. Fix. Change what admits each class, not the sites named. A fix is itself
   unreviewed: check what it breaks before committing it.
6. Commit, invoke `/distill`, test.
7. Reply on each thread with what was done, or why nothing was, and give the
   user the same account, skips included.

## Repeats

A first finding in a unit already calls for this: write the guarantee and its
conditions then, not after the second.

A finding that returns to a unit already answered means one of two things.

- The unit is a second implementation of an answer the codebase already
  holds. Unify the two, keeping the more precise answer of each.
- The unit keeps a guarantee whose conditions were never listed. Write the
  guarantee in one sentence, list its conditions from a primary source, and
  check every line that bears on it against each. Fix what that turns up, then
  state the conditions where the guarantee is stated.

A fix that predicts a primary source's answer, rather than asking it, does not
converge.
=======
1. History. One row per finding: the finding, named by its file and defect; the
   function or type it lands in; the findings that earlier rounds on this
   branch raised there, fixed or skipped. A non-empty last column means the
   earlier answer was wrong, and § Repeats applies.
2. Verification. For each finding, the primary source that settles it, quoted:
   the code, a run, a tool's output, a specification. Reasoning and memory are
   not a source. A finding without a quote is reported as unverified.
3. Verdict. Act on a finding where it gains something on a path a caller
   reaches, or where the code breaks a project rule, cited. Skip any other,
   with the reason. A path no caller reaches gets no handling, however cheap:
   code for a case that cannot happen is a smell the codebase keeps, and it
   tells the next reader the case can happen. Who introduced the defect does not
   enter into it. A finding is weighed against the guarantee it tests, not the
   site it names. Where keeping the guarantee costs more than it is worth,
   narrowing it is a design decision for the user.
4. Classes. State each class as a rule the code must obey, then find every
   place the rule governs: the findings are a sample of it, not its extent. For
   each class, post the rule, the places, and the one change that closes it,
   made where the rule can be broken, so that no caller can break it again.

   Before posting, ask of each change whether it is a smell, or spreads one the
   code already has. Either makes it a defect, not an improvement. Redo the
   analysis and ask again until no change is either, then post.

   This is the plan, not a request: then start.
5. Fix. Change what admits each class, not the sites named. A fix is itself
   unreviewed: check what it breaks before committing it.
6. Commit, invoke `/distill`, test.
7. Reply on each thread with what was done, or why nothing was, and give the
   user the same account, skips included.

## Repeats

A first finding in a unit already calls for this: write the guarantee and its
conditions then, not after the second.

A finding that returns to a unit already answered means one of two things.

- The unit is a second implementation of an answer the codebase already
  holds. Unify the two, keeping the more precise answer of each.
- The unit keeps a guarantee whose conditions were never listed. Write the
  guarantee in one sentence, list its conditions from a primary source, and
  check every line that bears on it against each. Fix what that turns up, then
  state the conditions where the guarantee is stated.

A fix that predicts a primary source's answer, rather than asking it, does not
converge.
>>>>>>> origin/main

## What goes to the user

Only what no rule decides, or work beyond the branch's goal. Give a
recommendation and wait.
