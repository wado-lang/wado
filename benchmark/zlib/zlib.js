// Node.js zlib benchmark for comparison with Wado's core:deflate.
//
// Compresses and decompresses twitter.json (~631KB) using Node's built-in
// zlib (deflate level 6, matching zlib-rs and core:deflate). Reports compression
// and decompression throughput (MB/s of the original data). Each phase
// auto-calibrates its iteration count to run for about a second.

const fs = require("node:fs");
const path = require("node:path");
const zlib = require("node:zlib");
const { bench } = require("../harness.cjs");

const data = fs.readFileSync(path.join(__dirname, "..", "json_twitter", "twitter.json"));
const size = data.length;

console.log(`zlib ${size} bytes`);

const compressed = bench("zlib", "compress", size, "B", () => zlib.deflateSync(data, { level: 6 }));

console.log(`Compressed: ${size} -> ${compressed.length} bytes`);

const decompressed = bench("zlib", "decompress", size, "B", () => zlib.inflateSync(compressed));

if (decompressed.length !== size) throw new Error("decompressed size mismatch");
