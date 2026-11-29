#!/usr/bin/env bash
# Build the runtime library for this host, link example/hello.wado against it
# with `wado build --exe`, and run the executable. CI runs it on Linux, macOS
# and Windows, from Git Bash on Windows, where no mise is installed.
#
# It takes `wado` from tools/dev-bin.sh, so WADO_PREBUILT and CARGO_TARGET_DIR
# mean what they mean there.
set -xeuo pipefail
cd "$(dirname "$0")/.."

host="$(rustc -vV | grep '^host: ' | cut -d' ' -f2)"
# On Linux the runtime targets musl whatever libc the host's toolchain links.
target="${host/%-gnu/-musl}"
runtime=target/exe-runtime
rm -rf "${runtime}"
mkdir -p "${runtime}"
rustup target add "${target}"

wado="$(tools/dev-bin.sh --path wado)"
target_dir="$(dirname "$(dirname "${wado}")")"

lib=libwado_runtime.a
exe="${runtime}/hello"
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
    exe="${exe}.exe"
    ;;
esac
# cargo replays the note of a build it finds fresh, so the list comes back on a
# rerun too. Under CI's `CARGO_TERM_COLOR=always` it would end in an escape.
log="$(env "${runtime_env}" CARGO_TARGET_DIR="${target_dir}" \
    cargo rustc --locked --color never -p wado-runtime --target "${target}" -- --print native-static-libs 2>&1)" ||
    { echo "${log}"; exit 1; }
grep -o 'native-static-libs: .*' <<< "${log}" | cut -d' ' -f2- > "${runtime}/native-static-libs.txt"
cat "${runtime}/native-static-libs.txt"
cp "${target_dir}/${target}/debug/${lib}" "${runtime}/"

WADO_RUNTIME_DIR="${runtime}" "${wado}" build --exe "${exe}" example/hello.wado

# An empty environment shows the executable needs nothing from the build
# machine's. Windows' own libraries read `SystemRoot`, so it keeps the caller's.
case "${target}" in
*-windows-msvc) output="$("${exe}")" ;;
*) output="$(env -i "${exe}")" ;;
esac
test "${output}" = "Hello, world!"
