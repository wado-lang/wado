# Experts on the CPU

A design sketch for gpt-oss-20b with llama.cpp's latency on the RTX 4060 Ti,
which Loam [reached](../benchmark/README.md#gpt-oss-20b). The GPU holds as many experts as
its budget allows. Today an expert it lacks is written into a pool slot before
the layer runs. Under this design, the CPU computes that expert where the bytes
already are, and only the expert's input and output cross PCIe.

## What others do

The sources are documents and papers, never code.

- llama.cpp's `--n-cpu-moe N`
  ([guide](https://huggingface.co/blog/Doctor-Shotgun/llamacpp-moe-offload-guide))
  keeps the experts of the first N layers in RAM, and the CPU computes them.
  Attention, the router and the dense weights stay on the GPU. For a prompt of
  32 tokens or more, it copies the CPU's weights to the GPU instead. The
  placement is static, by layer.
- Fiddler ([arXiv 2402.07033](https://arxiv.org/abs/2402.07033)) places the
  most popular experts on the GPU. For each expert a pass routes s tokens to,
  it computes on the GPU if the GPU holds the expert. Otherwise it copies the
  weights over if `cpu(s) > gpu(s) + copy`, and else it computes on the CPU.
  GPU time is about flat in s, and CPU time grows with s. Moving the
  activations costs under 1%.
- Strata ([how it works](https://github.com/Niko1221/Strata/blob/main/docs/HOW_IT_WORKS.md))
  holds attention, the routers and a cache of the most-used experts in VRAM,
  and keeps learning which experts those are. RAM holds every expert. The CPU
  computes the uncached ones in place, with AVX-512 or AVX2, while the GPU
  computes the cached ones. During attention it prefetches the next layer's
  experts over PCIe. Its other gains are speculative decoding (MTP heads,
  prompt lookup), and neither changes the tokens a greedy run picks.

## Measured here

On the RTX 4060 Ti machine, a Ryzen 7 5700X with 8 cores, 32 MiB of L3 and no
AVX-512. One expert is 14,014,080 bytes as the `q4f16` export stores it.

| What                                                                 | Figure                                  |
| -------------------------------------------------------------------- | --------------------------------------- |
| One guest core, one product of i8 activations alone, DRAM            | 10.84 GB/s of stored bytes              |
| One guest core, `cpu_experts.wado`'s whole expert, 8-bit activations | 4.82 GB/s                               |
| The same over workers, 40 experts each: 1, 4 and 8 workers           | 4.36, 16.52 and 28.71 GB/s              |
| Host time of a write to a slot, one layer's `gate_up_proj` at once   | 3.96 GB/s                               |
| A slot's copy out of host memory, the write's first step             | 16.5 GB/s                               |
| A host step's round trip: a kernel's row of 2880 f32 read, written   | 0.06 times one expert on one core       |
| GPU pools of 5 GB, `LayerOrder`: a step's experts held               | 80.8% of 1344, 258 MB loaded a token    |
| The same, a step filling at most 2 slots a layer                     | 80.4%, 0.8% on the host, 253 MB a token |
| The same, a step filling at most 1                                   | 80.0%, 5.2% on the host, 199 MB a token |
| The same, a step filling none                                        | 69.0%, 31.0% on the host                |
| GPU pools of 5 GB, `Farthest` (the bound)                            | 87.1%                                   |
| GPU pools of 6.3 GB, as llama.cpp's best arm, `Recent`               | 84.7%                                   |

```sh
(cd package-loam && wado run -O2 --no-spectre-mitigation tools/cpu_expert_speed.wado)
(cd package-loam && wado run -O2 --no-spectre-mitigation tools/cpu_expert_scaling.wado)
(cd package-loam && wado run tools/expert_eviction.wado -- \
    example/gpt-oss-20b/build/fetches.json 5000000000 6300000000)
(cd package-loam/example/gpt-oss-20b && \
    wado run-webgpu -O2 --no-spectre-mitigation --dir . profile.wado -- 5000000000 0)
```

The replay covers 14 generated tokens. The first row timed one product's i8
dot alone, without its zero point. The kernel quantizes the activations to 8
bits a block, as llama.cpp's CPU products do: they part from the decomposition
by up to 1% of the largest value on `experts_case`, past
[the tolerance](./design.md#the-tolerance) a device's product is held to, as a
batch's placement on a GPU makes an engine's results part. It reads the scales
as the export stores them, f16, and widens them as it goes, as the host holds
every expert once.

## Measured on gpt-oss-20b

The benchmark's 32 tokens, with the GPU's pools at 5 GB:

| Experts the pools lack                                                 | Throughput     |
| ---------------------------------------------------------------------- | -------------- |
| Written into a slot from the files                                     | 1.59 tokens/s  |
| Computed on one guest core, as `cpu_experts.wado` does                 | 5.69 tokens/s  |
| Written from host memory, at most 2 a layer a step, the rest computed  | 10.65 tokens/s |
| Computed on 8 workers, none written in a step                          | 12.43 tokens/s |
| Computed on 8 workers, at most 2 a layer a step written from the files | 7.01 tokens/s  |
| Not written, nor computed (the bound the pass sets)                    | 24.28 tokens/s |

```sh
(cd package-loam/benchmark && mise run gpt-oss-20b)
```

The last row left the call to `written` in `HeldExperts::fetched` out by hand.
In the second, the decode steps write nothing, so the pools hold what the
prompt left in them, and the host computes 39% of the picks. In the third, the
host computes 0.7% of them, and the writes take most of a token's time: the
32 tokens and their prompt write 9.0 GB. With workers, the host holds no expert
whole, so a write reads the files, which the fifth row shows costs more than
computing.

## The budget

The target is llama.cpp's latency. At 5 GB the GPU lacks 19.2% of 96 picks,
18.4 experts. At the 4.82 GB/s a whole expert runs at, one core computing them
all takes 2.1 times as long as llama.cpp takes for a token, so one core cannot
compute every miss: a step writes most of them
into slots, as the choice per expert below does. The GPU's own work overlaps
what the host computes, so a token takes the longer of the two plus one round
trip per layer.

## Constraints

- The guest has one thread. A Component Model thread is cooperative, so one
  instance computes on one core, while llama.cpp and Strata use all of them.
- The guest's own memory addresses 4 GiB, and the experts the GPU lacks at
  5 GB take 5.75 GB. A `LinearArray64` holds them whole. Its accesses are
  bounds-checked one by one, and the figure above is with
  `--no-spectre-mitigation`, as every benchmark runs.
- The GPU drops to low clocks when idle. Each layer waiting on the CPU idles
  it, which may keep its kernels at the 18 GB/s measured under partial load.

## Design

1. Placement. The GPU pools stay as they are, under the eviction order the
   replay ranks best. Without workers, `WebGpuBackend` holds every expert of a
   shared pool's layers in a `LinearArray64`, which `HeldExperts::pools` hands
   it at load, and writes a slot from there rather than from the files. With
   workers, each holds its share of the rows instead, and a slot is written
   from the files.
2. Choice per expert. `HeldExperts::fetched` chooses by where the experts are
   held. A step longer than one token writes every miss into slots in each
   case.

   | The experts the pools lack | A step of one token                                                      |
   | -------------------------- | ------------------------------------------------------------------------ |
   | Held whole by the host     | writes the first 2 of a layer; the host computes the rest                |
   | Held as rows by workers    | writes only into slots no expert holds yet; the workers compute the rest |
   | Held only in the files     | writes every miss                                                        |

   A write from host memory costs the host about what computing the expert
   does, and the expert then stays for the tokens after. A write from the
   files costs more than the workers computing it, as the two rows of 8
   workers in [Measured on gpt-oss-20b](#measured-on-gpt-oss-20b) show, so a
   write that evicts one is paid again each time the evicted one returns. A
   slot no expert holds yet is written all the same: it costs one read, once.
3. One layer. The host step answers slot -1 for an expert the pools lack.
   WebGPU's `Graph::expert_mixture` copies the picks, the layer's input rows
   and the picks' weights out, then queues every pick's products, which look
   their slots up on the device and leave a pick of slot -1 zero. It waits for
   the copy alone, computes those picks on the host while the device runs the
   products, and adds them.
4. The kernel. It is Wado on `core:simd`, in `cpu_experts.wado`; `CpuBackend` stays
   the reference and keeps its speed. Activations are quantized to i8 per
   block of 32, once per row for every worker, which `relaxed_dot` multiplies
   with the 4-bit weights, and four rows share each block's activations.
5. Ahead of time. The TODO item Experts loaded ahead applies the next layer's
   router early. It then also tells the CPU which guest-held experts to warm
   and which file ranges to read.

## Keeping the GPU busy

The GPU reaches its full speed only with no gap in its queue: a gap lowers its
clocks, and its kernels then run at the 18 GB/s of partial load. A layer's MoE
output gates the next layer's attention, and the next token gates on the last
layer, so a single sequence offers the GPU no other token's work to fill a
gap. The design has to remove the gaps rather than fill them.

- Balance each layer. The GPU waits for the CPU by the CPU's time less its
  own. The choice per expert minimizes the longer of the two, not each
  expert's own cost: when the CPU's share would outlast the GPU's, the misses
  it would finish last are written into slots instead, and the GPU computes
  them.
- Submit ahead. The host step queues every kernel that does not read the
  CPU's outputs before it waits for them, so the queue holds the held experts,
  the early router of the next layer, and the next layer's writes.
- More tokens a pass. Speculative decoding, as Strata's prompt lookup does,
  checks several drafted tokens in one pass: the GPU reads each weight once
  for all of them, and a greedy run picks the same tokens. The CPU's share
  grows with the experts the extra tokens route to, so this one is measured
  against the balance above.

## Parallelism: the decision

In B, the host runs N instances of the program, one thread each, and each
computes a share of the experts.

| Option                 | Cores | Cost                                                      |
| ---------------------- | ----- | --------------------------------------------------------- |
| A. One guest core      | 1     | none beyond the design                                    |
| B. Worker instances    | N     | workers in the `wado` host, and a Wado API for them       |
| C. The PJRT CPU plugin | all   | both hosts in one runner; XLA's speed on 4-bit is unknown |

A was built and measured, and it cannot reach the target:

- At 5 GB, a step of one token misses 170 MB of experts under `Farthest`, the
  bound no eviction order passes, and 251 MB under `LayerOrder`. One core
  writes them at about 6 GB/s or computes them at 4.68 GB/s, 0.8 to 1.4 times
  a token's budget at the target.
- A write crosses the RTX 4060 Ti's PCIe ×8 as well: the benchmark's 9 GB
  over its 32 tokens add, at best, 0.75 of a token's kernel time to each. So a miss
  must be computed where it is held, on the CPU, rather than written.
- A larger pool is not open either: while the device held the 1.16 GB
  embedding, pools of 5.5 GB ran it out of memory.

So the decision is B, through
[WEP: Workers and Messages](../../docs/wep-2026-12-04-workers-and-messages.md).

## Workers

`WebGpuBackend::spread_experts` starts one worker for every two hardware
threads, and none below 4 threads: one worker computes an expert slower than
the host alone. A layer misses 0.77 experts a token on average, so a worker computing
whole experts would leave the rest idle. Each worker holds instead a share of
every expert's rows, whole runs of 4, and every miss runs on all of them in two
rounds: `up`'s rows through the SwiGLU, then `down`'s. The main instance joins
the answers in the workers' order, so a token's output is one core's, bit for
bit, whatever the worker count.

A request carries its rows, and an answer its values, as f32 in a
`SharedBytes`: encoded as CBOR, a round of 6 workers took ten times as long. A
buffer is read straight into linear memory, never through the GC heap. A worker
reads its share of a weight 1 MiB at a time, so the read adds 1 MiB to what it
holds rather than a second share.

| One expert of gpt-oss-20b, on the machine above | Time, the host alone's as 1 |
| ----------------------------------------------- | --------------------------- |
| On the host alone                               | 1.00                        |
| 1 worker                                        | 1.05                        |
| 4 workers                                       | 0.36                        |
| 8 workers                                       | 0.30                        |
| 16 workers                                      | 0.32                        |

```sh
(cd package-loam && wado run -O2 --no-spectre-mitigation tools/cpu_expert_workers.wado -- 8)
```

The main instance keeps no copy of what the workers hold:

| `example/gpt-oss-20b/webgpu.wado`'s peak RSS, by `/usr/bin/time -v` | RSS     |
| ------------------------------------------------------------------- | ------- |
| Without workers                                                     | 18.0 GB |
| 8 workers                                                           | 19.9 GB |

## Where a write's host time goes

A write from host memory copied the bytes three times: out of the
`LinearArray64` into a `LinearArray`, into the `Vec` wasmtime lifted
`write-buffer-with-copy`'s `list<u8>` into, and into wgpu's staging. Of the
host's samples over the 32 timed tokens:

| What                                                       | Share |
| ---------------------------------------------------------- | ----: |
| `memmove`                                                  |   47% |
| of which in wgpu's `Queue::write_buffer`, into staging     |   19% |
| of which unattributed, the copy out of the `LinearArray64` |   28% |
| `linear_lift_list_from_memory`, into the `Vec`             |    7% |

The host's `write-buffer-with-copy` now reads the guest's bytes in place, so a
write copies them twice, and `profile.wado`'s 32 tokens take 0.92 of the time
the three copies did. A slot written costs about what computing it does, so what remains is
in how many are written, not in how.

```sh
(cd package-loam/example/gpt-oss-20b && perf record -k CLOCK_MONOTONIC \
    --call-graph dwarf,8192 -F 199 -- wado run-webgpu --profile=perfmap -O2 \
    --no-spectre-mitigation --dir . profile.wado -- 5000000000 32)
```

The run goes on past the timed tokens, into a profiled pass and the write
benchmark, so `perf report --time` keeps only the timed window. JIT frames carry
no unwind tables, so a guest's `memory.copy` reaches `memmove` with no caller.
