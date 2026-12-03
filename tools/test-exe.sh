#!/usr/bin/env bash
# Build the runtime library for this host, build `wado` embedding it as the
# release does, link example/hello.wado with `wado build --exe`, and run the
# executable. CI runs it on Linux, macOS and Windows, from Git Bash on Windows,
# where no mise is installed.
#
# It builds `wado` with cargo, not tools/dev-bin.sh: a prebuilt `wado` embeds
# no runtime. CARGO_TARGET_DIR means what it means to cargo.
set -xeuo pipefail
cd "$(dirname "$0")/.."

target_dir="${CARGO_TARGET_DIR:-target}"
runtime="${target_dir}/exe-runtime"
tools/build-exe-runtime.sh "${runtime}" "${target_dir}" dev

# The build script reads it from wado-cli/, and cargo on Windows reads a
# Windows path, not Git Bash's.
embed="$(cd "${runtime}" && pwd)"
if command -v cygpath > /dev/null; then embed="$(cygpath -m "${embed}")"; fi
WADO_EMBED_RUNTIME_DIR="${embed}" cargo build --locked --bin wado
wado="${target_dir}/debug/wado"
exe="${target_dir}/exe-test/hello"
case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*) exe="${exe}.exe" ;;
esac
mkdir -p "$(dirname "${exe}")"

# The embedded runtime, not one the environment names, is what links.
env -u WADO_RUNTIME_DIR "${wado}" build --exe "${exe}" example/hello.wado

# An empty environment shows the executable needs nothing from the build
# machine's. Windows' own libraries read `SystemRoot`, so it keeps the caller's.
case "${exe}" in
*.exe) output="$("${exe}")" ;;
*) output="$(env -i "${exe}")" ;;
esac
test "${output}" = "Hello, world!"
