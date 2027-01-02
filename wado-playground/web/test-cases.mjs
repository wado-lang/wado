// Programs both playground tests run, each with what it is given (`stdin`,
// `args`, `files`) and what it must print and exit with.

const program = (...lines) => `${lines.join("\n")}\n`;
const none = { stdin: "", args: [], files: {} };

export const CASES = [
  {
    name: "hello",
    ...none,
    src: program(`use { println, Stdout } from "core:cli";`, `export fn run() with Stdout {`, `    println("hello from browser");`, `}`),
    expect: "hello from browser",
  },
  {
    name: "compute+float",
    ...none,
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `export fn run() with Stdout {`,
      `    let mut s = 0;`,
      `    let mut i = 1;`,
      `    while i <= 100 { s = s + i; i = i + 1; }`,
      "    println(`sum=${s} pi=${355.0 / 113.0}`);",
      `}`,
    ),
    expect: "sum=5050 pi=3.14",
  },
  {
    // Writing to both stdout and stderr must not cross channels, and a
    // multi-byte glyph must decode intact.
    name: "stdout+stderr+utf8",
    ...none,
    src: program(
      `use { println, eprintln, Stdout, Stderr } from "core:cli";`,
      `export fn run() with (Stdout, Stderr) {`,
      `    println("out: café ☕");`,
      `    eprintln("err: naïve");`,
      `}`,
    ),
    expect: "out: café ☕",
    expectStderr: "err: naïve",
  },
  {
    name: "stdin",
    ...none,
    stdin: "from stdin ☕",
    src: program(
      `use { print, read_stdin, Stdin, Stdout } from "core:cli";`,
      `export fn run() with (Stdin, Stdout) {`,
      `    print(String::try_from_utf8(read_stdin().unwrap()).unwrap());`,
      `}`,
    ),
    expect: "from stdin ☕",
  },
  {
    // A HashMap seeds itself from `wasi:random/insecure-seed`.
    name: "hashmap",
    ...none,
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use { HashMap } from "core:collections";`,
      `export fn run() with Stdout {`,
      `    let mut m = HashMap::<String, i32>::new();`,
      `    m["k"] = 7;`,
      "    println(`k=${m[\"k\"]}`);",
      `}`,
    ),
    expect: "k=7",
  },
  {
    name: "monotonic clock",
    ...none,
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use { MonotonicClock } from "wasi:clocks";`,
      `export fn run() with (Stdout, MonotonicClock) {`,
      `    let start = MonotonicClock::now();`,
      `    MonotonicClock::wait_for(20_000_000).wait();`,
      `    MonotonicClock::wait_until(MonotonicClock::now() + 10_000_000).wait();`,
      "    println(`waited=${MonotonicClock::now() - start >= 30_000_000} resolution=${MonotonicClock::get_resolution() > 0}`);",
      `}`,
    ),
    expect: "waited=true resolution=true",
  },
  {
    name: "args",
    ...none,
    args: ["one", "two words"],
    src: program(
      `use { args, println, Environment, Stdout } from "core:cli";`,
      `export fn run() with (Environment, Stdout) {`,
      "    for let a of args() { println(`[${a}]`); }",
      `}`,
    ),
    expect: "[one]\n[two words]",
  },
  {
    name: "files",
    ...none,
    files: { "data/in.txt": "from a file" },
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use fs from "core:fs";`,
      `use { Preopens } from "core:fs";`,
      `export fn run() with (Preopens, Stdout) {`,
      `    println(fs::read_to_string("data/in.txt").unwrap());`,
      `    fs::write("copy.txt", &"written back").unwrap();`,
      `    println(fs::read_to_string("copy.txt").unwrap());`,
      `}`,
    ),
    expect: "from a file\nwritten back",
  },
  {
    // A directory named like an Object.prototype member is a directory.
    name: "files under constructor/",
    ...none,
    files: { "constructor/in.txt": "under constructor" },
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use fs from "core:fs";`,
      `use { Preopens } from "core:fs";`,
      `export fn run() with (Preopens, Stdout) {`,
      `    println(fs::read_to_string("constructor/in.txt").unwrap());`,
      `}`,
    ),
    expect: "under constructor",
  },
  {
    // A LinearArray64 is in the module's second memory.
    name: "LinearArray64",
    ...none,
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use { LinearArray64 } from "core:linear";`,
      `export fn run() with Stdout {`,
      `    let far = LinearArray64::<i64>::filled(5, -3);`,
      "    println(`far=${far.at(4)}`);",
      `}`,
    ),
    expect: "far=-3",
  },
  {
    name: "core:message",
    ...none,
    src: program(
      `use { println, Stdout } from "core:cli";`,
      `use { SharedBytes } from "core:message";`,
      `export fn run() with (Stdout, SharedBytes) {`,
      `    let shared = SharedBytes::new(b"wado");`,
      `    let streamed = shared.read_via_stream(0, 3).read_to_end_bytes();`,
      "    println(`len=${shared.len()} read=${shared.read(1, 2):?} streamed=${streamed:?}`);",
      `}`,
    ),
    expect: "len=4 read=[97, 100] as ByteList streamed=[119, 97, 100] as ByteList",
  },
  {
    name: "exit",
    ...none,
    src: program(
      `use { exit, println, Exit, Stdout } from "core:cli";`,
      `export fn run() with (Exit, Stdout) {`,
      `    println("before exit");`,
      `    exit(3);`,
      `}`,
    ),
    expect: "before exit",
    exitCode: 3,
  },
];

/** What `doc` is given, and what it must answer. */
export const DOC_CASE = {
  src: program(
    "//! A demo of <tags>.",
    "//!",
    "//! * one",
    "",
    "/// Halves `n`.",
    "pub fn half(n: i32) -> i32 {",
    "    return n / 2;",
    "}",
  ),
  // `*` became `-`, so Marl formatted it.
  markdown: program(
    "# playground",
    "",
    "A demo of <tags>.",
    "",
    "- one",
    "",
    "## Functions",
    "",
    "### `pub fn half(n: i32) -> i32`",
    "",
    "Halves `n`.",
  ),
  html: ["A demo of &lt;tags&gt;.", "<li>one</li>", "<code>pub fn half(n: i32) -&gt; i32</code>"],
};

/** Whether `out` ({ markdown, html }) is what `DOC_CASE` must answer. */
export function documentsExpected(out) {
  return out.markdown === DOC_CASE.markdown && DOC_CASE.html.every((part) => out.html.includes(part));
}

/** `run`'s options for `source` at `O1` given `stdin`, `args` and `files`, ignoring every event. */
export function runOptions(source, { stdin, args, files } = none) {
  return { source, optLevel: "O1", stdin, args, files, onEvent: () => {} };
}

/** Whether `out` ({ stdout, stderr, exitCode }) is what case `c` must produce. */
export function producesExpected(c, out) {
  return (
    out.stdout.includes(c.expect) &&
    out.exitCode === (c.exitCode ?? 0) &&
    (c.expectStderr === undefined || (out.stderr.includes(c.expectStderr) && !out.stdout.includes(c.expectStderr)))
  );
}
