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

/** `run`'s options for `source` given `stdin`, `args` and `files`, ignoring every event. */
export function runOptions(source, { stdin, args, files } = none) {
  return { source, stdin, args, files, onEvent: () => {} };
}

/** Whether `out` ({ stdout, stderr, exitCode }) is what case `c` must produce. */
export function producesExpected(c, out) {
  return (
    out.stdout.includes(c.expect) &&
    out.exitCode === (c.exitCode ?? 0) &&
    (c.expectStderr === undefined || (out.stderr.includes(c.expectStderr) && !out.stdout.includes(c.expectStderr)))
  );
}
