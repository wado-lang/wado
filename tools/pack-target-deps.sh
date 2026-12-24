#!/usr/bin/env bash
# Pack the dependency half of target/ into the tarball every session restores
# from, plus the manifest the restore hook validates it against.
#
# Only registry dependencies are packed. Workspace-owned artifacts are excluded
# on purpose: cargo decides a path dependency's freshness by mtime, and a fresh
# clone always looks newer than a CI artifact. Shipping them would either force
# the rebuild anyway or — once the mtimes were forced — silently reuse artifacts
# compiled from different source. Registry dependencies carry no such hazard;
# their fingerprints key on the immutable package version, which is why they
# survive a fresh clone untouched.
#
# `incremental/` is excluded too: it is per-branch state the session rebuilds as
# it edits.
set -e -o pipefail

OUT="${1:?usage: pack-target-deps.sh <out.tar.zst> <out.manifest.json>}"
MANIFEST_OUT="${2:?usage: pack-target-deps.sh <out.tar.zst> <out.manifest.json>}"
: "${CACHE_COMPRESSOR:?the command tar compresses with, as cargo-cache.yml sets it}"
TARGET_DIR="${CARGO_TARGET_DIR:-${PWD}/target}"
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

cargo metadata --no-deps --format-version 1 \
  | python3 -c '
import json, sys
print("\n".join(sorted(p["name"] for p in json.load(sys.stdin)["packages"])))' > "${WORK}/packages.txt"

# Cargo keeps each unit in `<profile>/build/<package>/<hash>/`: its outputs in
# out/ and run/, its fingerprint in fingerprint/.
python3 - "$TARGET_DIR" "${WORK}/packages.txt" > "${WORK}/files.list" <<'PY'
import os, sys

target_dir, packages_file = sys.argv[1], sys.argv[2]
workspace = set(open(packages_file).read().split())


# `target/debug` and, for a cross target, `target/<triple>/debug`. The workflow
# builds no cross targets today; walking for them anyway keeps the tarball a
# function of what was built, so adding one cannot silently go unpacked.
def profile_dirs(root: str):
    for name in sorted(os.listdir(root)):
        path = os.path.join(root, name)
        if not os.path.isdir(path):
            continue
        if os.path.isdir(os.path.join(path, "build")):
            yield name, path
        else:
            for sub in sorted(os.listdir(path)):
                nested = os.path.join(path, sub)
                if os.path.isdir(os.path.join(nested, "build")):
                    yield os.path.join(name, sub), nested


# Artifacts before the fingerprints that vouch for them: the restore extracts
# in this order, so an interrupted one leaves units cargo rebuilds rather than
# units it wrongly believes are fresh.
artifacts, fingerprints = [], []
for profile, root in profile_dirs(target_dir):
    for package in sorted(os.listdir(os.path.join(root, "build"))):
        if package in workspace:
            continue
        packaged = os.path.join(root, "build", package)
        for dirpath, _, files in os.walk(packaged):
            rel = os.path.relpath(dirpath, root)
            into = fingerprints if rel.split(os.sep)[3:4] == ["fingerprint"] else artifacts
            into.extend(os.path.join(profile, rel, f) for f in files)
print("\n".join(artifacts + fingerprints))
PY

# Resolved, not raw env: the session leaves CARGO_HOME unset and inherits the
# same directory by default, and the restore hook compares resolved paths.
python3 - "$MANIFEST_OUT" "$PWD" "${CARGO_HOME:-$HOME/.cargo}" "$TARGET_DIR" <<'PY'
import json, subprocess, sys

rustc = subprocess.run(["rustc", "-vV"], capture_output=True, text=True).stdout
version = next(l.split(": ", 1)[1] for l in rustc.splitlines() if l.startswith("release: "))
commit = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()

out, repo_root, cargo_home, target_dir = sys.argv[1:5]
json.dump(
    {
        "schema": 1,
        "repo_root": repo_root,
        "cargo_home": cargo_home,
        "cargo_target_dir": target_dir,
        "rustc": version,
        "commit": commit,
    },
    open(out, "w"),
    indent=2,
)
PY

# Last entry in the archive on purpose: the restore hook takes its presence in
# target/ as proof that an extraction finished, and skips on that.
cp "$MANIFEST_OUT" "$TARGET_DIR/wado-cache-manifest.json"
echo "wado-cache-manifest.json" >> "${WORK}/files.list"

tar -C "$TARGET_DIR" -I "$CACHE_COMPRESSOR" -cf "$OUT" -T "${WORK}/files.list"
echo "packed $(wc -l < "${WORK}/files.list") files -> $(du -h "$OUT" | cut -f1)"
cat "$MANIFEST_OUT"
