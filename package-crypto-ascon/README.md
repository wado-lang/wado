# crypto-ascon — authenticated encryption

Encrypts a message under a secret key, so that only the key reads it and no one
alters it unnoticed. The algorithm is Ascon-AEAD128, which NIST standardized in
[SP 800-232](https://doi.org/10.6028/NIST.SP.800-232).

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { AsconAead128Key } from "wado-lang:crypto-ascon";

test "seals a message and opens it" {
    let key = AsconAead128Key::generate();

    // The second argument is not encrypted, only held to what sealed it.
    let sealed = key.seal(&"a secret", &"session/42");

    let opened = key.open(&sealed, &"session/42").unwrap();
    assert String::from_utf8(opened) == "a secret";
    assert key.open(&sealed, &"session/43") matches { null };
}
```

- `open` answers `null` for a wrong key, other associated data, or a message
  altered anywhere. It does not say which.
- The associated data says what a message is for, such as whose it is or which
  format it has. Pass `&""` where there is nothing to say.
- A sealed message is 32 bytes longer than the message: the nonce (16 bytes),
  the ciphertext, and the tag (16 bytes).
- `AsconAead128Key::from_bytes` and `to_bytes` carry a key as 16 bytes. Debug
  output leaves them out.

## What You Owe

- A key is 16 bytes from a cryptographic random source, as `generate` makes it.
  A password, or a hash of one, is not a key.
- A key is for this package alone, and stays secret.
- A key seals and opens less than 2^54 bytes in all. Replace it before that.

## What It Does Not Hide

- How long a message is, to the byte.
- That a sealed message is sent a second time. Put a time or a counter in the
  message where that matters.

[`docs/design.md`](./docs/design.md) says what the package protects against, and
[`TODO.md`](./TODO.md) lists what it cannot do yet.
