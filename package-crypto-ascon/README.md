# crypto-ascon — authenticated encryption

Encrypts a message with a secret key. Without the key, nobody can read the
message, and nobody can change it without `open` noticing.

The algorithm is Ascon-AEAD128, a NIST standard
([SP 800-232](https://doi.org/10.6028/NIST.SP.800-232)).

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { AsconAead128Key } from "wado-lang:crypto-ascon";

test "seals a message and opens it" {
    // Make a key once, and store its 16 bytes as a secret.
    let stored = AsconAead128Key::generate().to_bytes();

    let key = AsconAead128Key::from_bytes(&stored).unwrap();
    let sealed = key.seal(&"a secret", &"session/42");

    assert key.open(&sealed, &"session/42") == Option::Some(b"a secret");
    // It was sealed for session 42, so it does not open for session 43.
    assert key.open(&sealed, &"session/43") matches { null };
}
```

## The API

| Call                             | Gives                                                 |
| -------------------------------- | ----------------------------------------------------- |
| `generate()`                     | a new random key                                      |
| `from_bytes(bytes)`              | the key, or `null` where there are not 16 bytes       |
| `to_bytes()`                     | the key's 16 bytes                                    |
| `seal(message, associated_data)` | the encrypted message, 32 bytes longer than `message` |
| `open(sealed, associated_data)`  | the message, or `null`                                |

The API leaves out every choice that could make the encryption unsafe.

- **You never pick a nonce.** The cipher needs a number that is never used twice
  with one key, and using one twice breaks it. `seal` draws a new random one each
  time and puts it in the result.
- **You never see a message that failed the check.** `open` gives the whole
  message or `null`. It gives no reason, since a reason helps an attacker.
- **You always say what a message is for.** That is the associated data. It is
  not encrypted and not in the result. `open` must get the same bytes, so a
  message sealed for one purpose cannot be passed off as another. Pass `&""`
  where there is only one purpose.
- **There is nothing to configure.** One algorithm, one key length and one tag
  length, each at full strength.

## Using It Safely

- Make keys with `generate`. A password, or the hash of one, is not a key.
- Use a key for nothing but this package.
- Replace a key before it has processed 2^54 bytes.
- The length of a message is visible.
- An attacker can send an old sealed message again. Put a time or a counter in
  the message where that matters.

## Why You Can Trust the Result

The tests hold the package to the text of the standard, in two steps.

1. [`tests/conformance/`](./tests/conformance/sp800_232.wado) writes the
   standard's algorithms a second time, as plainly as the standard prints them:
   the same steps and the same names, one bit at a time. You can read the two
   side by side. NIST's official test vectors check this transcription.
2. The package, which is written to be fast, must then give the same bytes as the
   transcription. The tests try every length from 0 to 33 bytes, of the message
   and of the associated data.

Test vectors alone would leave most lengths untested. The transcription gives
an expected result for any input, and anyone who can read the standard can check
it.

[`docs/design.md`](./docs/design.md) explains the design and what the package
protects against. [`TODO.md`](./TODO.md) lists what it cannot do yet.
