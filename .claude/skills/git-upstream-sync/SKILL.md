---
name: git-upstream-sync
description: Applies to every merge of origin/main into a branch, whatever prompts it and whether or not it conflicts. Read this skill every time, rather than relying on memory of it.
---

# Overview

Merge origin/main into the current branch. Follow every step whether or not the
merge conflicts: a clean merge still ends with the sanity check.

## Procedure

### 1. Fetch and merge with zdiff3

If the branch is on `origin`, pull it first: CI's `tidy` job may have pushed
`chore: tidy` onto it. If that pull conflicts, take it through steps 2 and 3,
then start again here, so `origin/main` is merged too. Then move the checked-out submodules to the pointers the
merge recorded, so the next `git add -A` does not stage a stale checkout.

```sh
mise run setup-git   # the merge driver the recorded baselines use
b=$(git branch --show-current)
if git ls-remote --exit-code --heads origin "$b" > /dev/null; then
  git pull --no-rebase origin "$b" || exit 1   # a conflict stops here
fi
git fetch origin main
git -c merge.conflictstyle=zdiff3 merge origin/main
git submodule update --recommend-shallow
```

### 2. If conflicts exist, commit them as-is

If the merge produces conflicts, commit the conflict markers without resolving them first.

```sh
git add -A
git diff --cached origin/main -- vendor
git commit -m "merge origin/main (conflicts unresolved)"
```

The `vendor` diff prints nothing unless the branch bumps a submodule itself.
Anything else is a stale checkout that `git add -A` staged, reverting main's
bump. Restore main's pointer for each such path before committing, and check
again after every `git add -A`, step 3's included:

```sh
git update-index --cacheinfo 160000,"$(git rev-parse origin/main:vendor/wasmtime)",vendor/wasmtime
```

### 3. Resolve conflicts

After committing the unresolved state:

1. Resolve the conflicts in hand-written files.
2. Regenerate each generated file that conflicts by re-running its generator.
   Do not hand-resolve its markers, and do not defer it to `on-task-done` or
   CI. Never discard generated output without asking.
3. Stage and commit the resolution:

```sh
git add -A
git diff --cached origin/main -- vendor   # as in step 2
git commit -m "resolve merge conflicts"
```

### 4. Run `mise run test` for sanity check

CI applies clippy and format, so a quick sanity check is sufficient.

A merge takes the other side's copy of `benchmark/fuel.json` and the profiles
(`pgo/*.pgo`), and CI's `tidy` job records them again for the merged code.
Leave them to it. Git asks no driver when one side deletes a profile the other
changed: resolve that by running `mise run update-fuel`, as any generated file.

## Important

- zdiff3 shows the merge base in the conflict markers.
- The unresolved commit and the resolution stay two commits, so the record
  shows what the conflicts were apart from how they were resolved. Do not
  squash them.
