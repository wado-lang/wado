#!/usr/bin/env bash
# Whether HEAD conflicts with origin/main. It runs the real (ort) merge in
# memory, and touches neither the worktree nor the index.
#
#   exit 0      no conflict
#   exit 1      conflicts: the merged tree's OID, then one path per line
#   any other   the check itself failed
#
# GitHub runs no custom merge driver, so it refuses a conflict in a recorded
# baseline that the driver `mise run setup-git` configures would hide. The `-c`
# replaces that driver with git's own text merge.
set -e -o pipefail

cd "$(git rev-parse --show-toplevel)"

git fetch --quiet origin main || exit 2
git -c merge.regenerated.driver='git merge-file %A %O %B' \
    merge-tree --write-tree --no-messages --name-only HEAD origin/main
