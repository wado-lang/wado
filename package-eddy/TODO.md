# Eddy TODO

## Recall

- Find #1697's defect: `gen_repeat_body` decides an Optional with a plain
  first-set check and ignores the lowered strategy. Two searches read the
  function whole and twenty candidates were kept, thirteen of them reproduced,
  and none named it, so what is left to change is the prompt or the model,
  not what is read. #1204, #1915 and #2310 were not measured with the same
  settings.

## Tools

The tools a reviewer still lacks, beside those
[docs/tools.md](./docs/tools.md) describes:

- The pull request's own description, given with its diff. The reviewer gets
  only the title, so it does not know what the change meant to do.
- Log, blame and pickaxe (`git log -S`), up to the merge and no further. They
  tell whether the change wrote a line or only moved it, and why a line was
  written as it was. The history check of the evaluation set rested on them.
  The evaluation's worktree shares the repository's objects, the later commits
  included, so it cannot serve them as it is.
- The Wado code indexed with the toolchain built at the merge's revision. The
  evaluation indexes it with today's `wado`, which reads an old tree through
  today's standard library and language.
- Hover and diagnostics, which an index does not carry.
- A failed assertion told apart from a test that did not compile by more than
  the expected text, which the reviewer chooses.

## Performance

The symbol tools cost each evaluation entry an index of its tree before the
reviewer starts, and the load of that index. Each part, measured on this
repository, as a multiple of a whole-index load of the 91 MB Rust index:
`fs::read`, `grog::decode` and adding each document:

| Part                                           | Cost                                    |
| ---------------------------------------------- | --------------------------------------- |
| `rust-analyzer scip` over a whole tree         | ~63×                                    |
| Compiling a program that imports `scip.proto`  | 16× and 1.8 GB the first time, 8× after |
| `fs::read` of the Rust index                   | 0.39×                                   |
| `wado query scip`, per `.wado` file on 4 cores | 1/120×                                  |

The middle two come from a probe under `wado run -O2` timing each step with
`core:benchmark`; the per-file figure from `wado query scip` over 200 e2e
fixtures.

The load reads the index a document at a time, out of linear memory. Each part
of it as a multiple of `fs::read` of the Rust index, measured with a probe
under `wado run -O2` timing each step with `wasi:clocks`
(`--gc-heap-initial 1g` for the 1 GiB heap):

| Part                                              | Cost |
| ------------------------------------------------- | ---- |
| `fs::read_linear` of the Rust index               | 0.8× |
| `SymbolIndex::add`, a document at a time          | 2.3× |
| The same, the guest started at a 1 GiB heap       | 1.9× |
| The same read out of a GC `ByteList`              | 3.3× |
| `grog::decode` of the whole index, for comparison | 19×  |

- `wado query scip`: each file is an entry of its own, so each analysis
  loads and checks the standard library again. Analyses that share what they
  have already checked would cut the per-file cost to the file's own.
- Compiling the Grog-generated `scip.proto` bindings: find whether the
  generated source is larger than it needs to be or the compiler is slow on
  it.
- `fs::read`: reading one whole file is far below what the host reads.
  Find where the stdlib or the host spends it.
- `SymbolIndex::add`: the gap between the default heap and a 1 GiB one is
  the copying GC re-copying the live set on each cycle. The input bytes are
  out of the GC heap; what stays live is the index itself, a `Site` object per
  occurrence.
- Reuse an entry's indexes across evaluation runs instead of rebuilding
  them with each snapshot. `rust-analyzer scip` dominates and cannot be made
  faster here.
- Run a review's searches at once. The agent loop's blocking requests keep
  them in turn, and a review takes about as long as its searches added up.
  A search that runs code writes into the one tree, so under `--no-run` they
  can share it, and otherwise each needs a tree of its own.
