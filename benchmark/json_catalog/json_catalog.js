// Node.js JSON.parse benchmark for citm_catalog.json
// Comparison baseline for Wado's core:json deserialization.
//
// Reports deserialization throughput (MB/s). The iteration count
// auto-calibrates so the timed loop runs for about a second.
//
// JSON data source: https://github.com/miloyip/nativejson-benchmark
// License: MIT

const fs = require("fs");
const path = require("path");
const { bench } = require("../harness.cjs");

// Raw bytes so the deserialize row starts where the Rust and Wado rows do.
// The object under Ser is parsed from a plainly-read string: decoding through
// TextDecoder instead leaves V8 a representation that halves stringify.
const jsonBytes = fs.readFileSync(path.join(__dirname, "citm_catalog.json"));
const size = jsonBytes.length;
const decoder = new TextDecoder();
const catalogObj = JSON.parse(fs.readFileSync(path.join(__dirname, "citm_catalog.json"), "utf-8"));

console.log(`json-catalog: ${size} bytes`);

// Encoded, because `String.length` counts UTF-16 units and the other two rows
// produce UTF-8 bytes.
const encoder = new TextEncoder();
bench("json-catalog", "ser", size, "B", () => encoder.encode(JSON.stringify(catalogObj)).length);

const counts = bench("json-catalog", "de", size, "B", () => {
  const catalog = JSON.parse(decoder.decode(jsonBytes));
  return [Object.keys(catalog.events).length, catalog.performances.length];
});

if (counts[0] !== 184) throw new Error("assertion failed");
if (counts[1] !== 243) throw new Error("assertion failed");
console.log(`Round-tripped ${counts[0]} events, ${counts[1]} performances per iteration`);
