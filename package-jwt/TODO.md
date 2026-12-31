# jwt TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **`HS256` is the only algorithm.** A token signed `HS384`, `HS512`, `RS256` or
  `ES256` is verified only by a key type the caller writes. An identity
  provider's ID token is one: it is signed with `RS256` or `ES256`.
- **No header is read before the signature holds**, so a `kid` cannot select the
  key.
- **A set of keys of several algorithms** is a `match` the caller writes, since
  Wado has no dynamic dispatch.
- **`RegisteredClaims` has no `aud`**, which is a string or an array of strings.
- **No JWE** (encrypted tokens, RFC 7516).
