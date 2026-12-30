# bluesky-mcp

An MCP server for Bluesky's public data, served by `wado serve` or a Cloudflare
Worker.

- The protocol follows the text of the MCP specification's 2026-07-28 revision,
  not an SDK.
- A tool returns the fewest fields a model can act on. A new field is not a
  default one unless the tool is useless without it.
- What a tool's description says of the API's behaviour was seen on the live
  API. The API's own documentation is not enough.
- `tools.wado` is the one place that says what a tool takes and returns. The
  schema a client sees and the check of a call both read it.
- A test answers the `Bluesky` effect from a fixture and never reaches the
  network.
