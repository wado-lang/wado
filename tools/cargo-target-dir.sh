#!/usr/bin/env bash
# Print the target directory cargo's configuration gives the workspace of the
# current directory.
set -euo pipefail

dir="$(cargo metadata --format-version 1 --no-deps --offline |
    grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
# JSON escapes the separator of a Windows path.
echo "${dir//\\\\/\\}"
