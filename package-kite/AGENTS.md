# Kite

Kite is an MCP server for the papers on arXiv, over stdio, under `wado serve` or
on a Cloudflare Worker. The `wado-package-standard` skill says where each kind of
file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design and why.
- [`TODO.md`](./TODO.md) — open work.

## Rules

- [`package-mcp`](../package-mcp/README.md) speaks the protocol. What any MCP
  server would need goes there.
- A tool's type says what it takes. A rule on an argument is a type of argument,
  not a check in the tool.
- What a tool's description says of arXiv was seen on the live site. The API's
  manual is not enough.
- A test answers the `ArXiv` effect from a fixture and never reaches the network.
- A paper belongs to its authors. A fixture is written by hand in the form arXiv
  uses, never copied from a paper.
- Keep to arXiv's pace by hand too: 3 seconds between requests to its API, and 15
  between pages.

## Architecture

- `ArXiv` is the two things asked of arXiv, a query of its API and a paper's page.
  The sites behind it keep the pace.
- The feed reader turns the API's Atom into papers.
- The Markdown writer turns the page's article into one text, and records where
  each section is in it.
- The server keeps the last papers read.
