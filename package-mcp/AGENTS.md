# mcp

A server framework for the Model Context Protocol: one variant declares the
tools, and stdio or Streamable HTTP serves them. The `wado-package-standard`
skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.

The protocol follows the text of the specification's 2026-07-28 revision. No
other implementation, an SDK included, is read. The tests hold every answer, and
every request that succeeds, to the schema the specification publishes.
`tests/spec/` holds it unchanged, under the specification's license, from
<https://github.com/modelcontextprotocol/modelcontextprotocol/tree/main/schema/2026-07-28>.
A new revision brings its own.

Nothing here knows a particular server. [Skein](../package-skein/README.md) is
one, and the tests have one of their own, so a change is tried against both.

## Architecture

- The protocol takes one JSON-RPC message and answers it. It knows no transport:
  what only HTTP has, its headers, is handed to it.
- The tools are read from the variant by reflection, once to list them and once
  to read a call. Both read the same schema.
- Each transport turns bytes into messages and answers into bytes. HTTP also
  holds a subscription open.
