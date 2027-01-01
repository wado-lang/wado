# crypto-ecdsa — ECDSA signatures

Signs and verifies with ECDSA (FIPS 186-5) over the curve P-384 with SHA-384,
the algorithm JOSE calls `ES384`.

A quantum computer breaks every elliptic curve, so P-384 has an end date: NIST
deprecates it after December 31, 2028, and disallows it after December 31, 2032
([timelines](https://csrc.nist.gov/projects/crypto-transitions/timelines)).

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { P384PrivateKey, P384PublicKey } from "wado-lang:crypto-ecdsa";

test "signs with one key and verifies with the other" {
    let private_key = P384PrivateKey::generate();
    let signature = private_key.sign(&"a message");

    // A public key travels as its two coordinates, 48 bytes each.
    let sent = private_key.public_key();
    let received = P384PublicKey::from_coordinates(&sent.x(), &sent.y()).unwrap();
    assert received.verify(&"a message", &signature);
}
```

- A signature is 96 bytes: `r` and then `s`, each 48 bytes, big-endian. It is
  what JWS and WebCrypto use, and not the DER form TLS and X.509 use.
- `sign` and `verify` take the message and hash it themselves.
- Signing needs no randomness. The nonce comes from the key and the message
  (RFC 6979), so one message always gets one signature.
- `P384PrivateKey::from_bytes` and `to_bytes` carry the scalar as 48 big-endian
  bytes, what a JWK calls `d`. Debug output leaves it out.

[`docs/design.md`](./docs/design.md) says what the package protects against, and
[`TODO.md`](./TODO.md) lists what it cannot do yet.
