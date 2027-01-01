// mise run test-hooks
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";

const HOOK = join(import.meta.dirname, "incremental-gc.sh");

// A file was last read when it was written unless `hoursUnread` says otherwise.
type Entry = {
  executable?: boolean;
  hoursOld?: number;
  hoursUnread?: number;
  linkedFrom?: string;
};

// A target directory in cargo's build-dir layout: each unit in
// `debug/build/<package>/<hash>/`, its outputs in `out/` and its fingerprint in
// `fingerprint/`, named for what the unit is.
function layout(root: string, files: Record<string, Entry>) {
  const hoursAgo = (hours: number) => Date.now() / 1000 - hours * 3600;
  for (const [path, entry] of Object.entries(files)) {
    const { executable = false, hoursOld = 0, hoursUnread = hoursOld, linkedFrom } = entry;
    const full = join(root, "debug", path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, "");
    if (executable) {
      chmodSync(full, 0o755);
    }
    utimesSync(full, hoursAgo(hoursUnread), hoursAgo(hoursOld));
    if (linkedFrom !== undefined) {
      const link = join(root, "debug", linkedFrom);
      mkdirSync(dirname(link), { recursive: true });
      linkSync(full, link);
    }
  }
}

// Runs the hook over `files` with the free bytes `df` prints, a shell script
// run in the target directory, and hands `check` the paths that are left.
// `commands` are further scripts to put in place of what is on PATH.
function collect(
  files: Record<string, Entry>,
  df: string,
  check: (at: (path: string) => boolean) => void,
  commands: Record<string, string> = {},
) {
  const root = mkdtempSync(join(tmpdir(), "incremental-gc-"));
  const bin = mkdtempSync(join(tmpdir(), "incremental-gc-bin-"));
  const command = (name: string, script: string) =>
    writeFileSync(join(bin, name), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  // The hook holds back while any cargo runs, which a test cannot rule out.
  command("pgrep", "exit 1");
  command("df", `cd '${root}'\n${df}`);
  command("findmnt", "echo rw,relatime");
  for (const [name, script] of Object.entries(commands)) {
    command(name, script);
  }
  try {
    layout(root, files);
    const { WADO_BIN_MIN_AGE_MIN: _, ...env } = process.env;
    const { status, signal, stderr } = spawnSync(HOOK, {
      env: { ...env, PATH: `${bin}:${process.env.PATH}`, CARGO_TARGET_DIR: root },
      encoding: "utf8",
    });
    assert.ok(status === 0 || signal === "SIGTERM", stderr);
    check((path) => existsSync(join(root, "debug", path)));
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(bin, { recursive: true, force: true });
  }
}

test("below the floor, the hook spends what a build can make again and nothing it reads", () => {
  collect(
    {
      "incremental/wado-abc/s-1/dep-graph.bin": {},
      // Sorted first, a unit with no out/ must not end the walk.
      "build/aaa/0000/fingerprint/lib-aaa": {},
      "build/num/1111/fingerprint/lib-num": {},
      "build/num/1111/out/libnum-1111.rlib": {},
      "build/num/1111/out/num-1111.0a.rcgu.dwo": {},
      "build/num/1111/out/num-1111.0b.rcgu.dwo": { linkedFrom: "incremental/num-1/s-1/0b.dwo" },
      "build/num/2222/fingerprint/run-build-script-build-script-build": {},
      "build/num/2222/out/bindings.tmp.rs": {},
      "build/e2e/3333/fingerprint/test-integration-test-e2e": { hoursOld: 2 },
      "build/e2e/3333/out/e2e-3333": { executable: true, hoursOld: 2 },
      "build/e2e/4444/fingerprint/test-integration-test-e2e": {},
      "build/e2e/4444/out/e2e-4444": { executable: true },
      "build/cli/5555/fingerprint/bin-wado": { hoursOld: 2 },
      "build/cli/5555/out/wado": { executable: true, hoursOld: 2 },
      "build/cli/6666/fingerprint/bin-wado": { hoursOld: 2 },
      "build/cli/6666/out/wado": { executable: true, hoursOld: 2, linkedFrom: "wado" },
    },
    "echo 0",
    (at) => {
      assert.ok(!at("incremental/wado-abc"), "incremental state is spent");
      assert.ok(!at("build/num/1111/out/num-1111.0a.rcgu.dwo"), "split DWARF is spent");
      assert.ok(
        at("build/num/1111/out/num-1111.0b.rcgu.dwo"),
        "split DWARF incremental/ also holds frees nothing, so it stays",
      );
      assert.ok(at("build/num/1111/out/libnum-1111.rlib"), "a library stays");
      assert.ok(at("build/num/2222/out/bindings.tmp.rs"), "a build script's output stays");
      assert.ok(!at("build/e2e/3333"), "a stale test unit goes whole, fingerprint included");
      assert.ok(at("build/e2e/4444/out/e2e-4444"), "a test binary the current build made stays");
      assert.ok(!at("build/cli/5555"), "a binary no longer linked from debug/ goes");
      assert.ok(at("build/cli/6666/out/wado"), "the binary debug/ links stays");
    },
  );
});

test("a unit last read over two days before the newest read goes", () => {
  collect(
    {
      // The target directory itself has lain untouched for ten days.
      "build/num/last/fingerprint/lib-num": { hoursOld: 900, hoursUnread: 240 },
      "build/num/used/fingerprint/lib-num": { hoursOld: 900, hoursUnread: 240 + 47 },
      "build/num/unread/fingerprint/lib-num": { hoursOld: 900, hoursUnread: 240 + 49 },
      // Cargo judges a unit by its hash alone: a tool may have read the rest.
      "build/num/unread/fingerprint/lib-num.json": { hoursOld: 900, hoursUnread: 0 },
      "build/num/unread/out/libnum.rlib": { hoursOld: 900, hoursUnread: 0 },
    },
    "echo 0",
    (at) => {
      assert.ok(at("build/num/last"), "the last unit read stays");
      assert.ok(at("build/num/used"), "one read within two days of it stays");
      assert.ok(!at("build/num/unread"), "one unread for longer goes whole");
    },
  );
});

test("where the mount records no reads, an old unit is not taken for an unread one", () => {
  collect(
    {
      "build/num/new/fingerprint/lib-num": {},
      "build/num/old/fingerprint/lib-num": { hoursOld: 900 },
    },
    "echo 0",
    (at) => assert.ok(at("build/num/old")),
    { findmnt: "echo rw,noatime" },
  );
});

for (const [kind, files] of Object.entries({
  "an unread unit": {
    "build/num/used/fingerprint/lib-num": {},
    "build/num/gone/fingerprint/run-build-script-build-script-build": { hoursOld: 49 },
    "build/num/gone/out/bindings.rs": { hoursOld: 49 },
  },
  "a stale executable": {
    "build/num/gone/fingerprint/test-lib-num": { hoursOld: 2 },
    "build/num/gone/out/num": { executable: true, hoursOld: 2 },
  },
})) {
  test(`stopped while deleting ${kind}, the hook leaves no fingerprint without its output`, () => {
    const check = (at: (path: string) => boolean) =>
      assert.ok(at("build/num/gone/out") || !at("build/num/gone/fingerprint"));
    // The first deletion gets through out/ where it holds one, and no further.
    const rm = [
      "for path; do :; done",
      '[ ! -d "$path/out" ] || path="$path/out"',
      '/bin/rm -rf "$path"',
      "kill $PPID",
    ];
    collect(files, "echo 0", check, { rm: rm.join("\n") });
  });
}

test("an unread unit goes before incremental state", () => {
  collect(
    {
      "incremental/wado-abc/s-1/dep-graph.bin": {},
      "build/num/used/fingerprint/lib-num": {},
      "build/num/unread/fingerprint/lib-num": { hoursOld: 49 },
    },
    // The disk is full for as long as the unread unit is there.
    "if [ -e debug/build/num/unread ]; then echo 0; else echo 99999999999999; fi",
    (at) => {
      assert.ok(!at("build/num/unread"), "the unit goes");
      assert.ok(at("incremental/wado-abc"), "which frees enough, so incremental state stays");
    },
  );
});
