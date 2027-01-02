# Testing

Tests are first-class syntax: a `test` block declares one, and `wado test`
finds and runs them. The runner's flags are described by `wado test --help`. A
test checks its results with [`assert`](./spec-assertions.md).

## Test Declaration Syntax

Tests are declared using the `test` keyword followed by an optional name and a block:

<!-- {"fixture":"spec_testing_declaration.wado"} -->

```wado
// Named test
test "addition works" {
    assert 1 + 1 == 2;
}

// Unnamed test
test {
    let result = compute_something();
    assert result > 0;
}

// Test with multiple assertions
test "string operations" {
    let s = "hello";
    assert s.len() == 5;
    assert s + " world" == "hello world";
}

// Expect-trap test: the test passes when the body traps
#[expect_trap]
test "panics on bad input" {
    panic("intentional panic");
}

#[expect_trap]
test {
    unreachable();
}

// Custom timeout: override the default 5 second limit
#[timeout(seconds = 30)]
test "slow computation" {
    let result = expensive_computation();
    assert result == 42;
}

// Synopsis test: runs like any test; `wado doc` renders its body as the
// module's `## Synopsis` section.
#[synopsis]
test {
    let p = Point { x: 3, y: 4 };
    assert p.length() == 5.0;
}
```

### Syntax Rules

- `test` is a contextual keyword (functions named `test` are still allowed)
- Test name is an optional string literal
- Test body is a block containing statements
- A test declares no return type and no effects, and may perform any effect. A
  function value it hands on is still bound by the function type it is moved
  into, which holds none of the test's effects
- Attributes (e.g., `#[expect_trap]`, `#[TODO]`, `#[timeout(seconds = N)]`, [`#[synopsis]`](./spec-attributes.md#synopsis), [`#[workload]`](./spec-attributes.md#workload)) may appear before the `test` keyword

## Test Semantics

### Execution

- Each test runs in isolation with fresh state: every global starts from its initializer
- Tests are independent, so they may run in any order, and concurrently
- A test passes or fails as the [Test Outcome Model](#test-outcome-model) states
- Test blocks belong to the `test` world. Compiling for any other world leaves them out
- [`core:fuel`](./stdlib-core-fuel.md) belongs to the `test` world too. A program for any other world that reaches it does not compile
- Only the test blocks of the file being tested run. A test block in a module it imports is compiled but not run, so each test runs once, from the file that declares it
- `wasi:random/insecure` and `wasi:random/insecure-seed` answer the same on every run, which both interfaces permit, so a test that hashes or draws from them behaves the same on every run
- A test may start workers. [Under `wado test`](./spec-workers.md#under-wado-test) states how they count toward its timeout, coverage and profile, and what seeds them

### Running on Another Host

`wado test --on <runner>` runs every test on the host of a runner, such as
`wado-run-pjrt` or `wado-run-webgpu`, so a test reaches what only that host
serves, such as a device. `<runner>` is a command line, split at whitespace.

`wado` still discovers, compiles and judges each file, and compiles each program
a test hands to `core:eval`. The runner loads each component and runs each test
in turn, one at a time. It also runs each program a test evaluates, which
reaches the device the test does. A runner of another Wado version is
refused before any test runs.

A runner that goes silent, does not end a test shortly after its timeout, or
runs an evaluated program for too long is stopped. The test it was running
fails, as it does where the runner exits. The runner is then started again for
the tests left, with a warning. Where the old process does not exit or the
runner does not start, they fail with the reason. A runner found lost between
two tests fails neither of them.

`--profile` and `--no-run` do not combine with `--on`.

### `#[expect_trap]` Attribute

The `#[expect_trap]` attribute inverts a test's pass/fail condition: the test
passes only if its body traps, by a `panic`, an `unreachable`, a failed `assert`
or any other trap ([Regular Tests](#regular-tests)):

<!-- {"fixture":"spec_testing_declaration.wado"} -->

```wado
#[expect_trap]
test "panics on null dereference" {
    let opt: Option<i32> = null;
    opt.unwrap();
}
```

### `#[TODO]` Attribute

The `#[TODO]` attribute marks a test for a feature not yet implemented. Its
outcome is reported on a separate axis from pass and fail
([TODO Tests](#todo-tests)):

<!-- {"fixture": "test_todo.wado"} -->

```wado
#[TODO]
test "not yet implemented feature" {
    panic("TODO: this feature is not yet implemented");
}
```

### `#[timeout(seconds = N)]` Attribute

The `#[timeout(seconds = N)]` attribute overrides the default test timeout of 5
seconds for one test. `N` is an integer literal from 1 to 86400, a day, and
`seconds` is the only key: any other argument is a compile error, and so is a
second `#[timeout]` on one test. A test that runs longer is interrupted and
fails. Under `--coverage` or `--pgo`, whose counters slow the test, the limit
is four times as long, whether it is the default or given. Time spent inside
`core:eval`'s `eval` does not count against it:

<!-- {"fixture":"spec_testing_declaration.wado"} -->

```wado
#[timeout(seconds = 30)]
test "large data processing" {
    let result = process_large_dataset();
    assert result.len() > 0;
}
```

## Test Outcome Model

Test results are classified into two independent axes: the pass/fail axis for regular tests, and the TODO axis for tests marked with `#[TODO]`.

### Regular Tests

| Condition                                               | Outcome |
| ------------------------------------------------------- | ------- |
| Body completes normally                                 | pass    |
| Body traps (panic, assert failure, unreachable)         | fail    |
| Body traps and `#[expect_trap]` is present              | pass    |
| Body completes normally and `#[expect_trap]` is present | fail    |

### TODO Tests

Tests marked with `#[TODO]` are reported separately from regular tests. They do not contribute to the pass or fail count.

| Condition               | Outcome                    | Action Required                           |
| ----------------------- | -------------------------- | ----------------------------------------- |
| Body traps              | todo (pending)             | None — the feature is still unimplemented |
| Body completes normally | todo (unexpectedly passed) | Remove `#[TODO]` — the feature now works  |

A TODO test that unexpectedly passes fails the run. This enforces cleanup: once the underlying feature is implemented, the `#[TODO]` attribute must be removed so the test joins the regular pass/fail pool.

A pending TODO test never causes a failure. So fixing a compiler bug cannot
raise the failure count: a TODO test the fix makes pass shows as unexpectedly
passed on the TODO axis, not as a failure on the pass/fail axis.

### `#![TODO]` Modules

The `#![TODO]` inner attribute applies TODO semantics to an entire module:

- If the module fails to compile, it is reported as a single pending TODO entry.
  A crash of the compiler is not such a failure: it ends the run, as it does
  for any other module.
- If the module compiles, each test block is treated as `#[TODO]`, so every one
  of them must trap, and a single test that completes normally fails the run.

### Run Result

A run reports a third axis beside the two above: compile (passed / failed),
over every file that [compiles on its own](#test-discovery). It exits non-zero
when any test fails, any TODO test unexpectedly passes, any file fails to
compile other than a `#![TODO]` module, which counts as a pending TODO instead,
or any [Markdown example](#markdown-examples) fails.

### Cached Results

A file whose tests all passed, or trapped as pending TODOs, or that compiled and
declares no `test` block, is not compiled or run again while nothing that
decided the outcome has changed. That is the `wado` binary, the stdlib it
compiles against, the run's options, the `WADO_*` environment, and every file
and environment variable the file's compile read. Those files include Kiln
generators and their inputs, and the manifests that resolve its imports. The
summary counts the file's tests as they went before and names the file on a
`cached:` line.

A result is cached only where those inputs decide it. A file is always run when
its tests perform an effect beyond writing to stdout or stderr and drawing
insecure randomness: a clock, secure randomness, the filesystem, the network,
or `core:eval` hands a test what no compile reads.

`--no-cache` runs every file and still records the passes. `--coverage`,
`--pgo`, `--profile`, `--report-fuel`, `--on` and `--no-run` neither read nor
record them.

`--explain-cache` writes to stderr why each file was not skipped, and why its
result was not recorded, a failed compile included. It first writes the binary
and the options the run's results are kept under, so two runs' logs show
whether the two could share results. For a miss it names the first input that
changed, and it shows a variable's digest, never its value. The flag itself is
not among those options. On a run that neither reads nor records results, it
says only that.

Results live in `build/test/` under the file's package root. A file in no
package keeps them in the user cache, `$XDG_CACHE_HOME/wado/test/` (else
`~/.cache/wado/test/`), so a test run writes nothing beside it.

## Test Discovery

`wado test` with no path argument walks the current directory for `*.wado`
files. It skips:

- An entry git ignores, as `git` itself answers, by every rule it reads: each
  `.gitignore`, `.git/info/exclude` and `core.excludesFile`. A tracked file is
  not ignored. Outside a git checkout, or with no `git` to ask, nothing is. A
  walked directory git ignores was named on purpose, so the walk below it is
  not narrowed.
- A git submodule, as the checkout's index records it.
- A file or directory whose name starts with `.`.
- A directory holding its own `wado.toml`. That directory is a separate
  package, walked on its own under its own `[test]` section. With no path
  argument, its files are reported as a run of their own.
- An entry the package's `[test].exclude` matches, unless its
  `[test].include` matches it too.

Symbolic links are followed, and a directory reached twice is walked once. A
symbolic link that points nowhere is skipped. A `#![generated]` file is not
skipped.

A file needs neither a `test` block nor a particular world. Every discovered
file compiles under the `test` world, where an entry point written for another
world still type-checks.

A discovered file with no `test` block does not compile on its own when a file
of the run in the same package imports it, directly or through other such files.
The importer's compile reports what is wrong in it, and the summary counts it on
an `imported:` line. Of files that only import each other, one compiles on its
own. A `#![TODO]` module does not count as an importer, since its compile may
fail. A file that names its world by
[`export(World::name)`](./spec-worlds.md#a-members-world) always compiles on its
own.

An error in a function no test calls fails each file of the package that imports
it, by [what a compile checks](./spec-diagnostics.md).

A run may compile test files of one package as one program where most of what
each loads is shared. Every file is still reported, counted and cached by
itself. Where such a program fails to compile, each of its files compiles alone,
and what that compile reports is the file's result. A run with `--coverage`,
`--pgo`, `--profile`, `--report-fuel` or `--on` compiles every file alone.

### `[test]` in `wado.toml`

```toml
[test]
exclude = ["tests/fixtures/**"]
include = ["lib/**/*_test.wado"]
```

`exclude` and `include` are lists of
[path patterns](./spec-path-patterns.md), relative to the package
root. `include` carves files back out of what `exclude` removes: a file both
match is discovered. Neither reaches what git ignores.

While `include` is empty, an excluded directory is not entered, so `dir/**`
keeps the walk out of `dir`. While it has any pattern, the walk still enters an
excluded directory to look for one, but a `wado.toml` inside an excluded
directory does not start a run of its own.

`net` states [what the tests reach over the network](#the-network-a-test-reaches).

### Path Arguments

A path argument replaces the walk of the current directory. The files the
arguments name are reported as one run, whichever packages they belong to.

- A directory argument is walked as above. A directory inside a package is
  walked from that package's root, so its `[test]` globs match as they are
  written, and the files under the directory are kept. A directory argument
  that yields no file is an error.
- A file argument is tested as given. `[test].exclude` and `[test].include` do
  not apply to it, and it compiles on its own whatever imports it.

### What a Change Reaches

`wado test --since <revision>` keeps, of the files a run would test, those in a
package that a change reaches. The run must be in a
[workspace](./spec-packages.md#workspaces) and in a git checkout.

The change is every file that differs from the commit where the branch parted
from `<revision>`. It includes what the working tree holds uncommitted, and
untracked files git does not ignore.

A change reaches a package under the workspace, a member or not, when:

- A file of the package changed. A submodule changes as a whole, with every
  package in it.
- A file of a package nested in its directory changed, since a test may
  [open it](#the-directory-a-test-reads). This does not reach what depends on
  the outer package.
- The package depends on one the change reaches, by a path source in any of its
  dependency tables or by an [inline source](./spec-packages.md#inline-sources).
- The `wado-workspace.toml` or the `wado.lock` of a workspace above the package
  changed.
- The package depends on a single file, or on a package that is gone. No
  manifest says what lies behind either, so any change reaches it.

A path [stays in its package](./spec-modules.md#paths-stay-in-their-package), so
these cover everything the package's sources name. A file in no package may name
any file, so any change reaches it.

These things decide a test and are not followed. After a change to one of them,
run without `--since`:

- A file outside the package that `--dir` or a program the test runs lets it
  read.
- A file reached through a symbolic link that leaves the package.
- A package that only an inline source names, in a file discovery does not find:
  one hidden, ignored by git, or not named `*.wado`.
- The `wado` binary, with the standard library it carries.

`wado workspace affected --since <revision>` prints the packages the change
reaches, one per line, each as its path from the workspace's directory.

### The Directory a Test Reads

A test reaches the filesystem through one preopened directory, `.`, which is the
root of the package its file belongs to: the nearest directory at or above the
file holding a `wado.toml`. A path in a test therefore means one place wherever
`wado test` is started and however the file was named. A file in no package
gets the directory `wado test` was started in.

`--dir` replaces that default with exactly the grants it names, for every file,
and `--no-dir` with none.

### The Network a Test Reaches

A test reaches public addresses alone, as
[any program does](./spec-worlds.md#the-network-a-program-reaches). A package
whose tests need more, such as a server of their own, says so in its
`wado.toml`:

```toml
[test]
net = ["public", "localhost"]
```

Each entry is a target that `--net` takes. The list replaces the default, and an
empty one keeps the tests off the network, as `--no-net` does.

`--net` and `--no-net` on the command line replace the list, for every file.
Only `wado test` reads it: a program does not grant itself the network.

### File Naming

`*_test.wado` is the recommended name for a file that contains only tests. The
suffix is not required: any file with `test` blocks contributes its tests.

```
src/
  math.wado
  math_test.wado      # Tests for math.wado (recommended convention)
  string.wado
  string_test.wado    # Tests for string.wado
```

Tests can also be placed in a separate `tests/` directory:

```
src/
  lib.wado
tests/
  integration_test.wado
```

Rationale: [WEP: Test Discovery](./wep-2026-05-02-test-discovery.md).

## Markdown Examples

A run reads each `*.md` file in a package wherever it would compile a `*.wado`
file at the same path: the walk, a path argument, `--filter` and
`[test].exclude` select both alike. A Markdown file in no package is not read.

A ` ```wado ` block names the file it quotes in an HTML comment directly before
it, with blank lines allowed between:

````markdown
<!-- {"source": "./tests/readme_test.wado"} -->

```wado
assert 1 + 1 == 2;
```
````

A comment whose body opens with `{` is a reference. It holds exactly the key
`source`, a string; any other body, key or value is a failure. Every other
comment names nothing.

A block that names a file fails unless:

- the path, relative to the Markdown file, stays inside the package;
- the named file holds the block verbatim: its lines, in order and contiguous,
  each shifted by one indentation prefix shared by all of them, a blank line
  matching a blank line;
- this run compiles the named file. A file skipped as a [cached
  result](#cached-results) counts as compiled.

Every `wado` block of the `README.md` at a package's root names a file. In any
other Markdown file, a block that names nothing is not checked.

Each failure is reported at the Markdown file and the line of the block's
opening fence, and fails the run.

Rationale:
[WEP: Markdown Examples Quote Tested Files](./wep-2026-12-16-markdown-examples.md).

## Coverage

`wado test --coverage` reports which code the tests ran, and changes no test
outcome.

```sh
wado test --coverage                        # summary on stdout, build/coverage/lcov.info
wado test --coverage=lcov,json,baseline     # the files written to build/coverage/
wado test --coverage --coverage-include=deps,stdlib
wado test --coverage --coverage-baseline FILE
```

The unit is a region: a span of source that runs as a unit. A function, method
or closure body is one, and so is each `if` branch (an `else` the source omits
included), each `match` arm, a loop body, the `else` of `let … else`, the right
operand of `&&` and `||`, the early return of `?`, and the statements after one
that can leave its block with `return`, `break`, `continue` or `?`. A region
counts as run once any test runs its start.

Each region also counts how often it ran, and LCOV carries the counts: a
function's is its body region's, a branch's the region it starts, and a line's
the largest among the innermost regions of the statements starting on it. A
test hands its counts over when it returns, so a test that traps loses them and
adds one run for each region it reached.

A region that leads to nothing but a call to `unreachable()` is not one: the
call, returned or not, is all it holds, or it holds nothing and only the call
follows it, as an omitted `else` or an empty arm may. The call is its author's
claim that no run reaches it, so there is no path to test. A region holding
`panic` or `assert` is one, since a caller that breaks a contract reaches it. See [Unrecoverable Errors](./spec-control-flow.md#unrecoverable-errors-traps).

Three measures derive from regions:

- A function ran when its body region did.
- A branch is a region one side of a choice starts: an `if` branch, a `match`
  arm, the `else` of `let … else`, the right operand of `&&` or `||`, or the
  early return of `?`.
- A line counts when a statement starts on it, and ran when the innermost
  region holding that statement did.

A `test` block is not measured, nor is a global's initializer. What is measured
is the package's own modules; `--coverage-include=deps` adds its dependencies',
and `--coverage-include=stdlib` the `core:` modules, for the standard library's
own tests. [`#[coverage(off)]`](./spec-attributes.md#coverageoff) leaves a
function, an `impl` or a module unmeasured.

`--coverage-baseline FILE` fails the run unless the regions no test ran are
exactly those FILE lists. `--coverage=baseline` writes such a file.

Rationale: [WEP: Test Coverage](./wep-2026-09-28-test-coverage.md).

## Profiles

[Recording a Profile](./spec-pgo.md#recording-a-profile) states what
`wado test --pgo` does.

## Example Test File

<!-- {"fixture":"spec_testing_math_test.wado"} -->

```wado
// spec_testing_math_test.wado
use {add, multiply} from "./sub/spec_testing_math.wado";

test "add positive numbers" {
    assert add(2, 3) == 5;
    assert add(0, 0) == 0;
}

test "add negative numbers" {
    assert add(-1, -1) == -2;
    assert add(-5, 3) == -2;
}
```
