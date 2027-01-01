# crypto-ecdsa TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **P-256 is the only curve.** `ES384` needs P-384 and SHA-384, and `ES256K`
  secp256k1.
- **No encoding but raw bytes.** A key in PEM, PKCS #8, SPKI or a compressed SEC 1
  point, and a signature in DER, are decoded by the caller.
- **A signature takes milliseconds.** One multiplication of the base point costs
  256 doublings, and a larger table of its multiples would avoid most of them.
