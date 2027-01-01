# crypto-ecdsa TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **P-384 is not safe from a quantum computer.** NIST deprecates it after December
  31, 2028, by which Skein signs with ML-DSA. Bluesky's OAuth does not take that
  yet
  ([bluesky-social/atproto#6151](https://github.com/bluesky-social/atproto/pull/6151)).
- **No encoding but raw bytes.** A key in PEM, PKCS #8, SPKI or a compressed SEC 1
  point, and a signature in DER, are decoded by the caller.
- **A signature takes milliseconds.** The multiplication of the base point is most
  of it.
