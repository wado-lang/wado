# jwt Conformance

Every MUST of the specifications in `ref/`, and what holds the package to it. A
quoted name is a test in `tests/`. Wycheproof is `tests/wycheproof_test.wado`.

A requirement falls to the caller where only the application knows the answer,
and is a gap where the package could hold it and does not.

## RFC 7515, JSON Web Signature

| Section       | Requirement                                                            | Held by                                                                          |
| ------------- | ---------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| 4, 10.12      | Header parameter names are unique, or the last one counts              | "a header with a repeated parameter is malformed"                                |
| 4             | A parameter that is not understood is ignored                          | "a parameter that is not understood is ignored"                                  |
| 4.1.1, 5.1    | `alg` is present, and names the algorithm used                         | "the header carries what it is given"                                            |
| 4.1.1, 5.2    | `alg` is required, understood, and the algorithm that verifies         | "alg is required, and compared …", "the header's alg must be the key's"          |
| 4.1.4         | `kid` is a string                                                      | `Header`'s type, on signing. A received one is ignored                           |
| 4.1.9, 4.1.10 | A recipient using `typ` or `cty` reads it as a media type              | `verify` uses neither                                                            |
| 4.1.11        | `crit` is understood, and an extension that is not makes a JWS invalid | "a crit header is rejected in every spelling"                                    |
| 4.1.11        | A producer's `crit` is neither empty nor a defined parameter           | `sign` writes none                                                               |
| 5.2           | A JWS is invalid unless its signature validates                        | Wycheproof, "a tampered payload …", "another key fails verification"             |
| 5.3           | Strings are compared unescaped and unnormalized                        | "alg is required, and compared as a case-sensitive string"                       |
| 6             | A parameter a trust decision rests on is integrity protected           | The compact serialization protects the whole header                              |
| 10.12         | Malformed JSON, or JSON with characters after it, is rejected          | "a header that is not one JSON object …", "a payload that is not a claims set …" |
| 10.13         | A string the JSON parser cannot hold is rejected                       | `core:json` reads every plane, and refuses an unpaired surrogate                 |
| 2             | A StringOrURI holding a `:` is a URI                                   | The caller, who chooses the strings                                              |

Out of scope: the JSON serialization (3.2, 7.2), certificates and key URLs (4.1.2
to 4.1.8, 8), and RSA (10.6).

## RFC 7517, JSON Web Key

| Section  | Requirement                                                     | Held by                                                                                       |
| -------- | --------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| 4        | Member names are unique, or the last one counts                 | "a JWK with a repeated member is refused"                                                     |
| 4        | A member that is not understood is ignored                      | "a JWK's other members are ignored"                                                           |
| 4.1      | `kty` is present, and case-sensitive                            | "a JWK without a parameter …", "a JWK of another type or curve is refused"                    |
| 4.2, 4.4 | `use` and `alg` say what a key is for                           | "a JWK is a key only for what it says it is for", Wycheproof                                  |
| 4.3      | `key_ops` repeats no operation, and is consistent with `use`    | "a JWK is a key only for what it says it is for"                                              |
| 5        | A set of keys has `keys`, unique names, and may hold other ones | The caller, whose struct the set is                                                           |
| 5        | A key of a set that is not understood is ignored (a SHOULD)     | "a set of keys is read around the one that is not understood"                                 |
| 7, 9.2   | Private keys are protected from disclosure                      | "a private JWK read as a public one loses its secret", "a secret is left out of debug output" |

Out of scope: certificates (4.6 to 4.9) and encrypted keys (7).

## RFC 7518, JSON Web Algorithms

| Section          | Requirement                                              | Held by                                                                   |
| ---------------- | -------------------------------------------------------- | ------------------------------------------------------------------------- |
| 3.2              | An `HS256` key has at least 256 bits                     | "a short HS256 secret is refused", Wycheproof                             |
| 3.2              | The MACs are compared in constant time                   | `eq_constant_time`. No test can hold it                                   |
| 3.4              | `r` and `s` keep their leading zeros                     | `package-crypto-ecdsa`'s "keeps the leading zeros …"                      |
| 3.4              | An `ES256` signature is 64 octets                        | Wycheproof                                                                |
| 6.2.1            | `crv`, `x` and `y` are present                           | "a JWK without a parameter its type requires …"                           |
| 6.2.1.2, 6.2.1.3 | `x` and `y` have the full size of a coordinate           | "a parameter of another length is refused"                                |
| 6.2.2, 6.2.2.1   | `d` is present in a private key, and has the size of `n` | "a JWK without a parameter …", "a parameter of another length is refused" |

Out of scope: RSA (3.3, 3.5, 6.3), unsecured JWSs (3.6), and encryption (4, 5,
8.4).

## RFC 7519, JSON Web Token

| Section      | Requirement                                                 | Held by                                                                          |
| ------------ | ----------------------------------------------------------- | -------------------------------------------------------------------------------- |
| 4            | Claim names are unique, or the last one counts              | "a repeated date is malformed"; `core:json` refuses a repeated field of any type |
| 4            | A claim that is not understood is ignored                   | "a claim the type does not have is ignored"                                      |
| 4.1.2, 4.1.7 | `sub` and `jti` are unique                                  | The caller, who chooses them                                                     |
| 4.1.3        | A token whose `aud` does not name its reader is rejected    | Gap: `verify` does not say that the token has one                                |
| 4.1.4        | A token is rejected on or after `exp`                       | "exp and nbf are checked …", "leeway widens …", "a date may have a fraction"     |
| 4.1.5        | A token is rejected before `nbf`                            | The same                                                                         |
| 4.1.4, 4.1.5 | `exp` and `nbf` are numbers                                 | "a date that is not a number is malformed", "claims with a date …"               |
| 4.1.6        | `iat` is a number                                           | The caller's type                                                                |
| 5.2          | A nested token has the `cty` `JWT`                          | The package writes none. "a nested token is malformed, …"                        |
| 7.1          | A token is made as its JWS is                               | RFC 7515, above                                                                  |
| 7.2          | A token that fails any step is rejected                     | RFC 7515, above. "a payload that is not a claims set is malformed"               |
| 8            | `HS256` and `none` are implemented                          | `HS256` is. `none` is not, on purpose (RFC 8725 §3.2)                            |
| 12           | Private information in a token is protected from disclosure | The caller                                                                       |

Out of scope: encrypted tokens (8).

## RFC 8725, Best Current Practices

| Section   | Requirement                                                           | Held by                                                   |
| --------- | --------------------------------------------------------------------- | --------------------------------------------------------- |
| 2.8, 3.12 | Kinds of token that could be confused are told apart                  | The caller. Gap: `verify` does not take a `typ` to expect |
| 3.1       | The caller says which algorithm, and no other is used                 | The key's type. "the header's alg must be the key's"      |
| 3.1       | A key is used with one algorithm                                      | The key's type                                            |
| 3.2       | Algorithms are current, and can be replaced                           | The caller. "an out-of-tree key type plugs into …"        |
| 3.3       | A token is rejected if any cryptographic operation fails              | Wycheproof                                                |
| 3.7       | JSON is UTF-8                                                         | "a header that is not UTF-8 is malformed"                 |
| 3.8       | The key belongs to `iss`, and `sub` is valid                          | The caller, who chose the key                             |
| 3.9       | `aud` is present where an issuer has several audiences, and validated | The caller. Gap, as RFC 7519 §4.1.3                       |

Out of scope: key agreement (3.4) and nested tokens (3.11).
