# Skein

Skein is an MCP server for Bluesky's public data, over stdio, under `wado serve`
or on a Cloudflare Worker. The `wado-package-standard` skill says where each kind
of file goes.

- The protocol follows the text of the MCP specification's 2026-07-28 revision,
  not an SDK.
- A tool returns the fewest fields a model can act on. A new field is not a
  default one unless the tool is useless without it.
- What a tool's description says of the API's behaviour was seen on the live
  API. The API's own documentation is not enough.
- One table says what each tool takes and returns. The schema a client sees and
  the check of a call both read it.
- A tool, and each parameter the API has, keeps the API's own name, less a
  version. Its description explains what the name leaves unclear.
- A test answers the `Bluesky` effect from a fixture and never reaches the
  network.
