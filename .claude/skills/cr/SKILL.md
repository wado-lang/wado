---
name: cr
description: Applies to reviewing the branch and answering the findings, whenever /cr is invoked. Read this skill every time, rather than relying on memory of it.
---

# Code Review and Response

1. Run the conflict check of the `git-upstream-sync` skill, and resolve a
   conflict with that skill before going on. Resolving one changes the code, so
   a review of the conflicting branch reads code that will not be merged.
2. Check that the branch marks what it generates, so the review reads sources
   alone. Among the files `tools/changed-sources.sh` lists, find each one a
   script, a generator or a `mise` task writes. Mark it in `.gitattributes`
   (`linguist-generated=true -diff`) and in `.coderabbit.yaml`'s `path_filters`,
   by a glob where its siblings are generated too. Then run
   `mise run check-review-filters`, which holds the two files to each other,
   and commit the marks.
3. Invoke the `code-review` skill with `high`, over `origin/main...HEAD`: once
   the branch is pushed its upstream diff is empty, and a stale local `main`
   pulls in merged work.
4. Answer its findings with the `code-review-response` skill. With no findings,
   invoke `/distill` alone: the response would have ended with it.
