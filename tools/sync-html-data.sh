#!/bin/sh
# Copy the tree construction tests of web-platform-tests into package-html, and
# write its table of named character references from the HTML Standard's.
#
# Usage: mise run sync-html-data
set -eu
cd "$(dirname "$0")/.."

commit=2aa891eb3024f058cba64dd21b947b49320ecafd
source=html/syntax/parsing/resources
tests=package-html/tests/tree-construction

# In the tree, as `wado run` lets the tool read nothing outside it.
work=target/html-data
rm -rf "$work"
trap 'rm -rf "$work"' EXIT
git init -q "$work/wpt"
git -C "$work/wpt" sparse-checkout set --no-cone "/$source/*.dat" /LICENSE.md
git -C "$work/wpt" fetch -q --depth 1 --filter=blob:none https://github.com/web-platform-tests/wpt "$commit"
git -C "$work/wpt" checkout -q FETCH_HEAD
# Every test in these needs a script to run.
rm "$work/wpt/$source"/scripted_*.dat
rm -f "$tests"/*.dat
cp "$work/wpt/$source"/*.dat "$work/wpt/LICENSE.md" "$tests/"

curl -sSfL -o "$work/entities.json" https://html.spec.whatwg.org/entities.json
tools/dev-bin.sh wado run package-html/tools/references.wado "$work/entities.json"
