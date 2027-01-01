// mise run test-hooks
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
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

type Entry = { content?: string; executable?: boolean; hoursOld?: number; linkedFrom?: string };

// A target directory in cargo's build-dir layout: each unit in
// `debug/build/<package>/<hash>/`, its outputs in `out/` and its fingerprint in
// `fingerprint/`, named for what the unit is.
function layout(root: string, files: Record<string, Entry>) {
  for (const [path, entry] of Object.entries(files)) {
    const { content = "", executable = false, hoursOld = 0, linkedFrom } = entry;
    const full = join(root, "debug", path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, content);
    if (executable) {
      chmodSync(full, 0o755);
    }
    const when = Date.now() / 1000 - hoursOld * 3600;
    utimesSync(full, when, when);
    if (linkedFrom !== undefined) {
      const link = join(root, "debug", linkedFrom);
      mkdirSync(dirname(link), { recursive: true });
      linkSync(full, link);
    }
  }
}

// The fingerprint cargo writes for a unit, its fields in cargo's order.
function fingerprint({ rustc = 2, features = "[]", dep = 1 } = {}) {
  return JSON.stringify({
    rustc,
    features,
    target: 3,
    profile: 4,
    path: 5,
    deps: [[dep, "serde", false, dep]],
    local: [{ CheckDepInfo: { dep_info: `dep-${dep}`, fingerprint: "mtime" } }],
    rustflags: [],
    config: 6,
    compile_kind: 0,
  });
}

type Host = { cargoRuns?: boolean; df?: (root: string) => string };

// Runs the hook over `files` with no byte free, or with what the script `df`
// returns prints, and hands `check` the paths that are left.
function collect(
  files: Record<string, Entry>,
  { cargoRuns = false, df = () => "echo 0" }: Host,
  check: (at: (path: string) => boolean) => void,
) {
  const root = mkdtempSync(join(tmpdir(), "incremental-gc-"));
  const bin = mkdtempSync(join(tmpdir(), "incremental-gc-bin-"));
  const command = (name: string, script: string) =>
    writeFileSync(join(bin, name), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  // A test cannot rule out a cargo running on the machine.
  command("pgrep", `exit ${cargoRuns ? 0 : 1}`);
  command("df", df(root));
  try {
    layout(root, files);
    const { WADO_BIN_MIN_AGE_MIN: _, ...env } = process.env;
    execFileSync(HOOK, {
      env: { ...env, PATH: `${bin}:${process.env.PATH}`, CARGO_TARGET_DIR: root },
      stdio: ["ignore", "ignore", "pipe"],
    });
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
    {},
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

const unit = (path: string, name: string, hoursOld: number, print = {}): Record<string, Entry> => ({
  [`build/${path}/fingerprint/${name}.json`]: { content: fingerprint(print), hoursOld },
});

test("a unit no build can use again goes, and its current counterpart stays", () => {
  collect(
    {
      ...unit("num/old", "lib-num", 9, { rustc: 1 }),
      ...unit("num/new", "lib-num", 8),
      // A dependency's two units may both serve one build.
      ...unit("num/twin", "lib-num", 7, { dep: 2 }),
      ...unit("wado-lsp/old", "lib-wado_lsp", 6),
      ...unit("wado-lsp/features", "lib-wado_lsp", 5, { features: '["dist"]' }),
      ...unit("wado-lsp/test", "test-lib-wado_lsp", 0),
      ...unit("wado-lsp/new", "lib-wado_lsp", 1, { dep: 2 }),
      ...unit("wado-lsp/run-a", "run-build-script-build-script-build", 2),
      ...unit("wado-lsp/run-b", "run-build-script-build-script-build", 1),
      // Cargo writes 0 where no rustc had a part in the unit.
      ...unit("num/norustc", "run-build-script-build-script-build", 9, { rustc: 0 }),
    },
    {},
    (at) => {
      assert.ok(!at("build/num/old"), "a unit another rustc made goes");
      assert.ok(at("build/num/new"), "a dependency's unit stays");
      assert.ok(at("build/num/twin"), "so does its other one");
      assert.ok(!at("build/wado-lsp/old"), "a workspace unit made again since goes");
      assert.ok(at("build/wado-lsp/features"), "one of other features stays");
      assert.ok(at("build/wado-lsp/test"), "one of another kind stays");
      assert.ok(at("build/wado-lsp/new"), "the newest stays");
      assert.ok(at("build/wado-lsp/run-a"), "a build script's run stays");
      assert.ok(at("build/num/norustc"), "a unit of no rustc stays");
    },
  );
});

test("a unit no build can use again goes before incremental state", () => {
  const files = {
    "incremental/wado-abc/s-1/dep-graph.bin": {},
    ...unit("num/old", "lib-num", 9, { rustc: 1 }),
    ...unit("num/new", "lib-num", 1),
  };
  // The disk is full for as long as the old unit is there.
  const df = (root: string) =>
    `if [ -e '${root}/debug/build/num/old' ]; then echo 0; else echo 99999999999999; fi`;
  collect(files, { df }, (at) => {
    assert.ok(!at("build/num/old"), "the unit goes");
    assert.ok(at("incremental/wado-abc"), "which frees enough, so incremental state stays");
  });
});

test("an executable stays while a cargo that may be about to spawn it runs", () => {
  const files = {
    ...unit("wado-cli/old", "test-lib-wado_cli", 9, { rustc: 1 }),
    ...unit("wado-cli/lib", "lib-wado_cli", 9, { rustc: 1 }),
    ...unit("wado-cli/new", "test-lib-wado_cli", 1),
  };
  collect(files, { cargoRuns: true }, (at) => {
    assert.ok(at("build/wado-cli/old"), "the test executable stays");
    assert.ok(!at("build/wado-cli/lib"), "the library goes");
  });
});
