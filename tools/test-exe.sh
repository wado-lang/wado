#!/usr/bin/env bash
# Build the runtime library for this host, build `wado` embedding it as the
# release does, link the examples below with `wado exe`, and run each
# executable. CI runs it on Linux, macOS and Windows, from Git Bash on Windows,
# where no mise is installed.
#
# It builds `wado` with cargo, not tools/dev-bin.sh: a prebuilt `wado` embeds
# no runtime. It builds where cargo's configuration says.
set -xeuo pipefail
cd "$(dirname "$0")/.."

target_dir="$(tools/cargo-target-dir.sh)"
embed="$(tools/build-exe-runtime.sh "${target_dir}/exe-runtime" "${target_dir}" dev)"
case "$(uname -s)" in
Linux)
    target="$(tools/release-target.sh)"
    WADO_EMBED_RUNTIME_DIR="${embed}" cargo build --locked --bin wado --target "${target}"
    wado="${target_dir}/${target}/debug/wado"
    tools/check-static.sh "${wado}"
    ;;
*)
    # The release target is the host's. Naming it would compile again what the
    # host's builds left in target/.
    WADO_EMBED_RUNTIME_DIR="${embed}" cargo build --locked --bin wado
    wado="${target_dir}/debug/wado"
    ;;
esac

# Link `$1` as `$2`, with the options after `$3`, and check that it prints `$3`.
# A directory is a package, linked from inside it with no file named.
link_and_run() {
	local exe="${target_dir}/exe-test/$2"
	local options=("${@:4}")
	case "$(uname -s)" in
	MINGW* | MSYS* | CYGWIN*) exe="${exe}.exe" ;;
	esac
	mkdir -p "$(dirname "${exe}")"

	# bash 3.2, which macOS has, calls an empty array unbound, hence the `+`.
	# The embedded runtime, not one the environment names, is what links.
	if [[ -d "$1" ]]; then
		(cd "$1" && env -u WADO_RUNTIME_DIR "${wado}" exe ${options[@]+"${options[@]}"} -o "${exe}")
	else
		env -u WADO_RUNTIME_DIR "${wado}" exe ${options[@]+"${options[@]}"} "$1" -o "${exe}"
	fi

	# An empty environment shows the executable needs nothing from the build
	# machine's. Windows' own libraries read `SystemRoot`, so it keeps the
	# caller's.
	local output
	case "${exe}" in
	*.exe) output="$("${exe}")" ;;
	*) output="$(env -i "${exe}")" ;;
	esac
	test "${output}" = "$3"
}

link_and_run example/hello.wado hello "Hello, world!"
# A Kiln generator's output reaches the compile by the path the host canonicalized,
# which on Windows carries the verbatim `\\?\` prefix.
link_and_run example/hello-kiln/src/main.wado hello-kiln "Hello, Kiln!"
# The manifest names the entry by an absolute path, which on Windows starts with
# a drive and is separated by `\`.
link_and_run example/hello-kiln hello-kiln-package "Hello, Kiln!"

# The grant an executable holds: it reaches the closed port only where
# `wado exe` was told it may.
net_program="${target_dir}/exe-test/net.wado"
cat >"${net_program}" <<'WADO'
use { println, Stdout } from "core:cli";
use { IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket } from "wasi:sockets";

export fn run() with (Stdout, TcpSocket) {
    let tcp = TcpSocket::create(IpAddressFamily::Ipv4).unwrap();
    let closed = IpSocketAddress::Ipv4(Ipv4SocketAddress { port: 1, address: [127, 0, 0, 1] });
    println(`${tcp.connect(closed).wait():?}`);
}
WADO
link_and_run "${net_program}" net-default "Result::Err(ErrorCode::AccessDenied)"
link_and_run "${net_program}" net-granted "Result::Err(ErrorCode::ConnectionRefused)" --net 127.0.0.1
