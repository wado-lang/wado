#!/usr/bin/env bash
# Run a workspace binary (`wado`, `wado-dev-tools`) from the dev build, building
# it first. It runs in the caller's directory, as under `cargo run`; the build
# runs at the root, since cargo reads `.cargo/config.toml` from the directory it
# runs in, and `wado-bundled-icu/`'s targets wasm32.
#
#   tools/dev-bin.sh wado test -O2 package-gale
#   WADO=$(tools/dev-bin.sh --path wado)    # build once, then run "$WADO" in a loop
#   tools/dev-bin.sh --workspace wado-run-webgpu wado-run-webgpu app.wado
#
# `--workspace` names a workspace of its own under the root, which builds into
# its own `target/` unless CARGO_TARGET_DIR says otherwise.
#
# With WADO_PREBUILT set, the binary is taken as built: a CI job that was handed
# it by `build-wado`, or a caller that built it once and fans out. A missing one
# fails rather than compiles, since compiling it again is the cost the handoff
# exists to remove.
#
# Otherwise the binary runs without cargo only where cargo would find nothing to
# do: cargo takes ten times as long as hello world to find that out. Each build
# records a snapshot: when it started, the binary it left, the variables cargo
# reacts to, and which of the files that steer cargo existed. A later run takes
# the binary while that snapshot holds: the same variables, tools and files,
# nothing the binary's dep-info lists, no manifest and no directory between a
# source and the root changed since the build started, and the binary the one
# the build left. What this cannot watch, such as a `rustc` cargo is pointed at,
# and every doubt, goes to cargo. The registry's sources go unwatched: cargo
# itself reads them for changes only where a build script says
# `rerun-if-changed`.
set -euo pipefail

top="$(cd "$(dirname "$0")/.." && pwd)"
root=${top}
print_path=
while true; do
    case "${1-}" in
        "")
            echo "usage: tools/dev-bin.sh [--path] [--workspace <dir>] <bin> [args...]" >&2
            exit 2
            ;;
        --path) print_path=1 ;;
        --workspace)
            root="${root}/${2:?--workspace takes a directory}"
            shift
            ;;
        *) break ;;
    esac
    shift
done
bin=$1
shift

# "" where neither the variable nor HOME says: cargo then finds its home
# elsewhere, so its configuration cannot be read here.
cargo_home=${CARGO_HOME:-${HOME:+${HOME}/.cargo}}
rustup_home=${RUSTUP_HOME:-${HOME:+${HOME}/.rustup}}

# A fast path that forks is no longer fast, so what follows runs in this shell:
# arrays, `printf -v`, `[[ =~ ]]`.

# The root and each directory above it, `/` as "".
ancestors=()
dir=${root}
while true; do
    ancestors+=("${dir}")
    [ -n "${dir}" ] || break
    dir=${dir%/*}
done

# The configuration files cargo reads when run at the root: those at the root
# and above it, then CARGO_HOME's.
configs=()
for dir in "${ancestors[@]}"; do
    configs+=("${dir}/.cargo/config" "${dir}/.cargo/config.toml")
done
configs+=("${cargo_home}/config" "${cargo_home}/config.toml")

# Whether an existing configuration file sets one of the keys matching `$1`.
# A comment or a string that reads like one counts too, which only costs a run
# through cargo, and so does a configuration this cannot find.
configured() {
    [ -n "${cargo_home}" ] || return 0
    local file line pattern="(^|[[:space:]{,.])[\"']?($1)[\"']?[[:space:]]*="
    for file in "${configs[@]}"; do
        [ -f "${file}" ] || continue
        while IFS= read -r line || [ -n "${line}" ]; do
            if [[ ${line} =~ ${pattern} ]]; then return 0; fi
        done <"${file}"
    done
    return 1
}

# A relative CARGO_TARGET_DIR names a directory under the caller's, so it is
# made absolute before cargo runs at the root. Without one, the target directory
# is the root's `target/` unless the configuration may say otherwise, where
# cargo's own answer is taken.
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "${CARGO_TARGET_DIR}" in
        /*) target_dir="${CARGO_TARGET_DIR}" ;;
        *) target_dir="${PWD}/${CARGO_TARGET_DIR}" ;;
    esac
elif [ -z "${CARGO_BUILD_TARGET_DIR:-}" ] && ! configured 'target-dir|include'; then
    target_dir="${root}/target"
else
    target_dir="$(cd "${root}" && cargo metadata --format-version 1 --no-deps --offline |
        grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
    # JSON escapes the separator of a Windows path.
    target_dir="${target_dir//\\\\/\\}"
fi
exe="${target_dir}/debug/${bin}"
state="${target_dir}/debug/.dev-bin/${bin}"

# The environment cargo receives, as `NAME=value` records and their names.
# Bash holds only the variables whose names it can, so it asks `env`.
env_records=()
env_names=()
while IFS= read -r -d '' record; do
    env_records+=("${record}")
    env_names+=("${record%%=*}")
done < <(env -0 2>/dev/null)

# The first executable `$1` on PATH, as bash and cargo find it, or "".
on_path() {
    local entries entry
    IFS=: read -r -a entries <<<"${PATH}"
    for entry in "${entries[@]}"; do
        if [ -f "${entry:-.}/$1" ] && [ -x "${entry:-.}/$1" ]; then
            printf -v "$2" '%s' "${entry:-.}/$1"
            return
        fi
    done
    printf -v "$2" ''
}
on_path cargo cargo_bin
on_path rustc rustc_bin

if command -v sha256sum >/dev/null; then
    sha256=(sha256sum)
elif command -v shasum >/dev/null; then
    sha256=(shasum -a 256)
else
    sha256=()
fi

# Whether a snapshot can stand for cargo at all: a `rustc` cargo is pointed at,
# or a build or dep-info directory moved, is a file it cannot watch, and
# Windows' dep-info names paths as `C:\…`, which `fresh` refuses.
snapshot_applies() {
    case "${OSTYPE:-}" in msys* | cygwin*) return 1 ;; esac
    [ "${#sha256[@]}" -gt 0 ] && [ "${#env_names[@]}" -gt 0 ] && [ -n "${rustup_home}" ] || return 1
    local name
    for name in "${env_names[@]}"; do
        case "${name}" in
            RUSTC | RUSTC_WRAPPER | RUSTC_WORKSPACE_WRAPPER | CARGO_BUILD_*) return 1 ;;
        esac
    done
    ! configured 'rustc|rustc-wrapper|rustc-workspace-wrapper|build-dir|dep-info-basedir|include'
}

# The files and directories outside the dep-info that steer cargo: its
# configuration, the manifests and toolchain files at the root and above, and
# the toolchain itself, with the directories a replaced file shows in.
watched=("${configs[@]}")
for dir in "${ancestors[@]}"; do
    watched+=("${dir}/Cargo.toml" "${dir}/Cargo.lock" "${dir}/rust-toolchain" "${dir}/rust-toolchain.toml")
done
watched+=("${rustup_home}/settings.toml" "${rustup_home}/toolchains")
for dir in "${rustup_home}"/toolchains/*/bin "${rustup_home}"/toolchains/*/lib; do
    watched+=("${dir}" "${dir}"/cargo "${dir}"/rustc "${dir}"/librustc_driver-*)
done
for tool in "${cargo_bin}" "${rustc_bin}"; do
    [ -n "${tool}" ] || continue
    dir=${tool%/*}
    watched+=("${tool}" "${dir}" "${dir}/../lib" "${dir}"/../lib/librustc_driver-*)
done

# The tools PATH finds and which watched paths exist, into `presence`.
take_presence() {
    local path
    presence="tool ${cargo_bin}"$'\n'"tool ${rustc_bin}"$'\n'
    for path in "${watched[@]}"; do
        if [ -e "${path}" ]; then presence+="has ${path}"$'\n'; fi
    done
}

# Into `$1`, every word of the records cargo keeps of the variables a build
# reacts to: dep-info's `env-dep`s and build scripts' `rerun-if-env-changed`.
# Cargo writes a name between a zero byte and a tag, so a name is a whole word
# of bytes other than spaces, controls and `=`, and a variable unset at the
# build is among them too. Nothing where cargo keeps those records means a
# layout this does not know, which fails, and is said, since it costs every
# later run its fast path.
record_words() {
    local debug="${target_dir}/debug" unit
    for unit in "${debug}"/build/*/*/fingerprint/dep-bin-"${bin}" "${debug}"/.fingerprint/*/dep-bin-"${bin}"; do
        [ -f "${unit}" ] && break
    done
    if ! [ -f "${unit}" ]; then
        echo "warning: tools/dev-bin.sh: no record of what cargo tracks (fingerprint/dep-bin-${bin}) under ${debug}, so every run goes through cargo; teach record_words this cargo's layout" >&2
        return 1
    fi
    shopt -s nullglob
    local records=(
        "${debug}"/build/*/*/fingerprint/dep-* "${debug}"/build/*/*/run/stdout
        "${debug}"/.fingerprint/*/dep-* "${debug}"/build/*/output
    )
    shopt -u nullglob
    LC_ALL=C grep -aohE '[^[:space:][:cntrl:]=]+' -- "${records[@]}" | LC_ALL=C sort -u >"$1"
}

# What must read the same for a snapshot to hold: the variables cargo reacts
# to, its own and rustc's family and those the words `$1` name, and `presence`.
# Stored as its SHA-256: the environment holds secrets.
fingerprint() {
    local tracked
    tracked=$'\n'$(printf '%s\n' "${env_names[@]}" | grep -Fxf "$1" || true)$'\n'
    local text= line name i
    for i in "${!env_names[@]}"; do
        name=${env_names[i]}
        case "${name}" in
            _) continue ;;
            CARGO* | RUST* | __CARGO* | PATH | HOME) ;;
            *) [[ ${tracked} == *$'\n'"${name}"$'\n'* ]] || continue ;;
        esac
        printf -v line 'env %q\n' "${env_records[i]}"
        text+=${line}
    done
    printf '%s' "${text}${presence}" | "${sha256[@]}"
}

# Whether the snapshot `current` names still holds, so that cargo would find the
# binary fresh. A path must be strictly older than the build's start: one a
# clock tick cannot tell apart from it counts as changed.
fresh() {
    [ -f "${exe}" ] && [ -f "${exe}.d" ] && [ -f "${state}/current" ] || return 1
    local name
    read -r name <"${state}/current" || return 1
    local snap="${state}/${name}"
    local since="${snap}/since"
    [ -f "${since}" ] && [ -f "${snap}/exe" ] && [ -f "${snap}/fingerprint" ] && [ -f "${snap}/words" ] ||
        return 1
    # The same file, as its link says, and unwritten since, as its time says.
    [ "${exe}" -ef "${snap}/bin" ] || return 1
    if [ "${exe}" -nt "${snap}/exe" ] || [ "${exe}" -ot "${snap}/exe" ]; then return 1; fi

    local path
    for path in "${watched[@]}"; do
        if [ -e "${path}" ] && ! [ "${path}" -ot "${since}" ]; then return 1; fi
    done

    # Dep-info is `target: dep dep ...`, a space in a path escaped by a
    # backslash.
    local deps
    read -r -d '' -a deps <"${exe}.d" || true
    [ "${#deps[@]}" -gt 1 ] || return 1
    local seen=$'\n' dep dir last=
    for dep in "${deps[@]:1}"; do
        case "${dep}" in
            /*) ;;
            *) return 1 ;;
        esac
        case "${dep}" in *\\*) return 1 ;; esac
        [ -f "${dep}" ] && [ "${dep}" -ot "${since}" ] || return 1
        # Each directory up to the root, so that a manifest or source added or
        # removed in one shows in its time. Dep-info lists a directory's files
        # together, so most share the last one's.
        dir=${dep%/*}
        [ "${dir}" != "${last}" ] || continue
        last=${dir}
        while true; do
            case "${seen}" in *$'\n'"${dir}"$'\n'*) break ;; esac
            seen+="${dir}"$'\n'
            [ -n "${dir}" ] && [ "${dir}" -ot "${since}" ] || return 1
            if [ -e "${dir}/Cargo.toml" ] && ! [ "${dir}/Cargo.toml" -ot "${since}" ]; then return 1; fi
            [ "${dir}" -ef "${top}" ] && break
            dir=${dir%/*}
        done
    done

    local recorded
    read -r recorded <"${snap}/fingerprint" || return 1
    take_presence
    [ "${recorded}" = "$(fingerprint "${snap}/words")" ]
}

# Build, then record the snapshot `fresh` checks: a directory of its own, named
# by `current` once complete, so a reader never mixes two builds' files.
build() {
    local snap= before=
    if snapshot_applies && mkdir -p "${state}" && snap=$(mktemp -d "${state}/s.XXXXXX"); then
        # Expanded now: the trap runs where this function's locals are gone.
        local quoted
        printf -v quoted '%q' "${snap}"
        trap "rm -rf ${quoted} 2>/dev/null" EXIT
        if touch "${snap}/since"; then
            take_presence
            before=${presence}
        else
            rm -rf "${snap}" 2>/dev/null || true
            trap - EXIT
            snap=
        fi
    else
        snap=
    fi
    (cd "${root}" && CARGO_TARGET_DIR="${target_dir}" cargo build --bin "${bin}") >&2
    [ -n "${snap}" ] || return 0
    if ! record "${snap}" "${before}"; then
        rm -rf "${snap}" 2>/dev/null || true
        trap - EXIT
        return 0
    fi
    trap - EXIT
    local old
    for old in "${state}"/s.*; do
        if [ "${old}" != "${snap}" ] && [ -f "${old}/fingerprint" ]; then rm -rf "${old}" 2>/dev/null || true; fi
    done
}

# A binary written after cargo returned is another build's, and a watched path
# that came or went during the build leaves neither state described. The link
# keeps the binary's file from being reused for another while the snapshot
# names it.
record() {
    local snap=$1 before=$2
    touch "${snap}/end" && ln "${exe}" "${snap}/bin" && touch -r "${exe}" "${snap}/exe" || return 1
    ! [ "${snap}/exe" -nt "${snap}/end" ] && [ "${exe}" -ef "${snap}/bin" ] || return 1
    take_presence
    [ "${presence}" = "${before}" ] || return 1
    record_words "${snap}/words" || return 1
    local after
    after=$(fingerprint "${snap}/words") &&
        printf '%s\n' "${after}" >"${snap}/fingerprint" &&
        printf '%s\n' "${snap##*/}" >"${state}/current.$$" &&
        mv -f "${state}/current.$$" "${state}/current"
}

if [ -z "${WADO_PREBUILT:-}" ]; then
    if ! { snapshot_applies && fresh; }; then
        build
    fi
elif [ ! -x "${exe}" ]; then
    echo "error: WADO_PREBUILT is set, but ${exe} was not built" >&2
    exit 1
fi

if [ -n "${print_path}" ]; then
    echo "${exe}"
else
    exec "${exe}" "$@"
fi
