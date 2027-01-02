# html

HTML for Wado: the parsing algorithm of the HTML Standard, which makes of any
text the tree a browser makes. The `wado-package-standard` skill says where each
kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design and why, the bounds on a
  hostile page included.
- [`TODO.md`](./TODO.md) — open work.

## Sources

The rules come from the
[HTML Standard](https://html.spec.whatwg.org/multipage/parsing.html), § 13.2 and
§ 13.4. Read the current text for each change: the Standard has no versions, and
what other parsers do is often an older one. No parser's source is read.

Compliance comes first. The result is always the Standard's tree, scripting
disabled. The few exceptions are in the README, § Pages from Strangers and
§ Conformance.

## Tests

- `tests/tree-construction/` holds the tests of the tree, copied from
  [web-platform-tests](https://github.com/web-platform-tests/wpt) under its
  license. `mise run sync-html-data` copies them again. When the count of one
  changes, its test in `tests/tree_construction_test.wado` says so.
- `mise run suite-html` fetches html5lib's tokenizer tests into `target/` and
  runs them. CI does not, so run it after a change to the tokenizer or to the
  character references.

## Architecture

- The tokenizer reads a tag, a comment or a run of text at a time. What a `<`
  means depends on the tree, so it makes each token only when asked, and the
  builder sets what the text holds from there on.
- The builder has a method for each insertion mode. It keeps the stack of open
  elements and the list of active formatting elements, and links the tree.
- The tree is nodes that refer to each other by index, since the algorithm moves
  nodes it has placed. The public types are views of it.

Input is not trusted. Nothing recurses as deep as a page nests, and what a page
can make grow faster than its own length has a bound: `LIMIT`, or a count of
what was opened again.
