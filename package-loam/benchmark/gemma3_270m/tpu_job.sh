# What `mise run gemma3-270m-tpu` runs on the VM: whether the device picks
# onnxruntime's tokens, then each arm of Loam and of JAX three times.
set -e
./run-pjrt --dir model example.wasm

# The VM's Python is older than JAX asks for.
export UV_CACHE_DIR=$PWD/uv-cache UV_PYTHON_INSTALL_DIR=$PWD/uv-python HOME=$PWD
curl -sSfL --retry 5 https://github.com/astral-sh/uv/releases/download/0.14.0/uv-x86_64-unknown-linux-gnu.tar.gz \
    | tar xz --strip-components=1
./uv venv -q --python 3.12 venv
# A newer sentencepiece asks for a newer protobuf than the rest allows.
VIRTUAL_ENV=$PWD/venv ./uv pip install -q gemma==4.0.1 jax[tpu]==0.12.2 sentencepiece==0.2.1

# JAX brings a libtpu of its own, so Loam runs on that one too.
plugins=(plugin.so)
if [ -e /dev/vfio/0 ]; then
    plugins+=(venv/lib/python3.12/site-packages/libtpu/libtpu.so)
else
    export JAX_PLATFORMS=cpu
fi

failed=0
for _ in 1 2 3; do
    for plugin in "${plugins[@]}"; do
        for arm in decode step; do
            echo "=== Loam $arm, $plugin ==="
            ./run-pjrt --plugin "$plugin" --dir model bench.wasm $arm
        done
    done
    for arm in decode step decode-bf16 sampler; do
        echo "=== JAX $arm ==="
        venv/bin/python jax_gemma.py $arm 2> jax.err || {
            tail -n 3 jax.err
            failed=1
        }
    done
done
exit $failed
