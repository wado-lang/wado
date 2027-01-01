# jwt TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **No current public-key algorithm.** `ES256` is deprecated, and ML-DSA
  (RFC 9964) is missing. `ES256` is removed with `wado-lang:crypto-ecdsa`.
- **Other algorithms need a key type the caller writes.** Many an identity
  provider's ID token is signed with `RS256`.
- **A symmetric key has no JWK** (`kty` `oct`, RFC 7518 §6.4).
- **No header is read before the signature holds**, so a `kid` cannot select the
  key.
- **A set of keys of several algorithms** is a `match` the caller writes, since
  Wado has no dynamic dispatch.
- **A claim cannot be left out where it is absent.** An `Option` claim that is
  `null` is written as a null, which `sign` refuses for `exp`, `nbf`, `iat` and `aud`.
- **No JWE** (encrypted tokens, RFC 7516).
