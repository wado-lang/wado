// mise run test-hooks
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { createZstdCompress, constants, zstdCompressSync } from "node:zlib";

const HOOK = join(import.meta.dirname, "cargo-cache-restore.mts");
const CRATE = join("registry", "cache", "a.crate");
const CONTENT = "what a.crate holds";

// Stands in for GCS: the registry object is the file $FAKE_REGISTRY names, and
// the bucket holds no other object. The last 4 bytes, a zstd frame's checksum,
// arrive late: by then tar has read the end of the archive.
const FAKE_FETCH = `
import { readFileSync } from "node:fs";
import { setTimeout } from "node:timers/promises";
async function* lateChecksum(bytes) {
  yield bytes.subarray(0, -4);
  await setTimeout(200);
  yield bytes.subarray(-4);
}
globalThis.fetch = async (url) => {
  if (url === "https://token.invalid/") return Response.json({ access_token: "t" });
  if (decodeURIComponent(url).includes("cargo/registry/linux-x86_64.tar.zst"))
    return new Response(
      ReadableStream.from(lateChecksum(readFileSync(process.env.FAKE_REGISTRY))),
    );
  return new Response("", { status: 404 });
};`;

function tarOfRegistry(root: string): Buffer {
  const source = join(root, "source");
  mkdirSync(join(source, "registry", "cache"), { recursive: true });
  writeFileSync(join(source, CRATE), CONTENT);
  return execFileSync("tar", ["-C", source, "-cf", "-", "registry"]);
}

function restore(root: string, registry: Buffer) {
  const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const fake = join(root, "fetch.mjs");
  const object = join(root, "object");
  const cargoHome = join(root, "cargo-home");
  writeFileSync(fake, FAKE_FETCH);
  writeFileSync(object, registry);
  const { stderr } = spawnSync(process.execPath, ["--import", fake, HOOK], {
    encoding: "utf8",
    env: {
      PATH: process.env.PATH,
      HOME: root,
      CARGO_HOME: cargoHome,
      CARGO_TARGET_DIR: join(root, "target"),
      FAKE_REGISTRY: object,
      WADO_CACHE_SA_KEY: JSON.stringify({
        client_email: "test",
        private_key: privateKey.export({ type: "pkcs8", format: "pem" }),
        token_uri: "https://token.invalid/",
      }),
    },
  });
  return { stderr, at: (path: string) => existsSync(join(cargoHome, path)) };
}

function inTempDir(body: (root: string) => void | Promise<void>) {
  return async () => {
    const root = mkdtempSync(join(tmpdir(), "cargo-cache-"));
    try {
      await body(root);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  };
}

test(
  "a zstd registry is unpacked and marked restored",
  inTempDir((root) => {
    const params = { [constants.ZSTD_c_checksumFlag]: 1 };
    const { stderr, at } = restore(root, zstdCompressSync(tarOfRegistry(root), { params }));
    assert.ok(at(CRATE), stderr);
    assert.ok(at("registry/.wado-cache-restored"), stderr);
  }),
);

test(
  "a download cut between two files is not marked restored",
  inTempDir(async (root) => {
    // Flushed but never ended, and short of the tar's end-of-archive blocks:
    // tar sees whole files and exits 0, so only the decoder knows.
    const tar = tarOfRegistry(root);
    const end = tar.indexOf(CONTENT) + 512;
    const zstd = createZstdCompress();
    const chunks: Buffer[] = [];
    zstd.on("data", (chunk) => chunks.push(chunk));
    zstd.write(tar.subarray(0, end));
    await new Promise<void>((done) => zstd.flush(constants.ZSTD_e_flush, done));

    const { stderr, at } = restore(root, Buffer.concat(chunks));
    assert.ok(at(CRATE), stderr);
    assert.ok(!at("registry/.wado-cache-restored"), stderr);
  }),
);
