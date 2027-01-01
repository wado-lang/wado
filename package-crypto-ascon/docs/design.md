# crypto-ascon Design

[The README](../README.md) says how to use the package. This file says why it is
built this way, and [`TODO.md`](../TODO.md) lists what it cannot do yet.

## Why Ascon

- NIST approves it for encryption with a 128-bit key and gives it no end date.
- A quantum computer does not break it as it breaks an elliptic curve.
- The whole cipher is 64-bit logic and rotation. AES in software either reads a
  table at a secret index, which a timing attack sees, or is rewritten to avoid
  it.

## The Package Draws the Nonce

Two messages encrypted under one key and one nonce can disclose each other
(SP 800-232 §4.4.3). So `seal` draws the nonce and no public function takes one.

A nonce is 128 random bits. After 2^48 messages under one key, the chance that
any two share a nonce is about 2^-33.

The nonce travels in front of the ciphertext, so `open` needs nothing the sender
has to pass separately.

## One Way to Fail

`open` answers `null` for every failure, and returns no byte of the plaintext
unless the tag is right. A reason would tell an attacker how close a forgery
came.

The tag is always 128 bits. SP 800-232 §4.2.1 allows a shorter one, which is
easier to forge.

## The Standard Judges the Code

The package has two implementations of the algorithm, for two readers.

- `src/` is for the machine. It works on 64-bit words and gathers the terms of
  the S-box.
- `tests/conformance/` is for a person holding the standard. It works on bit
  strings and follows Algorithms 1 to 4 line by line, in the standard's names. It
  makes no step faster, since a shortcut is a place for a mistake to hide.

NIST's vectors judge the transcription, and the transcription judges the package.
Where the standard prints something twice, as it does the S-box, the padding and
the initial value, a test compares the two forms.

Where the two implementations disagree, the standard's text decides. Code written
by another project never does, so no test holds an expected value from one.

## Security

### The Threat Model

The attacker chooses messages to be sealed, reads and alters everything sealed,
and sends what it likes to `open`. It may time both operations. It does not hold
the key.

### Timing

No branch and no memory index depends on the key, the message or the tag. Their
lengths are public. The tag is compared by `eq_constant_time`.

Neither the optimizer nor Wasm promises constant-time execution, so this is the
care the source can take and not a guarantee.

### What It Does Not Cover

- Replay, and the length of a message.
- Key commitment. An attacker who chooses the keys may make one sealed message
  that opens under two of them. Do not use `open` to find out which of several
  keys, some of them an attacker's, sealed a message.
- Erasing secrets. A garbage-collected heap keeps copies of them.
