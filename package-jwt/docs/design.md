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
`P256PrivateKey` signs and `P256PublicKey` verifies, so a verifier cannot be
handed the key that signs. `crypto-ecdsa`'s keys are `ES256`'s key types as they
are: a P-256 key there signs with SHA-256 and nothing else, which is what
RFC 7518 §3.4 calls `ES256`.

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

## One Entry Point, and Claims Stay Bytes

`verify` is the only way in, and it returns the payload's bytes. A second
function that verified the signature without reading the header would be a door
around the `alg` and `crit` checks.

Claims are an application's schema, not a token format: every deployment reads
different ones. A caller deserializes the payload into its own struct, or into
`RegisteredClaims` for the registered ones.

`RegisteredClaims::validate_time` takes the time rather than reading a clock, so
verifying a token adds no effect to a program.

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
thing: it returns a payload only for a token whose signature is this key's over
these exact bytes.

### What the Design Refuses

Each of these has a test that fails if the decision is undone.

- Algorithm confusion, as above.
- A signature the key did not write, a stripped one included. The signature is
  checked before the header is parsed.
- A second spelling of the same token. Canonical base64url gives one byte string
  one encoding, which matters wherever a token is a cache key, a revocation-list
  key or a deduplication key.
- A brute-forcible secret. RFC 7518 §3.2 asks for a key at least as long as the
  hash, and `Hs256Key::new` asserts it, at startup rather than per request.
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
- Claims semantics. `iss`, `aud` and scopes mean what the application says, and
  `exp` is checked only when the caller calls `validate_time`.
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
  A.1's, and `ES256` A.3's.
