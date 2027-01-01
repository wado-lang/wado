# jwt

JSON Web Tokens over the JWS Compact Serialization. The `wado-package-standard`
skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`docs/design.md`](./docs/design.md) — the design, the threat model, and what
  a new algorithm owes.
- [`TODO.md`](./TODO.md) — open work.

The rules come from the specifications in `ref/`, and a rule in the code cites
its section. No other implementation is read. PyJWT may be run as a black box:
each side signs for the other, and a token the two judge apart is settled by the
specification.

- `rfc7515.txt` — JSON Web Signature (JWS).
- `rfc7517.txt` — JSON Web Key (JWK).
- `rfc7518.txt` — JSON Web Algorithms (JWA).
- `rfc7519.txt` — JSON Web Token (JWT).
- `rfc8725.txt` — JSON Web Token Best Current Practices.
- `rfc9449.txt` — OAuth 2.0 Demonstrating Proof of Possession (DPoP), whose proof
  is a JWT.

Each is an unchanged copy from <https://www.rfc-editor.org/>.

`tests/conformance/` tests each of them but RFC 9449, in a file of its own and in
the specification's order. A test quotes the MUSTs it holds, and the file fails
where one is neither quoted nor exempted with a reason. A `#[TODO]` test there is
a gap. What no specification asks for is tested in `tests/` itself.

`tests/wycheproof/` holds two vector files unchanged, under their license, from
<https://github.com/C2SP/wycheproof/tree/main/testvectors_v1>.

## Architecture

- The token layer reads and writes the three segments, and holds the header to
  the key.
- A key type is an algorithm. The token layer reaches one through the JWS traits
  alone, so adding one changes nothing in it.
- The cryptography is not here. A key type calls it from the standard library or
  from another package.
