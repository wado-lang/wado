// Prism.js highlighting the same page as the Gale arm. Its `markup` grammar
// inlines CSS and JavaScript for `<style>`, `<script>`, `style="..."` and
// `on*="..."`.
//
// How to run:
//   node highlighters.js
// (Run `npm install` here first.)

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

import Prism from "prismjs";
import "prismjs/components/prism-css.js";
import "prismjs/components/prism-javascript.js";

import harness from "../../benchmark/harness.cjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const html = readFileSync(join(__dirname, "input.html"), "utf-8");
const size = Buffer.byteLength(html);

// `injected` is a fragment of the output that only an embedded language's
// highlighting produces, so an arm that left the regions as text fails.
function bench(label, injected, run) {
  const out = harness.bench("gale-highlight-html", "", size, "B", run, label);
  for (const fragment of injected) {
    if (!out.includes(fragment)) {
      throw new Error(`${label}: output lacks ${fragment}`);
    }
  }
}

// ---------- Prism.js ----------
bench(
  "Prism.js",
  ['<span class="token keyword">class</span>', '<span class="token property">margin</span>'],
  () => Prism.highlight(html, Prism.languages.markup, "markup"),
);
