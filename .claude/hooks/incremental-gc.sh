#!/usr/bin/env bash
# PreToolUse hook for the Bash tool: nothing else bounds target/, so once free
# space falls below the floor, delete rebuildable output, starting with what the
# next build is least likely to need: debris, units no build reads any more,
# incremental state, then stale test and binary executables. Each kind goes
# oldest first.
#
# Cargo keeps each unit in build/<package>/<hash>/: its outputs in out/, its
# fingerprint in fingerprint/, named for what the unit is (lib-*, test-*,
# run-build-script-* for a build script's run, whose out/ is its OUT_DIR).

set -euo pipefail

FLOOR_GB=${WADO_DISK_FLOOR_GB:-12}
MARGIN_GB=${WADO_DISK_MARGIN_GB:-5}
# Below this age a binary is likely the current build's own output.
BIN_MIN_AGE_MIN=${WADO_BIN_MIN_AGE_MIN:-60}
UNIT_IDLE_DAYS=2
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
INCREMENTAL="$TARGET_DIR/debug/incremental"
UNITS="$TARGET_DIR/debug/build"
BUILD_LOCK="$TARGET_DIR/debug/.cargo-build-lock"

[ -d "$TARGET_DIR/debug" ] || exit 0

avail() {
    df --output=avail -B1 "$TARGET_DIR" | tail -1
}

gib() {
    awk -v v="$1" 'BEGIN { printf "%.0f", v * 1073741824 }'
}

floor=$(gib "$FLOOR_GB")
goal=$(gib "$(awk -v f="$FLOOR_GB" -v m="$MARGIN_GB" 'BEGIN { print f + m }')")
[ "$(avail)" -lt "$floor" ] || exit 0

# `<>` rather than `>`: cargo owns this file, we only lock it. A build holds it
# exclusively, and rustc is writing the directories below.
exec 9<>"$BUILD_LOCK"
flock --exclusive --nonblock 9 || exit 0

# Debris first, costing nothing to lose: a split-DWARF object holds only the
# debug info its binary points at, and a killed linker leaves its scratch behind.
# Neither is an input to a build. A build script's OUT_DIR holds what the build
# reads, whatever it is named, so nothing is taken from one. A file incremental/
# also links frees nothing until that goes too, so it waits for that pass.
evicted_debris=0
if [ -d "$UNITS" ]; then
    declare -A script_runs=()
    while IFS= read -r -d '' fingerprint; do
        script_runs["${fingerprint%/fingerprint/*}"]=1
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 -path '*/fingerprint/run-build-script-*' -print0)
    while IFS=$'\t' read -r _ file; do
        [ "$(avail)" -lt "$goal" ] || break
        [ -z "${script_runs["${file%/out/*}"]:-}" ] || continue
        rm -f "$file"
        evicted_debris=$((evicted_debris + 1))
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 -path '*/out/*' -type f -links 1 \
        \( -name '*.dwo' -o -name '*.tmp*' \) -printf '%T@\t%p\n' | sort -n)
fi

# The fingerprint goes first: cargo trusts one that outlives its output, so a
# hook stopped in between would leave a unit every later build fails on.
evict_unit() {
    rm -rf "$1/fingerprint"
    rm -rf "$1"
}

# Next the units no build has read lately, such as an older rustc's or an older
# dependency's, so that incremental state, which the next build reads, outlives
# them. Cargo reads a unit's hash, the fingerprint file with no extension, each
# time it judges the unit. A `relatime` mount records that at most a day late,
# and a `noatime` one never. The days count back from the last unit read, not
# from now, so time in which nothing was built makes nothing stale by itself.
evicted_units=0
if [ "$(avail)" -lt "$goal" ] && [ -d "$UNITS" ] &&
    [[ ,$(findmnt -no OPTIONS -T "$UNITS"), != *,noatime,* ]]; then
    idle=()
    oldest_kept=
    while IFS=$'\t' read -r read_at hash; do
        : "${oldest_kept:=$((${read_at%.*} - UNIT_IDLE_DAYS * 86400))}"
        [ "${read_at%.*}" -ge "$oldest_kept" ] || idle+=("${hash%/fingerprint/*}")
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 \
        \( -path '*/fingerprint/lib-*' -o -path '*/fingerprint/bin-*' -o -path '*/fingerprint/test-*' \
        -o -path '*/fingerprint/build-script-*' -o -path '*/fingerprint/run-build-script-*' \) \
        ! -name '*.json' -printf '%A@\t%p\n' | sort -rn)
    for ((i = ${#idle[@]} - 1; i >= 0; i--)); do
        [ "$(avail)" -lt "$goal" ] || break
        evict_unit "${idle[i]}"
        evicted_units=$((evicted_units + 1))
    done
fi

evicted_dirs=0
if [ -d "$INCREMENTAL" ]; then
    while IFS=$'\t' read -r _ dir; do
        [ "$(avail)" -lt "$goal" ] || break
        rm -rf "$dir"
        evicted_dirs=$((evicted_dirs + 1))
    done < <(find "$INCREMENTAL" -mindepth 1 -maxdepth 1 -type d -printf '%T@\t%p\n' | sort -n)
fi

# A test or binary unit goes whole: its fingerprint vouches for the executable,
# so it cannot stay behind, and the unit holds nothing another unit reads. One
# whose executable debug/ links is the current build's, and freeing it frees
# nothing.
#
# The build lock does not reach this. Cargo drops it once everything is
# compiled, and `cargo test` then spawns the binaries one at a time. Evicting
# one it has already judged fresh makes that spawn fail outright rather than
# rebuild. So any live cargo holds these back: none of them says which phase
# it is in.
evicted_bins=0
if [ "$(avail)" -lt "$goal" ] && [ -d "$UNITS" ] && ! pgrep -x cargo >/dev/null; then
    while IFS=$'\t' read -r _ fingerprint; do
        [ "$(avail)" -lt "$goal" ] || break
        unit="${fingerprint%/fingerprint/*}"
        [ -z "$(find "$unit/out" -maxdepth 1 -type f -executable -links +1 -print -quit)" ] || continue
        evict_unit "$unit"
        evicted_bins=$((evicted_bins + 1))
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 \( -path '*/fingerprint/test-*' -o -path '*/fingerprint/bin-*' \) \
        ! -name '*.json' -mmin "+$BIN_MIN_AGE_MIN" -printf '%T@\t%p\n' | sort -n)
fi

if [ $((evicted_debris + evicted_units + evicted_dirs + evicted_bins)) -gt 0 ]; then
    echo "[incremental-gc] evicted $evicted_debris debug/scratch files," \
        "$evicted_units idle units, $evicted_dirs crate dirs and $evicted_bins stale executables" \
        "below the ${FLOOR_GB} GB floor; $(($(avail) / 1024 / 1024 / 1024)) GB free" >&2
fi
exit 0
