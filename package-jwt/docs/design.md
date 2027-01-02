# jwt Design

[The README](../README.md) says how to use the package. This file says why it is
built this way, and [`TODO.md`](../TODO.md) lists what it cannot do yet.

## The Key Decides the Algorithm

`verify(token, &key)` checks the signature with the key's algorithm. The header
cannot select a verifier, so algorithm confusion has no entry point: neither
`alg: none` nor an RSA public key replayed as an HMAC secret. `alg` is still
read and must match the key's. A `crit` header is rejected outright (RFC 7515
§4.1.11), because the package implements no extension.

So a new algorithm arrives as a new key type, and a key type can only ever
verify with itself.

An asymmetric algorithm has two key types, and each implements one half.
`P384PrivateKey` signs and `P384PublicKey` verifies, so a verifier cannot be
handed the key that signs. `crypto-ecdsa`'s keys are `ES384`'s key types as they
are: a P-384 key there signs with SHA-384 and nothing else, which is what
RFC 7518 §3.4 calls `ES384`.

## Algorithms Are a Trait, Not an Enum

A closed `variant Alg { HS256, RS256, … }` would make every algorithm a change
to this package, and a user could add none. With a trait, a key type defined
anywhere plugs into the same `verify`.

`JwsAlgorithm`, `JwsVerifier` and `JwsSigner` say nothing about keys, curves or
padding. They take the signing input and the signature as bytes, which is all
JWS itself defines. A key names any `alg`, since RFC 7515 §4.1.1 allows a URI.

The cost is a mixed key set. Wado has no dynamic dispatch, so choosing among
algorithms at run time, as a key set holding both RSA and EC keys asks, needs a
closed `match` at the call site.

## One Entry Point, and Claims Are the Caller's Type

`verify` is the only way in, and it returns claims only when every check has
passed. A function that verified the signature and left `exp` to a second call
would admit an expired token wherever that call was forgotten.

Claims are an application's schema, not a token format: every deployment reads
different ones. So the package has no claims type of its own, and `verify` reads
the payload into the one it is asked for. It reads `exp`, `nbf` and `aud` by
itself, so a claims type that leaves them out does not turn their check off.

What a caller forgets to expect is refused, not let through. A token with an
`aud` fails where the caller names no reader, and one of an explicit `typ` fails
where the caller names none.

Two things are given up. A payload that is not a JSON object is refused, which
RFC 7519 §7.2 requires of a JWT. The claims of an expired token are not to be
had.

`verify` takes the time rather than reading a clock, so verifying a token adds no
effect to a program.

`sign` returns a `String` and not a `Result`. Claims that JSON cannot hold, such
as a NaN, are a mistake in the program, so they trap.

## The Header Is a Closed Set

`Header` has a field for each parameter `sign` can write. `alg` is not one,
since the key gives it, and neither is `crit`, since the package implements no
extension. A `jwk` is a `Jwk`, which has no field for a private parameter, so a
header cannot disclose a key (RFC 9449 §4.2 forbids it).

## Keys From Outside Return a `Result`

A secret, a scalar or a JWK comes from a file or an environment variable, so a
bad one is reported rather than trapped on. A key that exists is valid. A private
JWK holds its public key too, and one whose two halves disagree is refused.

A JWK says what it is for, and becomes a key only for that: one marked for
encryption, or for another algorithm, verifies nothing.

## Primitives Belong to the Layer Below

Nothing general lives here. The MAC is `core:digest`'s, ECDSA
`wado-lang:crypto-ecdsa`'s, canonical base64url
`core:base64`'s `decode_url_strict`, constant-time comparison the prelude's
`eq_constant_time`. `core:serde`'s `IgnoredAny` lets the header refuse a member
for being present, whatever it holds. Each has callers beyond tokens.

## Security

### The Threat Model

The attacker writes the whole token, header, payload and signature alike, and
sends as many as it likes. It does not hold the key. `verify` promises one
thing: it returns claims only for a token whose signature is this key's over
these exact bytes, which is valid at the time given, and which is of the type and
for the audience expected.

### What the Design Refuses

Each of these has a test that fails if the decision is undone.

- Algorithm confusion, as above.
- A signature the key did not write, a stripped one included. The signature is
  checked before the header is parsed.
- A second spelling of the same token. Canonical base64url gives one byte string
  one encoding, which matters wherever a token is a cache key, a revocation-list
  key or a deduplication key.
- A brute-forcible secret. RFC 7518 §3.2 asks for a key at least as long as the
  hash, and `Hs256Key::new` refuses a shorter one.
- A token outside `exp` and `nbf`, whatever claims type is asked for.
- A token for another audience, or of another kind, as above.
- A `crit` header in any spelling. An explicit `null` is refused too, which an
  optional field would have read as the absent member it is not.
- A header member injected through `alg`. `sign` escapes the key's `alg`, so no
  key type can add or replace a member by the name it takes.

No test can hold one more: the MAC's comparison does not stop at the first
differing byte, so its duration says nothing about how much of a forgery was
right.

`verify` reaches the JSON parser only after the signature holds, so an attacker
cannot feed the parser without the key.

### What It Does Not Cover

- Key management: storage, rotation, revocation, and fetching a key set.
- Replay. A valid token stays valid until `exp`; there is no `jti` ledger and no
  nonce.
- Claims semantics. `iss` and scopes mean what the application says.
- Resource bounds. A token is decoded before its MAC is checked, so refuse an
  oversized request before it reaches `verify`.
- Side channels beyond that one comparison. Neither the optimizer nor Wasm
  guarantees constant-time execution.

### What a New Algorithm Owes

- Never consult the header. A verifier receives the signing input and the
  signature, and that is all it may use.
- Compare with `eq_constant_time`.
- Reject on any parse failure. A malformed key or signature is a rejection,
  never a fallback to a default.
- Own the side channels of its private-key operations. ECDSA needs a
  deterministic nonce (RFC 6979): a repeated nonce discloses the key, and
  randomness is an effect a signer may not have.
- Bring published vectors, malformed inputs among them. `HS256` has RFC 7515
  A.1's. `ES384` has RFC 6979 A.2.6's and Project Wycheproof's.
