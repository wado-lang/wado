# What `mise run gemma3-270m-tpu` runs on the VM: whether the device picks
# onnxruntime's tokens, then each arm three times.
set -e
./run-pjrt --dir model example.wasm
for _ in 1 2 3; do
    for arm in decode step; do
        echo "=== $arm ==="
        ./run-pjrt --dir model bench.wasm $arm
    done
done
