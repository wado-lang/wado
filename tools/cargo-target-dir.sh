#!/usr/bin/env bash
# Print the target directory cargo's configuration gives the workspace at the
# repository root.
set -euo pipefail
cd "$(dirname "$0")/.."

dir="$(cargo metadata --format-version 1 --no-deps --offline |
    grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
# JSON escapes the separator of a Windows path.
echo "${dir//\\\\/\\}"
