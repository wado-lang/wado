# crypto-ecdsa

ECDSA over P-384 with SHA-384. The `wado-package-standard` skill says where each
kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design and the threat model.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the specifications in `ref/`, and a rule in the code cites
its section.

- `fips186-5.txt` — Digital Signature Standard, which defines ECDSA
  (<https://doi.org/10.6028/NIST.FIPS.186-5>).
- `sp800-186.txt` — Elliptic Curve Domain Parameters, which defines P-384
  (<https://doi.org/10.6028/NIST.SP.800-186>).
- `rfc6979.txt` — Deterministic Usage of DSA and ECDSA, an unchanged copy from
  <https://www.rfc-editor.org/rfc/rfc6979.txt>.

The two NIST documents are `pdftotext -layout` of the published PDFs, which
garbles some formulas. Read the PDF where one matters.

The signature's 96 bytes are RFC 7518 §3.4's, in
[`package-jwt/ref/`](../package-jwt/ref/rfc7518.txt). Two algorithms come from
publications whose terms allow no copy here:

- Montgomery multiplication: Algorithm 14.36 of the _Handbook of Applied
  Cryptography_ (<https://cacr.uwaterloo.ca/hac/about/chap14.pdf>).
- Point addition and doubling: Algorithms 4 and 6 of Renes, Costello and Batina,
  "Complete addition formulas for prime order elliptic curves"
  (<https://eprint.iacr.org/2015/1060>).

No other implementation is read. OpenSSL may be run as a black box: a random key
signs on each side, and the other verifies.

`tests/wycheproof/` holds a vector file unchanged, under its license, from
<https://github.com/C2SP/wycheproof/tree/main/testvectors_v1>.

Nothing branches on a secret or indexes by one. A change that would says why the
value is public.

## Architecture

- The modular layer does arithmetic modulo a 384-bit prime. A type parameter
  names the prime, so a coordinate and a scalar do not mix.
- The curve layer adds and multiplies points.
- The keys are the public surface. They hold the signature scheme, the nonce and
  every check on bytes from outside.
