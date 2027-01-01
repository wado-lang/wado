# crypto-ecdsa

ECDSA over P-256 with SHA-256. The `wado-package-standard` skill says where each
kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design and the threat model.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the text of FIPS 186-5, SP 800-186, RFC 6979, RFC 7518 and
SEC 1. The algorithms come from the _Handbook of Applied Cryptography_, chapter
14, and from Renes, Costello and Batina, "Complete addition formulas for prime
order elliptic curves". A rule in the code cites its section. No other
implementation is read. OpenSSL may be run as a black box: a random key signs on
each side, and the other verifies.

`tests/wycheproof/` holds a vector file unchanged, under its license, from
<https://github.com/C2SP/wycheproof/tree/main/testvectors_v1>.

Nothing branches on a secret or indexes by one. A change that would says why the
value is public.

## Architecture

- The modular layer does arithmetic modulo a 256-bit prime. A type parameter
  names the prime, so a coordinate and a scalar do not mix.
- The curve layer adds and multiplies points.
- The keys are the public surface. They hold the signature scheme, the nonce and
  every check on bytes from outside.
