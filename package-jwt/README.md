# jwt — JSON Web Tokens

Signs and verifies JSON Web Tokens (RFC 7519) in the JWS Compact Serialization
(RFC 7515).

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Hs256Key, RegisteredClaims, sign, verify } from "wado-lang:jwt";
use { from_bytes, to_string } from "core:json";

/// The claims this program issues.
struct Session {
    sub: String,
    exp: i64,
    admin: bool = false,
}

fn issue(session: &Session, key: &Hs256Key) -> String {
    return sign(&to_string(&session).unwrap(), &key);
}

/// The session `token` carries, unless it is forged, malformed or expired.
fn admit(token: String, now: i64, key: &Hs256Key) -> Option<Session> {
    let Ok(payload) = verify(token, &key) else {
        return null;
    };
    let Ok(claims) = from_bytes::<RegisteredClaims, ByteList>(payload) else {
        return null;
    };
    if claims.validate_time(now, 30).is_err() {
        return null;
    }
    let Ok(session) = from_bytes::<Session, ByteList>(payload) else {
        return null;
    };
    return Option::Some(session);
}
```

`verify` checks the signature and the header, and returns the payload's bytes.
It checks no claim: `exp` and `nbf` are checked by `validate_time`, against the
time you pass.

## Algorithms

The key decides the algorithm, never the token.

| `alg`   | Signs            | Verifies        |
| ------- | ---------------- | --------------- |
| `HS256` | `Hs256Key`       | `Hs256Key`      |
| `ES256` | `P256PrivateKey` | `P256PublicKey` |

An `HS256` secret is at least 32 bytes. The `ES256` keys come from
[`wado-lang:crypto-ecdsa`](../package-crypto-ecdsa/README.md).

Another algorithm is a key type of your own. It implements `JwsAlgorithm`, which
names the `alg`, and `JwsVerifier`, `JwsSigner` or both. `sign` and `verify` take
it as they take `Hs256Key`.

[`docs/design.md`](./docs/design.md) says what the package protects against and
what it leaves to you. [`TODO.md`](./TODO.md) lists what it cannot do yet.
