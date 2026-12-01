// Programs both playground tests run, each with the output it must print.

export const CASES = [
  {
    name: "hello",
    src: `use { println, Stdout } from "core:cli";\n\nexport fn run() with Stdout {\n    println("hello from browser");\n}\n`,
    expect: "hello from browser",
  },
  {
    name: "compute+float",
    src: `use { println, Stdout } from "core:cli";\n\nexport fn run() with Stdout {\n    let mut s = 0;\n    let mut i = 1;\n    while i <= 100 { s = s + i; i = i + 1; }\n    println(\`sum=\${s} pi=\${355.0 / 113.0}\`);\n}\n`,
    expect: "sum=5050 pi=3.14",
  },
  {
    // Exercises cli.js stream routing + per-stream decoders: writing to both
    // stdout and stderr must not cross channels, and a multi-byte glyph must
    // decode intact.
    name: "stdout+stderr+utf8",
    src: `use { println, eprintln, Stdout, Stderr } from "core:cli";\n\nexport fn run() with (Stdout, Stderr) {\n    println("out: café ☕");\n    eprintln("err: naïve");\n}\n`,
    expect: "out: café ☕",
    expectStderr: "err: naïve",
  },
];

/** Whether `out` ({ stdout, stderr }) is what case `c` must print. */
export function printsExpected(c, out) {
  return (
    out.stdout.includes(c.expect) &&
    (c.expectStderr === undefined || (out.stderr.includes(c.expectStderr) && !out.stdout.includes(c.expectStderr)))
  );
}
