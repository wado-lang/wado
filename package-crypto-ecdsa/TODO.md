# crypto-ecdsa TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **The package is to be removed.** P-384 is not safe from a quantum computer, and
  Bluesky's OAuth is what needs it. Finished when Skein can sign in to Bluesky
  with ML-DSA
  ([bluesky-social/atproto#6151](https://github.com/bluesky-social/atproto/pull/6151)).
- **No `ES256`.** NIST disallows signing with P-256 after December 31, 2027. An
  atproto server must accept `ES256` and need not accept `ES384`
  ([OAuth for AT Protocol](https://atproto.com/specs/oauth)), so a client can use
  this package only with a server whose metadata lists `ES384`, as bsky.social's
  does.
- **No encoding but raw bytes.** A key in PEM, PKCS #8, SPKI or a compressed SEC 1
  point, and a signature in DER, are decoded by the caller.
- **A signature takes milliseconds.** The multiplication of the base point is most
  of it.
