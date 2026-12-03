#!/usr/bin/env bash
# Build the runtime library `wado build --exe` links for this host, and gather
# it with the files it links with into a runtime directory.
#
# Usage: tools/build-exe-runtime.sh <dir> <cargo-target-dir> <profile>
#
# <profile> is a cargo profile (`dev` or `release`). The directory holds what
# WADO_RUNTIME_DIR names, and what the release `wado` embeds.
set -xeuo pipefail
cd "$(dirname "$0")/.."

runtime="$1"
target_dir="$2"
profile="$3"

host="$(rustc -vV | grep '^host: ' | cut -d' ' -f2)"
# On Linux the runtime targets musl whatever libc the host's toolchain links.
target="${host/%-gnu/-musl}"
rm -rf "${runtime}"
mkdir -p "${runtime}"
rustup target add "${target}"

lib=libwado_runtime.a
# What the runtime library's build alone needs: exported, it would reach the
# build of `wado` too, which the host's triple names as well.
runtime_env=WADO_TEST_EXE=1
case "${target}" in
*-linux-musl)
    # ring's C code needs no musl toolchain: clang targets musl itself.
    runtime_env="CC_${target//-/_}=clang"
    self_contained="$(rustc --print sysroot)/lib/rustlib/${target}/lib/self-contained"
    cp "${self_contained}"/{crt1.o,crti.o,crtbegin.o,crtend.o,crtn.o,libc.a,libunwind.a} "${runtime}/"
    ;;
*-windows-msvc)
    runtime_env="CARGO_TARGET_$(tr '[:lower:]-' '[:upper:]_' <<< "${target}")_RUSTFLAGS=-C target-feature=+crt-static"
    lib=wado_runtime.lib
    ;;
esac
# cargo replays the note of a build it finds fresh, so the list comes back on a
# rerun too. Under CI's `CARGO_TERM_COLOR=always` it would end in an escape.
log="$(env "${runtime_env}" CARGO_TARGET_DIR="${target_dir}" \
    cargo rustc --locked --color never --profile "${profile}" -p wado-runtime --target "${target}" \
    -- --print native-static-libs 2>&1)" ||
    { echo "${log}"; exit 1; }
grep -o 'native-static-libs: .*' <<< "${log}" | cut -d' ' -f2- > "${runtime}/native-static-libs.txt"
cat "${runtime}/native-static-libs.txt"
# cargo names the `dev` profile's directory `debug`.
cp "${target_dir}/${target}/${profile/#dev/debug}/${lib}" "${runtime}/"
