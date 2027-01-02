#!/usr/bin/env bash
# Fail unless a Linux executable is statically linked: one that names a dynamic
# loader or a shared library runs only where the distribution has them.
#
# Usage: tools/check-static.sh <executable>
set -euo pipefail

headers="$(readelf --wide --program-headers --dynamic "$1")"
if found="$(grep -E 'INTERP|NEEDED' <<< "${headers}")"; then
    echo "$1 is dynamically linked:" >&2
    echo "${found}" >&2
    exit 1
fi
