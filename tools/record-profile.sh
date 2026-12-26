#!/usr/bin/env bash
# Record the profile a build of the program `$1` applies, for a task about to
# time that build. A program with no `#[workload]` has none to record.
#
#   tools/record-profile.sh benchmark/sieve/sieve.wado
#
# `WADO_BIN` names the compiler, the dev build where it is unset. It must be the
# one the build is timed under: a profile fits only the stdlib it was recorded
# with.
set -euo pipefail

target=$(realpath -- "$1")
# `wado test --pgo` takes a package whole, and a program in none by its file.
dir=$(dirname "$target")
while [ "$dir" != / ]; do
    if [ -e "$dir/wado.toml" ]; then
        target=$dir
        break
    fi
    dir=$(dirname "$dir")
done

if ! grep -rqF --include='*.wado' --exclude-dir=build '#[workload]' "$target"; then
    exit 0
fi

if [ -n "${WADO_BIN:-}" ]; then
    exec "$WADO_BIN" test --pgo "$target"
fi
exec "$(dirname "$0")/dev-bin.sh" wado test --pgo "$target"
