# The startup script of the VM `tpu.sh` creates, which prepends `bucket`.
# It fetches the payload from the bucket and runs its job, uploading the log
# every few seconds, then `status`, the job's exit code.
metadata=http://metadata.google.internal/computeMetadata/v1/instance
api=https://storage.googleapis.com

# The backstop for a driver that died before it could delete this VM.
shutdown -h +60

auth() {
    curl -sf -H Metadata-Flavor:Google "$metadata/service-accounts/default/token" \
        | python3 -c 'import json, sys; print("Authorization: Bearer " + json.load(sys.stdin)["access_token"])'
}
upload() {
    curl -sf -o /dev/null -H "$(auth)" -H 'Content-Type: text/plain' --data-binary @"$1" \
        "$api/upload/storage/v1/b/$bucket/o?uploadType=media&name=$(basename "$1")"
}

run_job() {
    curl -sSf --retry 5 -H "$(auth)" "$api/storage/v1/b/$bucket/o/payload.tar?alt=media" | tar x || return
    ulimit -l unlimited # libtpu locks the memory it maps to the device.
    timeout 2400 bash job.sh
}

mkdir -p /opt/loam && cd /opt/loam || exit 1
(
    set -o pipefail
    run_job
    echo $? > status
) > job.log 2>&1 &
job=$!
while kill -0 $job 2> /dev/null; do
    sleep 5
    upload job.log
done
# The driver learns that the job ended from `status` alone, and the shutdown above
# bounds the retries.
until upload job.log && upload status; do
    sleep 5
done
