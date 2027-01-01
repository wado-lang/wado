#!/bin/sh
# Fetch the W3C's XML Conformance Test Suite into target/, once, and hold
# package-xml to it.
set -eu
cd "$(dirname "$0")/.."

dir=target/xml-suite
sha256=9b61db9f5dbffa545f4b8d78422167083a8568c59bd1129f94138f936cf6fc1f
if [ ! -d "$dir" ]; then
	part="$dir.part"
	rm -rf "$part"
	mkdir -p "$part"
	curl -sSfL -o "$part/suite.tar.gz" https://www.w3.org/XML/Test/xmlts20130923.tar.gz
	echo "$sha256  $part/suite.tar.gz" | sha256sum -c - >/dev/null
	tar xzf "$part/suite.tar.gz" -C "$part"
	rm "$part/suite.tar.gz"
	mv "$part" "$dir"
fi
exec tools/dev-bin.sh wado run --dir "$dir" package-xml/tools/suite.wado xmlconf
