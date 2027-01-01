# jwt TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **`HS256` and `ES256` are the only algorithms.** A token signed any other way
  is verified only by a key type the caller writes. Many an identity provider's
  ID token is one: it is signed with `RS256`.
- **No JWK is read or written** (RFC 7517). A caller decodes `x`, `y` and `d`.
- **`sign` writes `alg` and `typ` alone.** A DPoP proof needs a `typ` and a `jwk`
  of its own (RFC 9449 §4.2), and a `private_key_jwt` client assertion a `kid`.
- **No header is read before the signature holds**, so a `kid` cannot select the
  key.
- **A set of keys of several algorithms** is a `match` the caller writes, since
  Wado has no dynamic dispatch.
- **`RegisteredClaims` has no `aud`**, which is a string or an array of strings.
- **No JWE** (encrypted tokens, RFC 7516).
