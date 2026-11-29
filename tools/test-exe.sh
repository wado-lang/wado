#!/usr/bin/env bash
# Build the runtime library for this host, link example/hello.wado against it
# with `wado build --exe`, and run the executable. CI runs it on each platform
# `--exe` links on, from Git Bash on Windows, where no mise is installed.
#
# With WADO_PREBUILT set, `wado` is taken as built, as tools/dev-bin.sh takes it.
set -xeuo pipefail
cd "$(dirname "$0")/.."

host="$(rustc -vV | grep '^host: ' | cut -d' ' -f2)"
# On Linux the runtime targets musl whatever libc the host's toolchain links.
target="${host/%-gnu/-musl}"
runtime=target/exe-runtime
rm -rf "${runtime}"
mkdir -p "${runtime}"
rustup target add "${target}"

case "${target}" in
*-linux-musl)
    # ring's C code needs no musl toolchain: clang targets musl itself.
    export "CC_${target//-/_}=clang"
    ;;
*-windows-msvc)
    export "CARGO_TARGET_$(tr '[:lower:]-' '[:upper:]_' <<< "${target}")_RUSTFLAGS=-C target-feature=+crt-static"
    ;;
esac
# cargo replays the note of a build it finds fresh, so the list comes back on a
# rerun too.
log="$(cargo rustc --locked -p wado-runtime --target "${target}" -- --print native-static-libs 2>&1)" ||
    { echo "${log}"; exit 1; }
grep -o 'native-static-libs: .*' <<< "${log}" | cut -d' ' -f2- > "${runtime}/native-static-libs.txt"
cat "${runtime}/native-static-libs.txt"

case "${target}" in
*-windows-msvc) cp "target/${target}/debug/wado_runtime.lib" "${runtime}/" ;;
*) cp "target/${target}/debug/libwado_runtime.a" "${runtime}/" ;;
esac
case "${target}" in
*-linux-musl)
    self_contained="$(rustc --print sysroot)/lib/rustlib/${target}/lib/self-contained"
    cp "${self_contained}"/{crt1.o,crti.o,crtbegin.o,crtend.o,crtn.o,libc.a,libunwind.a} "${runtime}/"
    ;;
esac

if [ -z "${WADO_PREBUILT:-}" ]; then
    cargo build --locked --bin wado
fi
exe="${runtime}/hello"
case "${target}" in
*-windows-msvc) exe="${exe}.exe" ;;
esac
WADO_RUNTIME_DIR="${runtime}" target/debug/wado build --exe "${exe}" example/hello.wado

# An empty environment shows the executable needs nothing from the build
# machine's. Windows' own libraries read `SystemRoot`, so it keeps the caller's.
case "${target}" in
*-windows-msvc) output="$("${exe}")" ;;
*) output="$(env -i "${exe}")" ;;
esac
test "${output}" = "Hello, world!"
