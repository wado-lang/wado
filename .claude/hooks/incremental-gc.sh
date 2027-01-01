#!/usr/bin/env bash
# PreToolUse hook for the Bash tool: nothing else bounds target/, so once free
# space falls below the floor, spend rebuildable output, what costs the next
# build least first: debris, units no build can use again, incremental state,
# then stale test and binary executables. Each kind goes oldest first.
#
# Cargo keeps each unit in build/<package>/<hash>/: its outputs in out/, its
# fingerprint in fingerprint/, named for what the unit is (lib-*, test-*,
# run-build-script-* for a build script's run, whose out/ is its OUT_DIR).

set -euo pipefail

FLOOR_GB=${WADO_DISK_FLOOR_GB:-12}
MARGIN_GB=${WADO_DISK_MARGIN_GB:-5}
# Below this age a binary is likely the current build's own output.
BIN_MIN_AGE_MIN=${WADO_BIN_MIN_AGE_MIN:-60}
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

# Whether debug/ links an executable of the unit, which makes it the current
# build's, and freeing it frees nothing.
linked() {
    [ -d "$1/out" ] && [ -n "$(find "$1/out" -maxdepth 1 -type f -executable -links +1 -print -quit)" ]
}

# The build lock does not reach an executable. Cargo drops it once everything is
# compiled, and `cargo test` then spawns the binaries one at a time. Evicting
# one it has already judged fresh makes that spawn fail outright rather than
# rebuild. So any live cargo holds these back: none of them says which phase
# it is in.
cargo_runs() {
    pgrep -x cargo >/dev/null
}

# Next the units no build here can use again, so that incremental state, which
# the next build does use, outlives them:
#
# - One another rustc made. The newest unit tells which rustc is the current one.
# - A workspace crate's, where a newer one differs in nothing but what it was
#   compiled against. A dependency's may not go: one build can hold two that
#   differ in no more than that. Nor may a build script's run, whose fingerprint
#   does not say which unit it ran for.
#
# A fingerprint's JSON opens with the rustc and what was compiled how, then
# lists the dependencies and the files read.
evicted_units=0
if [ "$(avail)" -lt "$goal" ] && [ -d "$UNITS" ]; then
    current_rustc=
    declare -A newest=()
    dead=()
    while IFS=$'\t' read -r _ file; do
        IFS= read -r print <"$file" || [ -n "$print" ] || continue
        [[ ${print} =~ ^\{\"rustc\":([1-9][0-9]*), ]] || continue
        rustc=${BASH_REMATCH[1]}
        unit="${file%/fingerprint/*}"
        if [ "${rustc}" != "${current_rustc:=${rustc}}" ]; then
            dead+=("${unit}")
            continue
        fi
        package="${unit%/*}"
        package="${package##*/}"
        name="${file##*/}"
        [[ ${package} == wado-* && ${name} != run-build-script-* ]] || continue
        same="${package}/${name}${print%%,\"deps\":*}${print##*\"rustflags\":}"
        if [ -n "${newest["${same}"]:-}" ]; then
            dead+=("${unit}")
        fi
        newest["${same}"]=1
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 -path '*/fingerprint/*.json' -printf '%T@\t%p\n' | sort -rn)

    for ((i = ${#dead[@]} - 1; i >= 0; i--)); do
        [ "$(avail)" -lt "$goal" ] || break
        unit="${dead[i]}"
        if [ -n "$(find "$unit/fingerprint" \( -name 'test-*' -o -name 'bin-*' \) -print -quit)" ]; then
            if linked "$unit" || cargo_runs; then continue; fi
        fi
        rm -rf "$unit"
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
# so it cannot stay behind, and the unit holds nothing another unit reads.
evicted_bins=0
if [ "$(avail)" -lt "$goal" ] && [ -d "$UNITS" ] && ! cargo_runs; then
    while IFS=$'\t' read -r _ fingerprint; do
        [ "$(avail)" -lt "$goal" ] || break
        unit="${fingerprint%/fingerprint/*}"
        ! linked "$unit" || continue
        rm -rf "$unit"
        evicted_bins=$((evicted_bins + 1))
    done < <(find "$UNITS" -mindepth 4 -maxdepth 4 \( -path '*/fingerprint/test-*' -o -path '*/fingerprint/bin-*' \) \
        ! -name '*.json' -mmin "+$BIN_MIN_AGE_MIN" -printf '%T@\t%p\n' | sort -n)
fi

if [ $((evicted_debris + evicted_units + evicted_dirs + evicted_bins)) -gt 0 ]; then
    echo "[incremental-gc] evicted $evicted_debris debug/scratch files," \
        "$evicted_units dead units, $evicted_dirs crate dirs and $evicted_bins stale executables" \
        "below the ${FLOOR_GB} GB floor; $(($(avail) / 1024 / 1024 / 1024)) GB free" >&2
fi
exit 0
