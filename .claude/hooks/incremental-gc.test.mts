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

type Entry = { executable?: boolean; hoursOld?: number; linkedFrom?: string };

// A target directory in cargo's build-dir layout: each unit in
// `debug/build/<package>/<hash>/`, its outputs in `out/` and its fingerprint in
// `fingerprint/`, named for what the unit is.
function layout(root: string, files: Record<string, Entry>) {
  for (const [path, { executable = false, hoursOld = 0, linkedFrom }] of Object.entries(files)) {
    const full = join(root, "debug", path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, "");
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

test("below the floor, the hook spends what a build can make again and nothing it reads", () => {
  const root = mkdtempSync(join(tmpdir(), "incremental-gc-"));
  // The hook holds back while any cargo runs, which a test cannot rule out.
  const bin = mkdtempSync(join(tmpdir(), "incremental-gc-bin-"));
  writeFileSync(join(bin, "pgrep"), "#!/bin/sh\nexit 1\n", { mode: 0o755 });
  try {
    layout(root, {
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
    });
    const { WADO_BIN_MIN_AGE_MIN: _, ...env } = process.env;
    execFileSync(HOOK, {
      env: {
        ...env,
        PATH: `${bin}:${process.env.PATH}`,
        CARGO_TARGET_DIR: root,
        // Every byte free is below this floor, so the hook spends all it may.
        WADO_DISK_FLOOR_GB: String(1 << 30),
        WADO_DISK_MARGIN_GB: "0",
      },
      stdio: ["ignore", "ignore", "pipe"],
    });
    const at = (path: string) => existsSync(join(root, "debug", path));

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
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(bin, { recursive: true, force: true });
  }
});
