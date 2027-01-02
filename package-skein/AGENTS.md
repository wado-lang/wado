# Skein

Skein is an MCP server that reads Bluesky: over stdio what is public, and on a
Cloudflare Worker what the account that signed in can see. The
`wado-package-standard` skill says where each kind of file goes.

- [`TODO.md`](./TODO.md) — open work.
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
- A test answers the `Bluesky` effect, or `Web`, from a fixture and never reaches
  the network.
- Skein asks an account for the queries its tools make and no more. A scope that
  could write is never asked for.

Signing in follows the [OAuth profile of
atproto](https://atproto.com/specs/oauth), `package-jwt/ref/rfc9449.txt` (DPoP),
and two documents in `ref/`, unchanged copies from <https://www.rfc-editor.org/>:

- `rfc7523.txt` — a client that authenticates by a signed JWT.
- `rfc9126.txt` — pushed authorization requests.

No atproto implementation is read. Bluesky's servers may be asked as a black box.

## Architecture

- The tools run queries through the effect `Bluesky`. One handler asks the public
  API, and the other asks the server of the account that signed in.
- Signing in has three parts: who an account is and which server answers for it,
  Skein as an OAuth client of that server, and the two joined as `package-mcp`'s
  `SignIn`.
