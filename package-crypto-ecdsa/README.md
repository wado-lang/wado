# crypto-ecdsa — ECDSA signatures

Signs and verifies with ECDSA (FIPS 186-5) over the curve P-256 with SHA-256,
the algorithm JOSE calls `ES256`.

**P-256 is deprecated.** NIST disallows new signatures with it after December 31,
2027 ([timelines](https://csrc.nist.gov/projects/crypto-transitions/timelines)).
Use this package only to talk to a service that accepts nothing newer. It is
removed once Skein can sign in to Bluesky with ML-DSA. Bluesky's OAuth requires
`ES256` today.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { P256PrivateKey, P256PublicKey } from "wado-lang:crypto-ecdsa";

test "signs with one key and verifies with the other" {
    let private_key = P256PrivateKey::generate();
    let signature = private_key.sign(&"a message");

    // A public key travels as its two coordinates, 32 bytes each.
    let sent = private_key.public_key();
    let received = P256PublicKey::from_coordinates(&sent.x(), &sent.y()).unwrap();
    assert received.verify(&"a message", &signature);
}
```

- A signature is 64 bytes: `r` and then `s`, each 32 bytes, big-endian. It is
  what JWS and WebCrypto use, and not the DER form TLS and X.509 use.
- `sign` and `verify` take the message and hash it themselves.
- Signing needs no randomness. The nonce comes from the key and the message
  (RFC 6979), so one message always gets one signature.
- `P256PrivateKey::from_bytes` and `to_bytes` carry the scalar as 32 big-endian
  bytes, what a JWK calls `d`. Debug output leaves it out.

[`docs/design.md`](./docs/design.md) says what the package protects against, and
[`TODO.md`](./TODO.md) lists what it cannot do yet.
