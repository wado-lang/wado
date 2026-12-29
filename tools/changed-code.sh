#!/usr/bin/env bash
# The files that differ from <base> and that some test reads, one
# repository-relative path per line. Untracked files count unless git ignores
# them. No output means there is nothing to test.
#
#   tools/changed-code.sh <base>
set -euo pipefail

cd "$(dirname "$0")/.."

base="${1:?usage: tools/changed-code.sh <base>}"

in_package() {
    local dir
    dir="$(dirname "$1")"
    while [ "$dir" != . ]; do
        [ -f "$dir/wado.toml" ] && return 0
        dir="$(dirname "$dir")"
    done
    return 1
}

# `--no-renames`, so a moved file reports the path it left too.
{
    git diff --name-only --no-renames -z "$base"
    git ls-files --others --exclude-standard -z
} | while IFS= read -r -d '' file; do
    case "$file" in
        # `check-spec-examples` reads the specification and the WEPs, and
        # `wado test` the Markdown inside a package.
        docs/spec-*.md | docs/wep-*.md) ;;
        *.md) in_package "$file" || continue ;;
        # lean.yml proves these on its own schedule. A Rust test reads the
        # prelude, and `wado test` the Wado files.
        lean/Wado/Prelude.lean | lean/*.wado) ;;
        lean/*) continue ;;
    esac
    printf '%s\n' "$file"
done
