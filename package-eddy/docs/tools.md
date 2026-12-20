# Eddy's Tools

The tools a reviewer agent reads and checks a change with. The ones still
wanted are in [TODO.md](../TODO.md#tools). The reasons come from the evaluation
set in [`eval/`](../eval/README.md).

Each tool sees the repository as the change leaves it, and nothing later. That
tree is a `git worktree`: of the branch's head in a review, and of the merge in
the evaluation, so no answer leaks from the fix that came after.

## Reading

They are in `src/tools.wado`. They take the names and inputs of Claude Code's
tools, because current models are trained on those. Paths are relative to the
repository root.

- Read: a file, numbered as `cat -n` prints it, 2000 lines from `offset`.
- Grep: ripgrep, with Claude Code's Grep parameters.
- Glob: file paths matching a glob, sorted by path. ripgrep lists them.

Reading finds more of the evaluation set's defects, most where the defect needs
something outside the diff, such as the names another program writes. It can
also talk the reviewer out of a right finding: on one entry, every run traced
the code at length and then dropped the defect a single pass had named.

## Language Services

They are in `src/symbols.wado`. They take a name, as Grep does, but find one
item's uses where Grep finds every match of the text. They read SCIP indexes of
the tree, which `rust-analyzer scip` writes for the Rust code and
`wado query scip` for the Wado code, and one reader serves both. The Wado index
leaves out the e2e fixtures (`wado-compiler/tests/**`) and Gale's generated
tests (`package-gale/tests/generated/**`). They are most of the tree's Wado,
and their stdlib uses would bury the ones a reviewer asks about.

- FindSymbol: each definition of `name` or `Owner::name`, with its lines and
  its signature.
- FindReferences: each line that uses it, with the declaration the line sits
  in.

## Running

They are in `src/tools.wado`, and build the tree with the toolchain its
`rust-toolchain.toml` names. A finding a check reproduces becomes evidence, and
one the code refutes is dropped on what the code did, not on a chain of
reasoning.

- Write: a file into the tree, such as a test or a small program.
- Run: a program at the tree's root, under a timeout, into one target
  directory every tree shares. The programs are `cargo`, and where `mise` is
  set up, `mise` and each tool it has installed for the tree, which the
  harness lists and puts on `PATH`. They cover a Rust test, `wado` itself
  (`cargo run --bin wado -- run`, `test` or `dump`), a task of the project
  (`mise run`) and a script (`node`). A review makes a bounded number of Runs,
  so a defect that will not reproduce cannot spend its turns.

What a reviewer reproduced becomes a finding's `repro`, in `src/report.wado`:
the files it wrote, the run that fails, and a text that run prints. A second
model names them from the reviewer's calls, and Eddy reads the files from the
tree, as a patch against the reviewed commit.

Eddy tries each `repro` alone after the review: its patch on a clean checkout,
its run repeated. Only a run that fails with the expected text verifies the
finding, so one that leans on another finding's files does not.
