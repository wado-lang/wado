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
- **`verify` checks no `typ`**, so a token of another kind signed by the same key
  passes (RFC 8725 §3.11).
- **`verify` says nothing of `aud`.** A token meant for another audience passes
  unless the claims type has an `aud` and the caller checks it, and RFC 7519
  §4.1.3 has such a token rejected.
- **A claim cannot be left out where it is absent.** An `Option` claim that is
  `null` is written as a null, which `sign` refuses for `exp`, `nbf` and `iat`.
- **No JWE** (encrypted tokens, RFC 7516).
