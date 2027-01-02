# crypto-ascon

Authenticated encryption with Ascon-AEAD128. The `wado-package-standard` skill
says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design and the threat model.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the specification in `ref/`, and a rule in the code cites its
section.

- `sp800-232.txt` — Ascon-Based Lightweight Cryptography Standards for
  Constrained Devices (<https://doi.org/10.6028/NIST.SP.800-232>).

It is `pdftotext -layout` of the published PDF, which garbles some formulas. Read
the PDF where one matters.

No other implementation is read.

`tests/conformance/sp800_232.wado` is the specification's algorithms as printed, on
bit strings. NIST's vectors judge it, and it judges the package. It changes only
with the specification, never to agree with `src/`.

`tests/acvp/ascon_aead128.json` holds cases of NIST's `internalProjection.json`,
each unchanged, from
<https://github.com/usnistgov/ACVP-Server/tree/master/gen-val/json-files/Ascon-AEAD128-SP800-232>.
They are those whose payload and associated data are whole bytes, and those where
the two are at most 8000 bits together.

Nothing branches on a secret or indexes by one. A change that would says why the
value is public.

## Architecture

- The state layer is the permutation, and the blocks that go in and out of it.
- The key is the public surface. It holds the mode: the nonce, the associated
  data, the padding and the tag.
