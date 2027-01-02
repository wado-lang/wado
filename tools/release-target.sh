#!/usr/bin/env bash
# Print the target a release `wado` is built for on this host, and install its
# standard library.
#
# On Linux it is musl whatever libc the host's toolchain links, so `wado` and
# what `wado exe` links run on any distribution.
set -euo pipefail

host="$(rustc -vV | grep '^host: ' | cut -d' ' -f2)"
target="${host/%-gnu/-musl}"
rustup target add "${target}" >&2
echo "${target}"
