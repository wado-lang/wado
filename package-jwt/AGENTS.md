# jwt

JSON Web Tokens over the JWS Compact Serialization. The `wado-package-standard`
skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design, the threat model, and what
  a new algorithm owes.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the text of RFC 7515, 7518 and 7519, and a rule in the code
cites its section. No other implementation is read.

## Architecture

- The token layer reads and writes the three segments, and holds the header to
  the key.
- A key type is an algorithm. The token layer reaches one through the JWS traits
  alone, so adding one changes nothing in it.
- The cryptography is not here. A key type calls it from the standard library or
  from another package.
