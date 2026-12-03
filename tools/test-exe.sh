#!/usr/bin/env bash
<<<<<<< HEAD
# Build the runtime library for this host, link example/hello.wado against it
# with `wado exe`, and run the executable. CI runs it on Linux, macOS
# and Windows, from Git Bash on Windows, where no mise is installed.
||||||| 529608971
# Build the runtime library for this host, link example/hello.wado against it
# with `wado build --exe`, and run the executable. CI runs it on Linux, macOS
# and Windows, from Git Bash on Windows, where no mise is installed.
=======
# Build the runtime library for this host, build `wado` embedding it as the
# release does, link example/hello.wado with `wado build --exe`, and run the
# executable. CI runs it on Linux, macOS and Windows, from Git Bash on Windows,
# where no mise is installed.
>>>>>>> origin/main
#
# It builds `wado` with cargo, not tools/dev-bin.sh: a prebuilt `wado` embeds
# no runtime. It builds where cargo's configuration says.
set -xeuo pipefail
cd "$(dirname "$0")/.."

target_dir="$(tools/cargo-target-dir.sh)"
embed="$(tools/build-exe-runtime.sh "${target_dir}/exe-runtime" "${target_dir}" dev)"
WADO_EMBED_RUNTIME_DIR="${embed}" cargo build --locked --bin wado
wado="${target_dir}/debug/wado"
exe="${target_dir}/exe-test/hello"
case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*) exe="${exe}.exe" ;;
esac
mkdir -p "$(dirname "${exe}")"

<<<<<<< HEAD
WADO_RUNTIME_DIR="${runtime}" "${wado}" exe example/hello.wado -o "${exe}"
||||||| 529608971
WADO_RUNTIME_DIR="${runtime}" "${wado}" build --exe "${exe}" example/hello.wado
=======
# The embedded runtime, not one the environment names, is what links.
env -u WADO_RUNTIME_DIR "${wado}" build --exe "${exe}" example/hello.wado
>>>>>>> origin/main

# An empty environment shows the executable needs nothing from the build
# machine's. Windows' own libraries read `SystemRoot`, so it keeps the caller's.
case "${exe}" in
*.exe) output="$("${exe}")" ;;
*) output="$(env -i "${exe}")" ;;
esac
test "${output}" = "Hello, world!"
