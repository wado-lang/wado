# What every benchmark task in `mise.toml` sources: the compiler it runs, and
# the rows it records.

set -o pipefail

# `WADO_BIN`'s prebuilt compiler — an A/B arm from `mise run benchmark-baseline`
# — or this tree's.
wado() {
    if [ -n "${WADO_BIN:-}" ]; then
        "$WADO_BIN" "$@"
    else
        cargo run --manifest-path ../wado-cli/Cargo.toml --quiet -- "$@"
    fi
}

# The semi-space size, in MiB, that the README's sweep found best for microgpt's
# JavaScript row. V8 left to resize it makes that row swing between runs.
MICROGPT_NODE_SEMI_SPACE=128

# One file per run: the task a person starts names it, and the tasks it runs
# (`BENCH_RUN` set) append to the same file. A run starts a file of its own, so
# `tools/pick.wado`, `tools/ab.wado` and `tools/update_readme.wado` read one run
# per file.
if [ -z "${BENCH_RUN:-}" ]; then
    if [ -z "${BENCH_OUT:-}" ]; then
        BENCH_OUT="results/$(date +%Y%m%d-%H%M%S).jsonl"
    elif [ -e "$BENCH_OUT" ]; then
        echo "$BENCH_OUT holds an earlier run: name a new file" >&2
        exit 1
    fi
    echo "# results: $BENCH_OUT" >&2
    mkdir -p "$(dirname "$BENCH_OUT")"
    export BENCH_OUT BENCH_RUN=1
fi

# Passes a program's output through, and writes each record it prints to `$3`,
# tagged with the implementation `$1` unless the program named one itself. `$2`
# is `true` for a Wado row, which the README sets in bold.
record() {
    local line
    while IFS= read -r line; do
        printf '%s\n' "$line"
        case $line in
        '{"benchmark":'*)
            if [[ $line != *'"impl":'* ]]; then
                line="${line%\}},\"impl\":\"$1\"}"
            fi
            # `recorded` runs this under `||`, which turns `set -e` off.
            printf '%s\n' "${line%\}},\"wado\":$2}" >>"$3" || return
            ;;
        esac
    done
}

# Runs `$3...` as the row `$1`, and appends its records to `BENCH_OUT` only if
# it succeeds: a program that fails a check after timing has printed a record
# of a wrong result.
recorded() {
    local impl=$1 wado=$2 status=0
    shift 2
    local part="$BENCH_OUT.part"
    echo "=== $impl ==="
    : >"$part"
    "$@" | record "$impl" "$wado" "$part" || status=$?
    if [ "$status" -eq 0 ]; then
        cat "$part" >>"$BENCH_OUT"
    fi
    rm "$part"
    return "$status"
}

# One row of a reference implementation: `row <impl> <command...>`.
row() {
    recorded "$1" false "${@:2}"
}

# One row of Wado: `wado_row <impl> <command...>`.
wado_row() {
    recorded "$1" true "${@:2}"
}

# Records the profile a build of `$1` applies. The compiler that runs the row
# records it, since a profile fits only the stdlib it was recorded with.
# `wado test --pgo` takes a package whole, and a program in none by its file.
# `package-gale-highlight-html` commits its profile, so another compiler's
# (`WADO_BIN`) shows there as a change to restore.
record_profile() {
    local target=$1 dir
    dir=$(dirname "$1")
    while [ "$dir" != . ] && [ "$dir" != .. ]; do
        if [ -e "$dir/wado.toml" ]; then
            target=$dir
            break
        fi
        dir=$(dirname "$dir")
    done
    wado test --pgo "$target"
}

# One row of Wado with its profile, just recorded: `pgo_row <impl> <file>`.
pgo_row() {
    record_profile "$2"
    wado_row "$1" wado run -O2 --no-spectre-mitigation $WADO_BENCH_FLAGS $WADO_RUN_FLAGS "$2"
}

# One benchmark's two Wado rows: `$1` with its profile, and again without one,
# which is how the C and Rust rows beside it are built.
wado_rows() {
    local plain
    case $1 in
    *\)) plain="${1%)}, no-pgo)" ;;
    *) plain="$1 (no-pgo)" ;;
    esac
    pgo_row "$1" "$2"
    wado_row "$plain" wado run -O2 --no-spectre-mitigation $WADO_BENCH_FLAGS $WADO_RUN_FLAGS -f no-pgo "$2"
}
