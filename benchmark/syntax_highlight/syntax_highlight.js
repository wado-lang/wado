// JavaScript syntax highlighter benchmarks for SQL.
// Comparison baselines for the Gale-generated SQLite highlighter.
//
// Highlighters:
//   - Prism.js          (regex-based, the speed reference)
//   - Lezer             (pure-JS LR parser; @codemirror/lang-sql + @lezer/highlight)
//   - tree-sitter (JS)  (web-tree-sitter, the official WASM-via-JS binding,
//                        using the same SQL grammar as the Rust native row)
//
// How to run:
//   node syntax_highlight.js
// (Run `npm install` here first.)

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

import Prism from "prismjs";
import "prismjs/components/prism-sql.js";

import { sql as sqlLang, SQLite } from "@codemirror/lang-sql";
import { classHighlighter, highlightTree } from "@lezer/highlight";

import { Language, Parser, Query } from "web-tree-sitter";

const __dirname = dirname(fileURLToPath(import.meta.url));
const SQL_PATH = join(__dirname, "..", "sqlite_parse", "queries.sql");
const sql = readFileSync(SQL_PATH, "utf-8");

import harness from "../harness.cjs";

function bench(label, run) {
  const html = harness.bench("syntax-highlight", "", sql.length, "B", run, label);
  if (html.length === 0) {
    throw new Error(`${label}: produced empty output`);
  }
}

const ESC = { "<": "&lt;", ">": "&gt;", "&": "&amp;", '"': "&quot;", "'": "&#x27;" };
function escapeHtml(s) {
  return s.replace(/[<>&"']/g, (c) => ESC[c]);
}

// ---------- Prism.js ----------
bench("Prism.js", () => Prism.highlight(sql, Prism.languages.sql, "sql"));

// ---------- Lezer (@codemirror/lang-sql + @lezer/highlight) ----------
{
  const parser = sqlLang({ dialect: SQLite }).language.parser;
  bench("Lezer (CodeMirror)", () => {
    const tree = parser.parse(sql);
    let html = "";
    let from = 0;
    highlightTree(tree, classHighlighter, (start, end, classes) => {
      if (start > from) html += escapeHtml(sql.slice(from, start));
      html += `<span class="${classes}">${escapeHtml(sql.slice(start, end))}</span>`;
      from = end;
    });
    if (from < sql.length) html += escapeHtml(sql.slice(from));
    return html;
  });
}

// ---------- tree-sitter (web-tree-sitter, JS WASM binding) ----------
{
  await Parser.init();
  const wasmBytes = readFileSync(join(__dirname, "tree-sitter-sql.wasm"));
  const lang = await Language.load(wasmBytes);
  const scm = readFileSync(
    join(__dirname, "tree-sitter-sql-highlights.scm"),
    "utf-8",
  );
  const query = new Query(lang, scm);
  const tsParser = new Parser();
  tsParser.setLanguage(lang);

  bench("tree-sitter (web-tree-sitter)", () => {
    const tree = tsParser.parse(sql);
    const captures = query.captures(tree.rootNode);
    let html = "";
    let from = 0;
    for (const cap of captures) {
      const start = cap.node.startIndex;
      const end = cap.node.endIndex;
      if (start < from) continue; // skip overlapping captures (simple resolver)
      if (start > from) html += escapeHtml(sql.slice(from, start));
      const cls = cap.name.replace(/\./g, " ");
      html += `<span class="${cls}">${escapeHtml(sql.slice(start, end))}</span>`;
      from = end;
    }
    if (from < sql.length) html += escapeHtml(sql.slice(from));
    tree.delete();
    return html;
  });
}

