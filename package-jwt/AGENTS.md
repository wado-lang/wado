# jwt

JSON Web Tokens over the JWS Compact Serialization. The `wado-package-standard`
skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design, the threat model, and what
  a new algorithm owes.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the specifications in `ref/`, and a rule in the code cites
its section. No other implementation is read.

- `rfc7515.txt` — JSON Web Signature (JWS).
- `rfc7517.txt` — JSON Web Key (JWK).
- `rfc7518.txt` — JSON Web Algorithms (JWA).
- `rfc7519.txt` — JSON Web Token (JWT).
- `rfc8725.txt` — JSON Web Token Best Current Practices.
- `rfc9449.txt` — OAuth 2.0 Demonstrating Proof of Possession (DPoP), whose proof
  is a JWT.

Each is an unchanged copy from <https://www.rfc-editor.org/>.

## Architecture

- The token layer reads and writes the three segments, and holds the header to
  the key.
- A key type is an algorithm. The token layer reaches one through the JWS traits
  alone, so adding one changes nothing in it.
- The cryptography is not here. A key type calls it from the standard library or
  from another package.
