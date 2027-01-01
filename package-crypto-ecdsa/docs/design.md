# crypto-ecdsa Design

[The README](../README.md) says how to use the package. This file says why it is
built this way, and [`TODO.md`](../TODO.md) lists what it cannot do yet.

## Two Key Types, and No Parameters

`P256PrivateKey` signs and `P256PublicKey` verifies. The curve is in the type's
name and the hash is fixed to it, so there is no combination to get wrong. Another
curve is another pair of types.

`sign` and `verify` take the message. An entry point taking a hash would accept a
hash of the wrong length, or a message its caller forgot to hash.

## A Key That Exists Is Valid

Bytes from outside become a key only through a constructor that returns a
`Result`. A scalar is in `1..<n`. Coordinates are less than `p` and on the curve,
and P-256's group has prime order, so such a point is a valid public key
(SP 800-186 §D.1.1). Nothing later checks a key again.

## Nonces Are Deterministic

A nonce that repeats, or that an attacker can partly guess, discloses the key.
RFC 6979 derives it from the key and the message, so a signature depends on no
random source, and `sign` has no effect. Only `generate` draws randomness.

FIPS 186-5 §6.4.1 has deterministic signing fail where `r` or `s` is zero. No
message that does so is known, and finding one is as hard as breaking the curve,
so `sign` asserts it rather than returning a `Result`.

## Security

### The Threat Model

The attacker chooses messages to be signed, and writes every signature and
public key it sends. It may time both operations. It does not hold the private
key.

### Timing

No branch and no memory index depends on the private key or a nonce.

- Modular arithmetic selects by a mask, never by a branch.
- The addition formulas are complete, so the identity and equal points need no
  case of their own.
- A multiplication makes the same additions whatever the scalar, and reads the
  whole table for each.
- An inverse is a power whose exponent is the public modulus less 2.

Rejecting a nonce candidate out of range is a branch, and says nothing about the
nonce that is then used.

Neither the optimizer nor Wasm promises constant-time execution, so this is the
care the source can take and not a guarantee.

### What It Does Not Cover

- Malleability. `(r, n - s)` verifies wherever `(r, s)` does, as FIPS 186-5
  allows. A signature is not a unique identifier.
- Erasing secrets. A garbage-collected heap keeps copies of them.
- Faults in the hardware while signing.
