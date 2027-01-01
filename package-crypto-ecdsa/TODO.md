# crypto-ecdsa TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **The package is to be removed**, when [`README.md`](./README.md) says. That
  waits for Bluesky's OAuth to accept ML-DSA
  ([bluesky-social/atproto#6151](https://github.com/bluesky-social/atproto/pull/6151)).
  No other curve is added, since each is deprecated or about to be.
- **No encoding but raw bytes.** A key in PEM, PKCS #8, SPKI or a compressed SEC 1
  point, and a signature in DER, are decoded by the caller.
- **A signature takes milliseconds.** The multiplication of the base point is most
  of it.
