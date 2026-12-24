---
name: tpu
description: Applies to running anything on a Cloud TPU, Loam or any other program under `wado run-pjrt`, and to estimating what that costs. Read this skill every time, rather than relying on memory of it.
---

# Running on a Cloud TPU

`package-loam/tools/tpu.sh` creates a VM of one v5e chip, runs a job on it,
prints the log, and deletes the VM and the bucket it used. Never create a TPU by
hand: the script is what guarantees the deletion.

## Before paying

1. Ask the user before each session that creates a TPU, with the estimate: the
   price per chip-hour on <https://cloud.google.com/tpu/pricing> times the time.
   Creating, running and deleting the VM for Gemma 3 takes about 15 minutes.
2. Run the program on XLA's CPU plugin here, with `wado run-pjrt` and no
   `--plugin`. `wado test` skips the programs that download a model, so one may
   not even compile.
3. Rehearse the job with `--rehearse`, which runs it on a VM that costs a few
   cents an hour. It covers all but the TPU itself.

## Running

```sh
package-loam/example/gemma3-270m/fetch.sh
cd package-loam/benchmark
mise run gemma3-270m-tpu --rehearse && mise run gemma3-270m-tpu
```

For another program, copy what the `gemma3-270m-tpu` task does: build each
program into a component here, and put it beside its weights and a `job.sh`. The
VM needs neither `wado` nor the checkout.

Run it in the background, since it outlasts a foreground command. To stop it, run
the `kill` the script prints when it starts. A signal to the `mise` task may not
reach the script, and `kill -9` skips the deletion. The VM shuts itself
down after 60 minutes, but does not delete itself.

## Afterwards

Check that nothing is left, whatever the script printed:

```sh
for zone in us-central1-a us-west4-a us-west1-c us-south1-a europe-west4-b; do
  gcloud compute tpus tpu-vm list --zone=$zone
done
gcloud compute instances list
gcloud storage ls
```

Record the figures in the tables that hold them: `package-loam/benchmark/README.md`
and `package-loam/docs/devices.md`.

## When it fails

- `SERVICE_DISABLED`: the user enables the Cloud TPU API (`tpu.googleapis.com`)
  in the console.
- `no more capacity in the zone`: the script goes on to the next zone. When
  every zone is out, try again later.
- `GPUS_ALL_REGIONS` exceeded: that quota is Compute Engine's, which counts a TPU
  machine type (`ct5lp-*`) against it. The Cloud TPU API has a quota of its own,
  so a TPU is created through `gcloud compute tpus tpu-vm`.
- `No jellyfish device found`: the machine has no TPU.
- SSH to a VM, IAP included, is refused from a cloud session. The log and the
  exit code come through the bucket.

## Reading the result

A figure alone does not say whether it is good. JAX is the runtime to set it
against, on the same VM: it reaches the TPU through XLA as Loam does, while
onnxruntime and llama.cpp reach none. Compare arms that compute in the same
type, since a TPU runs bf16 far faster than f32. The `gemma` package computes in
the type its weights are held in, bf16, unless they are cast.
`package-loam/benchmark/gemma3_270m/jax_gemma.py` does that cast. JAX is run as a
black box: read its documentation and docstrings, never its code.
