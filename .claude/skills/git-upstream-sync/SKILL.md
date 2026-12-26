---
name: git-upstream-sync
description: Applies to checking whether a branch conflicts with origin/main, and to every merge of origin/main into a branch, whatever prompts it and whether or not it conflicts. Read this skill every time, rather than relying on memory of it.
---

# Overview

Check whether the current branch conflicts with origin/main, and merge
origin/main into it.

## Conflict check

Run it alone and read the result before going on: chained to a later step, it
stops nothing.

```sh
git fetch origin main &&
  git -c merge.regenerated.driver='git merge-file %A %O %B' \
    merge-tree --write-tree --no-messages --name-only HEAD origin/main
```

Exit 0 = no conflict; exit 1 = conflicts, printing the merged tree OID followed
by one conflicted path per line; anything else = the check itself failed. This
runs the real (ort) merge in memory and touches neither the worktree nor the
index.

The `-c` replaces the driver `mise run setup-git` configures with git's own text
merge. GitHub runs no such driver, so it refuses a conflict in a recorded
baseline that the driver would hide. The merge below resolves that one itself.

If it conflicts, follow the procedure below.

## Procedure

Follow every step whether or not the merge conflicts: a clean merge still ends
with the sanity check.

### 1. Fetch and merge with zdiff3

If the branch is on `origin`, pull it first: CI's `tidy` job may have pushed
`chore: tidy` onto it. If that pull conflicts, take it through steps 2 and 3,
then start again here, so `origin/main` is merged too. After the pull and after
the merge, conflicted or not, check the submodules out at the pointers each
recorded, so the next `git add -A` stages no stale checkout that would revert a
bump. An update that fails stops the sync.

```sh
mise run setup-git   # the merge driver the recorded baselines use
b=$(git branch --show-current)
if git ls-remote --exit-code --heads origin "$b" > /dev/null; then
  git pull --no-rebase origin "$b"; pulled=$?
  git submodule update --init --recommend-shallow || exit 1
  [ "$pulled" -eq 0 ] || exit 1   # a conflict stops here
fi
git fetch origin main
git -c merge.conflictstyle=zdiff3 merge origin/main
git submodule update --init --recommend-shallow || exit 1
```

### 2. If conflicts exist, commit them as-is

If the merge produces conflicts, commit the conflict markers without resolving them first.

```sh
git add -A
git commit -m "merge origin/main (conflicts unresolved)"
```

### 3. Resolve conflicts

After committing the unresolved state:

1. Resolve the conflicts in hand-written files.
2. Regenerate each generated file that conflicts by re-running its generator.
   Do not hand-resolve its markers, and do not defer it to CI. Never discard
   generated output without asking.
3. Stage and commit the resolution:

```sh
git add -A
git commit -m "resolve merge conflicts"
```

### 4. Run `mise run test` for sanity check

CI applies clippy and format, so a quick sanity check is sufficient.

A merge takes the other side's copy of `benchmark/fuel.json` and of a released
package's profile (`package-*/pgo/default.pgo`), and CI's `tidy` job records
them again for the merged code. Leave them to it.

A profile under `benchmark/` is not committed. Resolve a conflict in one with
`git rm`: `.gitignore` does not hold back a file the merge put in the index.

## Important

- zdiff3 shows the merge base in the conflict markers.
- The unresolved commit and the resolution stay two commits, so the record
  shows what the conflicts were apart from how they were resolved. Do not
  squash them.
