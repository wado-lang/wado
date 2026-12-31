# Skein

Skein is an MCP server for Bluesky's public data, over stdio, under `wado serve`
or on a Cloudflare Worker. The `wado-package-standard` skill says where each kind
of file goes.

- [`package-mcp`](../package-mcp/README.md) speaks the protocol. What any MCP
  server would need goes there.
- A tool returns the fewest fields a model can act on. A new field is not a
  default one unless the tool is useless without it.
- What a tool's description says of the API's behaviour was seen on the live
  API. The API's own documentation is not enough.
- A tool's type says what it takes and returns. A rule on an argument is a type
  of argument, not a check in the tool.
- A tool, and each parameter the API has, keeps the API's own name, less a
  version. Its description explains what the name leaves unclear.
- A test answers the `Bluesky` effect from a fixture and never reaches the
  network.
