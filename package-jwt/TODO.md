# jwt TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **`HS256` and `ES256` are the only algorithms.** A token signed any other way
  is verified only by a key type the caller writes. Many an identity provider's
  ID token is one: it is signed with `RS256`.
- **A symmetric key has no JWK** (`kty` `oct`, RFC 7518 §6.4).
- **No header is read before the signature holds**, so a `kid` cannot select the
  key.
- **A set of keys of several algorithms** is a `match` the caller writes, since
  Wado has no dynamic dispatch.
- **A claim cannot be left out where it is absent.** An `Option` claim that is
  `null` is written as a null, which `sign` refuses for `exp`, `nbf`, `iat` and `aud`.
- **No JWE** (encrypted tokens, RFC 7516).
