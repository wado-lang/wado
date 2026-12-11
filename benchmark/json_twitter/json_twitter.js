// Node.js JSON.parse benchmark for twitter.json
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
const jsonBytes = fs.readFileSync(path.join(__dirname, "twitter.json"));
const size = jsonBytes.length;
const decoder = new TextDecoder();
const obj = JSON.parse(fs.readFileSync(path.join(__dirname, "twitter.json"), "utf-8"));

console.log(`json-twitter: ${size} bytes`);

// Encoded, because `String.length` counts UTF-16 units and the other two rows
// produce UTF-8 bytes.
const encoder = new TextEncoder();
bench("json-twitter", "ser", size, "B", () => encoder.encode(JSON.stringify(obj)).length);

const count = bench("json-twitter", "de", size, "B", () => {
  const resp = JSON.parse(decoder.decode(jsonBytes));
  return resp.statuses.length;
});

if (count !== 100) throw new Error("assertion failed");
console.log(`Round-tripped ${count} statuses per iteration`);
