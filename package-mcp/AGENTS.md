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

Signing in follows the specification's
[authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
pages, and the documents those cite, in `ref/`:

- `draft-ietf-oauth-v2-1-13.txt` — OAuth 2.1.
- `draft-ietf-oauth-client-id-metadata-document-00.txt` — a client whose name is
  the URL of its metadata.
- `rfc6750.txt` — bearer tokens, and the challenge for one.
- `rfc7636.txt` — Proof Key for Code Exchange (PKCE).
- `rfc8414.txt` — the metadata of an authorization server.
- `rfc9207.txt` — the issuer in an authorization response.
- `rfc9728.txt` — the metadata of a protected resource.

Each is an unchanged copy from <https://www.rfc-editor.org/> or
<https://www.ietf.org/archive/id/>.

Nothing here knows a particular server. [Skein](../package-skein/README.md) is
one, and the tests have one of their own, so a change is tried against both.

## Architecture

- The protocol takes one JSON-RPC message and answers it. It knows no transport:
  what only HTTP has, its headers, is handed to it.
- The tools are read from the variant by reflection, once to list them and once
  to read a call. Both read the same schema.
- Signing in is a gate ahead of the protocol. It takes one HTTP request as plain
  data and answers with a page, or lets the request through with its session. It
  stores nothing: each step is sealed, and comes back with the next request.
- Each transport turns bytes into messages and answers into bytes. HTTP also
  holds a subscription open.
