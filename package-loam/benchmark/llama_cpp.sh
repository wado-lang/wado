#!/usr/bin/env bash
# The llama.cpp Vulkan arm: the row $2 of the benchmark $1, continuing the
# prompt the generate.json at $3 records, with the experts of the first $4
# layers on the CPU, on the GGUF whose path the rest of the arguments print as
# a command. Run from the benchmark directory once the build-llama-cpp task has
# built it. Without llama.cpp's release the arm is skipped, and the GGUF is not
# fetched.
set -e
source "$(dirname "$0")/../../benchmark/wado.sh"
llama=$(./fetch_llama_cpp.sh)
if [ -z "$llama" ]; then
    exit 0
fi
benchmark=$1 impl=$2 oracle=$3 cpu_experts=$4
shift 4
gguf=$("$@")
# llama.cpp's own tools run a thread per physical core.
cores=$(getconf _NPROCESSORS_ONLN)
if command -v lscpu > /dev/null; then
    cores=$(lscpu -p=core | grep -v '^#' | sort -u | wc -l)
fi
row "$impl" build/llama_cpp "$gguf" "$llama" "$oracle" -1 "$cores" "$cpu_experts" "$benchmark"
