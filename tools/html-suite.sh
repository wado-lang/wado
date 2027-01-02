#!/bin/sh
# Fetch html5lib's tests into target/, once, and hold package-html's tokenizer
# to them.
set -eu
cd "$(dirname "$0")/.."

commit=c5495c539ca8a79c3c5107f5f14010bcff9a35d5
dir="target/html5lib-tests-$commit"
if [ ! -d "$dir" ]; then
	part="$dir.part"
	rm -rf "$part"
	git init -q "$part"
	git -C "$part" fetch -q --depth 1 https://github.com/html5lib/html5lib-tests "$commit"
	git -C "$part" checkout -q FETCH_HEAD
	mv "$part" "$dir"
fi
exec tools/dev-bin.sh wado run --dir "$dir" package-html/tools/suite.wado tokenizer
