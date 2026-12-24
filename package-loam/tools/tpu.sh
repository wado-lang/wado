#!/usr/bin/env bash
# Runs a job on a Cloud TPU VM of one v5e chip, prints its log, and deletes
# everything it created, however it ends. The VM costs money while it exists.
#
#   package-loam/tools/tpu.sh [--rehearse] <payload directory>
#
# The payload holds `job.sh` and the files it reads: programs built into
# components, weights. The job runs in the payload's directory, where
# `./run-pjrt <component.wasm> [args]` runs a component on the device.
#
# --rehearse runs the job on XLA's CPU plugin, on a VM that costs a few cents an
# hour, to find what is wrong before a TPU is paid for.
#
# gcloud must be signed in to a service account that may create a bucket and a
# VM and act as itself. A private bucket carries the payload and the log, so the
# VM needs no SSH.
set -euo pipefail

usage() {
    echo "usage: tpu.sh [--rehearse] <payload directory>" >&2
    exit 1
}
rehearse=
payload=
for arg in "$@"; do
    case $arg in
    --rehearse) rehearse=1 ;;
    -*) usage ;;
    *)
        [ -z "$payload" ] || usage
        payload=$arg
        ;;
    esac
done
[ -n "$payload" ] || usage
[ -f "$payload/job.sh" ] || { echo "ERROR: $payload/job.sh is missing" >&2; exit 1; }
root=$(cd "$(dirname "$0")/../.." && pwd)

account=$(gcloud config get-value account 2> /dev/null)
case $account in
*.gserviceaccount.com) ;;
*) echo "ERROR: gcloud is signed in to '$account', not to a service account" >&2; exit 1 ;;
esac

# No other run has this name, so whatever has it is this run's to delete.
name=loam-tpu-$(od -An -N8 -tx8 /dev/urandom | tr -d ' ')
bucket=$(gcloud config get-value project 2> /dev/null)-$name
staged=$(mktemp -d)
zone=

vm() {
    if [ -n "$rehearse" ]; then
        gcloud compute instances "$1" "$name" --zone="$zone" --quiet "${@:2}"
    else
        gcloud compute tpus tpu-vm "$1" "$name" --zone="$zone" --quiet "${@:2}"
    fi
}

# Whether the command that describes a resource answers that there is none. Any
# other failure, such as the network's, says nothing about the resource.
gone() {
    local answer
    ! answer=$("$@" 2>&1) && grep -qi 'not[ _]found' <<< "$answer"
}

delete_vm() {
    # A VM still being created refuses the first delete. In an EXIT trap, a bare
    # `return` would return the script's own exit code.
    for _ in 1 2 3 4 5; do
        if gone vm describe; then
            return 0
        fi
        vm delete || sleep 20
    done
    gone vm describe && return 0
    echo "ERROR: $name in $zone may still exist and cost money: delete it" >&2
    return 1
}

cleanup() {
    local status=$?
    trap '' INT TERM
    rm -rf "$staged"
    if [ -n "$zone" ]; then
        delete_vm || status=1
    fi
    if ! gone gcloud storage buckets describe "gs://$bucket"; then
        gcloud storage rm --recursive --quiet "gs://$bucket" > /dev/null 2>&1 || {
            echo "ERROR: gs://$bucket may still exist: delete it" >&2
            status=1
        }
    fi
    exit $status
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
echo "To stop: kill $$"

runner=$("$root/tools/dev-bin.sh" --path wado-run-pjrt)
if [ -n "$rehearse" ]; then
    # `wado run-pjrt` fetches it the first time it runs a program without --plugin.
    plugin=$(ls "${XDG_CACHE_HOME:-$HOME/.cache}"/wado/pinned/*/libpjrt_cpu.so | head -n 1)
else
    plugin=$("$root/tools/fetch-pjrt-plugin.sh")
fi

# The VM's image has an older glibc than this host may, so the runner brings
# the loader and the libraries it was built against.
mkdir "$staged/lib"
strip -o "$staged/wado-run-pjrt" "$runner"
cp -L "$plugin" "$staged/plugin.so"
for binary in "$staged/wado-run-pjrt" "$staged/plugin.so"; do
    for library in $(ldd "$binary" | grep -o '/[^ ]*'); do
        cp -L "$library" "$staged/lib/"
    done
done
# Without TPU_SKIP_MDS_QUERY, libtpu retries the metadata server for minutes
# where it finds no TPU. The variables after it say what it would have read.
cat > "$staged/run-pjrt" << 'EOF'
#!/bin/bash
here=$(cd "$(dirname "$0")" && pwd)
export TPU_SKIP_MDS_QUERY=1 TPU_ACCELERATOR_TYPE=v5litepod-1 TPU_WORKER_ID=0 \
    TPU_WORKER_HOSTNAMES=localhost TPU_CHIPS_PER_HOST_BOUNDS=1,1,1 TPU_HOST_BOUNDS=1,1,1
exec "$here/lib/ld-linux-x86-64.so.2" --library-path "$here/lib" "$here/wado-run-pjrt" \
    -O2 --no-spectre-mitigation --plugin "$here/plugin.so" "$@"
EOF
chmod +x "$staged/run-pjrt"

gcloud storage buckets create "gs://$bucket" --location=us-central1 \
    --uniform-bucket-level-access --public-access-prevention
tar chf "$staged/payload.tar" -C "$staged" lib wado-run-pjrt plugin.so run-pjrt -C "$(cd "$payload" && pwd)" .
gcloud storage cp "$staged/payload.tar" "gs://$bucket/payload.tar"
{
    echo '#!/bin/bash'
    echo "bucket=$bucket"
    cat "$root/package-loam/tools/tpu_startup.sh"
} > "$staged/startup.sh"

common=(--service-account="$account" --metadata-from-file=startup-script="$staged/startup.sh")
if [ -n "$rehearse" ]; then
    zone=us-central1-a
    vm create --machine-type=e2-standard-4 --scopes=storage-rw --boot-disk-size=40GB \
        --max-run-duration=1h --instance-termination-action=DELETE \
        --image-project=ubuntu-os-accelerator-images \
        --image-family=ubuntu-accel-2204-amd64-tpu-v5e-v5p-v6e "${common[@]}"
else
    # A zone is often out of chips, so each that sells a v5e is tried.
    created=
    for zone in us-central1-a us-west4-a us-west1-c us-south1-a europe-west4-b; do
        if vm create --accelerator-type=v5litepod-1 --version=v2-alpha-tpuv5-lite \
            --scopes=https://www.googleapis.com/auth/devstorage.read_write "${common[@]}"; then
            created=1
            break
        fi
        # A failed create can leave a node behind, which only this loop knows of.
        delete_vm
    done
    [ -n "$created" ] || { echo "ERROR: no zone gave a v5e" >&2; exit 1; }
fi

echo "$name runs the job in $zone"
read_log() { gcloud storage cat "gs://$bucket/job.log" > "$staged/job.log"; }
# The cleanup deletes the bucket's copy of the log, so the job is done only once
# the log is here too.
for _ in $(seq 360); do
    if status=$(gcloud storage cat "gs://$bucket/status" 2> /dev/null) && read_log; then
        cat "$staged/job.log"
        exit "$status"
    fi
    sleep 8
done
if read_log; then
    cat "$staged/job.log"
fi
echo "ERROR: the job did not finish, or its log could not be read" >&2
exit 1
