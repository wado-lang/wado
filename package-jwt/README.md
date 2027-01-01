# jwt — JSON Web Tokens

Signs and verifies JSON Web Tokens (RFC 7519) in the JWS Compact Serialization
(RFC 7515).

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Expect, Hs256Key, JwtError, sign, verify } from "wado-lang:jwt";

/// The claims this program issues.
struct Session {
    sub: String,
    exp: i64,
    admin: bool = false,
}

fn issue(session: &Session, key: &Hs256Key) -> String {
    return sign(&session, &key);
}

/// The session `token` carries, unless it is forged, malformed or expired.
fn admit(token: String, now: i64, key: &Hs256Key) -> Result<Session, JwtError> {
    return verify(token, &key, now, Expect { leeway: 30 });
}
```

`verify` returns the claims as the type you ask for, `verify::<Session>(…)` where
nothing else says which. It checks the signature, the header, and `exp` and `nbf`
where the token has them, against the time you pass in seconds since the Unix
epoch. The last argument says what else the token must be:

| Field    | Default | A token is refused when                                             |
| -------- | ------- | ------------------------------------------------------------------- |
| `aud`    | `null`  | its `aud` does not name this reader, or it has one and this has not |
| `typ`    | `"JWT"` | its `typ` is another. One without a `typ` is a `JWT`                |
| `leeway` | `0`     | it is out of date by more than this many seconds                    |

What other claims mean, `iss` among them, is yours to check.

## Algorithms

The key decides the algorithm, never the token.

| `alg`   | Signs            | Verifies        |
| ------- | ---------------- | --------------- |
| `HS256` | `Hs256Key`       | `Hs256Key`      |
| `ES384` | `P384PrivateKey` | `P384PublicKey` |

An `HS256` secret is at least 32 bytes. The `ES384` keys come from
[`wado-lang:crypto-ecdsa`](../package-crypto-ecdsa/README.md).

Another algorithm is a key type of your own. It implements `JwsAlgorithm`, which
names the `alg`, and `JwsVerifier`, `JwsSigner` or both. `sign` and `verify` take
it as they take `Hs256Key`.

## Headers and JSON Web Keys

`sign` takes a `Header` where a token needs more than its `alg`: a `typ`, a `kid`
or a `jwk`.

<!-- {"source": "./tests/readme_proof_test.wado"} -->

```wado
use { Expect, Header, Jwk, JwtError, sign, verify } from "wado-lang:jwt";
use { P384PrivateKey, P384PublicKey } from "wado-lang:crypto-ecdsa";

/// A DPoP proof, which carries the public key that verifies it (RFC 9449 §4.2).
struct Proof {
    jti: String,
    htm: String,
    htu: String,
    iat: i64,
}

fn prove(proof: &Proof, key: &P384PrivateKey) -> String {
    return sign(&proof, &key, Header { typ: "dpop+jwt", jwk: Some(Jwk::from(key.public_key())) });
}

/// The proof `token` is, unless it is another kind of token.
fn accept(token: String, now: i64, key: &P384PublicKey) -> Result<Proof, JwtError> {
    return verify(token, &key, now, Expect { typ: "dpop+jwt" });
}
```

`Jwk` is a public key as a JSON Web Key and `PrivateJwk` a private one. Each is
serialized with `core:json`, comes from a key through `from`, and becomes one
through `P384PublicKey::try_from` or `P384PrivateKey::try_from`.

## Why You Can Trust the Result

[`tests/conformance/`](./tests/conformance/) holds the package to RFC 7515,
7517, 7518, 7519 and 8725, one file for each. A test quotes the sentence of the RFC it checks, so you can read
the two together. The file fails when a MUST, SHALL or REQUIRED of its RFC is
neither quoted by a test nor listed with the reason it has none. So a
requirement cannot be missed silently.

[`docs/design.md`](./docs/design.md) says what the package protects against and
what it leaves to you. [`TODO.md`](./TODO.md) lists what it cannot do yet.
