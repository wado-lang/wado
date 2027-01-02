# crypto-ascon TODO

Open work, each entry a gap. [`docs/design.md`](./docs/design.md) holds the
design.

- **No nonce of the caller's own.** A protocol that fixes how its nonces are made
  cannot be sealed for. One can be opened, with the nonce put in front.
- **A message is whole in memory.** Nothing seals or opens a stream.
- **Ascon-AEAD128 alone.** SP 800-232's hash and its two XOFs are not here.
