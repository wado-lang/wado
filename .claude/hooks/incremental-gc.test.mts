// mise run test-hooks
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";

const HOOK = join(import.meta.dirname, "incremental-gc.sh");

// A target directory in cargo's build-dir layout: each unit in
// `debug/build/<package>/<hash>/`, its outputs in `out/` and its fingerprint in
// `fingerprint/`, named for what the unit is.
function layout(root: string, files: Record<string, { executable?: boolean; hoursOld?: number }>) {
  for (const [path, { executable = false, hoursOld = 0 }] of Object.entries(files)) {
    const full = join(root, "debug", path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, "");
    if (executable) {
      chmodSync(full, 0o755);
    }
    const when = Date.now() / 1000 - hoursOld * 3600;
    utimesSync(full, when, when);
  }
}

test("below the floor, the hook spends what a build can make again and nothing it reads", () => {
  const root = mkdtempSync(join(tmpdir(), "incremental-gc-"));
  try {
    layout(root, {
      "incremental/wado-abc/s-1/dep-graph.bin": {},
      "build/num/1111/fingerprint/lib-num": {},
      "build/num/1111/out/libnum-1111.rlib": {},
      "build/num/1111/out/num-1111.0a.rcgu.dwo": {},
      "build/num/2222/fingerprint/run-build-script-build-script-build": {},
      "build/num/2222/out/bindings.tmp.rs": {},
      "build/e2e/3333/fingerprint/test-integration-test-e2e": { hoursOld: 2 },
      "build/e2e/3333/out/e2e-3333": { executable: true, hoursOld: 2 },
      "build/e2e/4444/fingerprint/test-integration-test-e2e": {},
      "build/e2e/4444/out/e2e-4444": { executable: true },
    });
    execFileSync(HOOK, {
      env: {
        ...process.env,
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
    assert.ok(at("build/num/1111/out/libnum-1111.rlib"), "a library stays");
    assert.ok(at("build/num/2222/out/bindings.tmp.rs"), "a build script's output stays");
    assert.ok(!at("build/e2e/3333"), "a stale test unit goes whole, fingerprint included");
    assert.ok(at("build/e2e/4444/out/e2e-4444"), "a test binary the current build made stays");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
