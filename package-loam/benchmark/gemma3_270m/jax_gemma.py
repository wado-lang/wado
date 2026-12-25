"""Gemma 3 (270M) on JAX, through Google's `gemma` package, timed as
`../generate.wado` times it. The argument names the arm:

- decode: the tokens after the first in one compiled loop, computed in f32 from
  weights held in bf16. Loam's `decode` arm does the same, but for the few
  weights bf16 would round, which it holds in f32.
- step: a compiled step and a read back a token, in the same types.
- decode-bf16: `decode` computed in bf16, the type the package's weights select.
- sampler: the package's own `Sampler` as it comes.
"""

import json
import sys
import time

import jax
import jax.numpy as jnp
from gemma import gm

STEPS = 32
ITERATIONS = 3
# The positions the cache holds: the prompt's 6 and the 32 after it fit.
CAPACITY = 64

arm = sys.argv[1]
with open("model/generate.json") as file:
    recorded = next(g for g in json.load(file)["generate"] if g["prompt"] == "Hello, my name is")

params = gm.ckpts.load_params(gm.ckpts.CheckpointPath.GEMMA3_270M_IT)
dtype = jnp.bfloat16 if arm in ("decode-bf16", "sampler") else jnp.float32
model = gm.nn.Gemma3_270M(dtype=dtype)
prompt = jnp.asarray([recorded["ids"]])


def forward(params, tokens, cache, past):
    """The token ranked first after `tokens`, which follow the `past` tokens
    `cache` holds, and the cache holding them too."""
    params = jax.tree.map(lambda weight: weight.astype(dtype), params)
    positions = past + jnp.arange(tokens.shape[1])
    out = model.apply(
        {"params": params},
        tokens=tokens,
        cache=cache,
        positions=positions[None],
        attention_mask=(jnp.arange(CAPACITY) <= positions[:, None])[None],
        return_last_only=True,
    )
    return out.logits.reshape(-1).argmax(), out.cache


@jax.jit
def prefill(params, cache):
    return forward(params, prompt, cache, 0)


@jax.jit
def step(params, token, cache, past):
    return forward(params, token.reshape(1, 1), cache, past)


@jax.jit
def loop(params, token, cache):
    def body(state, past):
        token, cache = forward(params, state[0].reshape(1, 1), state[1], past)
        return (token, cache), token

    first = prompt.shape[1]
    return jax.lax.scan(body, (token, cache), jnp.arange(first, first + STEPS - 1))[1]


sampler = gm.text.Sampler(model=model, params=params)
# The package's sampler answers in text, and the other arms in token ids.
expected = sampler.tokenizer.decode(recorded["generated"]) if arm == "sampler" else recorded["generated"]


def generate():
    if arm == "sampler":
        return sampler.sample(recorded["prompt"], max_new_tokens=STEPS)
    cache = model.init_cache(batch_size=1, dtype=dtype, cache_length=CAPACITY)
    token, cache = prefill(params, cache)
    picked = [int(token)]
    if arm == "step":
        for past in range(prompt.shape[1], prompt.shape[1] + STEPS - 1):
            token, cache = step(params, token, cache, past)
            picked.append(int(token))
        return picked
    return picked + jax.device_get(loop(params, token, cache)).tolist()


generate()
started = time.perf_counter_ns()
for _ in range(ITERATIONS):
    generated = generate()
elapsed = time.perf_counter_ns() - started

print(json.dumps({
    "benchmark": "gemma3-270m", "phase": "generate", "iterations": ITERATIONS,
    "elapsed_ns": elapsed, "work_per_iter": STEPS, "unit": "tokens",
}))
print(f"  jax {jax.__version__} on {jax.devices()}, matches onnxruntime: {generated == expected}")
print(f"  generated = {generated!r}")
