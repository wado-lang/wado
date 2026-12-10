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

# One file per run: `all` sets it once, so the tasks it runs append to the same
# file. `tools/pick.wado`, `tools/ab.wado` and `tools/update_readme.wado` read it.
if [ -z "${BENCH_OUT:-}" ]; then
    BENCH_OUT="results/$(date +%Y%m%d-%H%M%S).jsonl"
    echo "# results: $BENCH_OUT" >&2
fi
mkdir -p "$(dirname "$BENCH_OUT")"
export BENCH_OUT

# Passes a program's output through, and appends each record it prints to
# `BENCH_OUT`, tagged with the implementation `$1` unless the program named
# one itself. `$2` is `true` for a Wado row, which the README sets in bold.
record() {
    local line
    while IFS= read -r line; do
        printf '%s\n' "$line"
        case $line in
        '{"benchmark":'*)
            if [[ $line != *'"impl":'* ]]; then
                line="${line%\}},\"impl\":\"$1\"}"
            fi
            printf '%s\n' "${line%\}},\"wado\":$2}" >>"$BENCH_OUT"
            ;;
        esac
    done
}

# One row of a reference implementation: `row <impl> <command...>`.
row() {
    local impl=$1
    shift
    echo "=== $impl ==="
    "$@" | record "$impl" false
}

# One row of Wado: `wado_row <impl> <command...>`.
wado_row() {
    local impl=$1
    shift
    echo "=== $impl ==="
    "$@" | record "$impl" true
}

# One benchmark's two Wado rows: `$1` with its recorded profile, and again
# without one, which is how the C and Rust rows beside it are built.
wado_rows() {
    local plain
    case $1 in
    *\)) plain="${1%)}, no-pgo)" ;;
    *) plain="$1 (no-pgo)" ;;
    esac
    wado_row "$1" wado run -O2 --no-spectre-mitigation $WADO_BENCH_FLAGS $WADO_RUN_FLAGS "$2"
    wado_row "$plain" wado run -O2 --no-spectre-mitigation $WADO_BENCH_FLAGS $WADO_RUN_FLAGS -f no-pgo "$2"
}
