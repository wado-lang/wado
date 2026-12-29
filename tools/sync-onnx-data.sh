#!/usr/bin/env bash
set -euo pipefail

# Copy out of the `vendor/onnx` submodule the `onnx.proto` Loam's reader imports
# through Grog, and the backend test data Loam's tests read.
#
# The tests say which files: every `./onnx/...` path they name is fetched into
# the `onnx/` beside them, so naming a new model in a test and running this
# brings it in. A file there that no test names is reported, not deleted.
#
# Usage: mise run sync-onnx-data

ONNX=vendor/onnx/onnx
SRC=${ONNX}/backend/test/data
# The package's own tests, and the conformance package's.
TESTS=(package-loam/tests package-loam/tests/conformance)

# Copy $1 over $2 where they differ, saying so; return 1 where they already agree.
sync_file() {
    if cmp -s "$1" "$2"; then
        return 1
    fi
    cp "$1" "$2"
    echo "updated $2"
}

if [ ! -d "$SRC" ]; then
    echo "ERROR: ${SRC} is missing." >&2
    echo "Run: git submodule update --init --depth 1 vendor/onnx" >&2
    exit 1
fi

head=$(git -C vendor/onnx rev-parse HEAD)

# Fetch what the tests directly in the directory $1 name into its `onnx/`.
sync_tests() {
    local tests=$1 dest=$1/onnx changed=0 wanted rel have
    wanted=$(
        grep -hoE '"\./onnx/[^"]+' "$tests"/*.wado |
            while IFS= read -r named; do echo "${named#\"./onnx/}"; done | sort -u
    )

    while IFS= read -r rel; do
        # A test names a file under `onnx/`, so a path climbing out of it would
        # have this script read and write somewhere neither directory covers.
        case "/${rel}/" in
        */../* | //*)
            echo "ERROR: ${rel} leaves ${dest}" >&2
            exit 1
            ;;
        esac
        if [ ! -f "${SRC}/${rel}" ]; then
            echo "ERROR: ${SRC}/${rel} is missing; the submodule may be at another commit" >&2
            exit 1
        fi
        mkdir -p "${dest}/$(dirname "$rel")"
        if sync_file "${SRC}/${rel}" "${dest}/${rel}"; then
            changed=$((changed + 1))
        fi
    done <<<"$wanted"

    echo "==> ${changed} changed of $(echo "$wanted" | wc -l | tr -d ' ') named by a test in ${tests}"

    while IFS= read -r have; do
        rel=${have#"${dest}/"}
        if ! echo "$wanted" | grep -qxF "$rel"; then
            echo "stale: ${have} (no test names it)"
        fi
    done < <(find "$dest" -type f ! -name README.md | sort)

    # The README records where these came from, and nothing else checks it.
    if ! grep -qF "$head" "${dest}/README.md"; then
        echo "==> the submodule is at ${head}"
        echo "    ${dest}/README.md records another commit; update it"
    fi
}

for tests in "${TESTS[@]}"; do
    sync_tests "$tests"
done

sync_file "${ONNX}/onnx.proto" package-loam/src/onnx.proto || true
