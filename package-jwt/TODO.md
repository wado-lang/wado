# jwt TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **`HS256` and `ES256` are the only algorithms.** A token signed any other way
  is verified only by a key type the caller writes. Many an identity provider's
  ID token is one: it is signed with `RS256`.
- **A JWK's `kid`, `use` and `alg` are neither read nor written**, so a key set
  that publishes them is written by the caller.
- **No header is read before the signature holds**, so a `kid` cannot select the
  key.
- **A set of keys of several algorithms** is a `match` the caller writes, since
  Wado has no dynamic dispatch.
- **`verify` checks no `typ`**, so a token of another kind signed by the same key
  passes (RFC 8725 §3.11).
- **`aud` has no type of its own.** It is a string or an array of strings, and the
  caller reads both.
- **No JWE** (encrypted tokens, RFC 7516).
