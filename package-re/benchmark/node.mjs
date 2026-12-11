// Node's `RegExp` over the cases `re.wado` runs: the same patterns, read with
// the `u` flag as Re reads them, on the same text.
//
// How to run:
//   node node.mjs

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const __dirname = dirname(fileURLToPath(import.meta.url));
const INPUT = readFileSync(join(__dirname, "input.txt"), "utf-8");

// Backtracking doubles with each `x`, so this length is what keeps one
// iteration of Node's inside the time budget. Re's cost grows with the length.
const PATHOLOGICAL = "x".repeat(24);

import harness from "../../benchmark/harness.cjs";

function countMatches(regex, text) {
  regex.lastIndex = 0;
  let n = 0;
  while (regex.exec(text) !== null) n++;
  return n;
}

// What `literal` counts, by `indexOf` and no regular expression.
function countFinds(text, needle) {
  let n = 0;
  for (let at = text.indexOf(needle); at !== -1; at = text.indexOf(needle, at + needle.length)) n++;
  return n;
}

// The sum of every timestamp's hour, which `group` holds, so that each match's
// groups are read.
function sumHours(regex, text, group) {
  regex.lastIndex = 0;
  let sum = 0;
  for (let m; (m = regex.exec(text)) !== null; ) sum += Number(m[group]);
  return sum;
}

function bench(phase, text, expected, run) {
  const got = harness.bench("re", phase, Buffer.byteLength(text), "B", run);
  if (got !== expected) {
    throw new Error(`${phase}: expected ${expected}, got ${got}`);
  }
}

const literal = /Sherlock Holmes/gu;
const literalIgnoreCase = /(?i:sherlock holmes)/gu;
const email = /[\w.+-]+@[\w-]+(?:\.[\w-]+)+/gu;
const uri = /[a-z][a-z0-9+.-]*:\/\/[^\s\/?#]+[^\s?#]*(?:\?[^\s#]*)?(?:#\S*)?/gu;
const timestamp = /(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})Z/gu;
const pathological = /(?:x+x+)+y/u;
const lookahead = /\w+(?=@\w)/gu;
const lookbehind = /(?<=:\/\/)[^\s\/?#]+/gu;
const negatedLookaround = /(?<!\d)\d{2}(?!\d)/gu;
const lookbehindCaptures = /(?<=T(\d{2}):\d{2}:\d{2}Z )[A-Z]+/gu;

console.log(`re (Node.js RegExp): ${Buffer.byteLength(INPUT)} bytes`);
bench("literal", INPUT, 223, () => countMatches(literal, INPUT));
bench("literal-find", INPUT, 223, () => countFinds(INPUT, "Sherlock Holmes"));
bench("literal-ignore-case", INPUT, 452, () => countMatches(literalIgnoreCase, INPUT));
bench("email", INPUT, 176, () => countMatches(email, INPUT));
bench("uri", INPUT, 176, () => countMatches(uri, INPUT));
bench("timestamp-captures", INPUT, 1904, () => sumHours(timestamp, INPUT, 4));
bench("lookahead", INPUT, 176, () => countMatches(lookahead, INPUT));
bench("lookbehind", INPUT, 176, () => countMatches(lookbehind, INPUT));
bench("negated-lookaround", INPUT, 980, () => countMatches(negatedLookaround, INPUT));
bench("lookbehind-captures", INPUT, 1904, () => sumHours(lookbehindCaptures, INPUT, 1));
bench("pathological", PATHOLOGICAL, 0, () => (pathological.test(PATHOLOGICAL) ? 1 : 0));
