# Re TODO

Open work on Re. [`docs/design.md`](./docs/design.md) holds the design. The
literal prefilter is planned work and says when it is done. Every other entry
is a gap.

## Patterns ECMA-262 accepts and Re refuses

- **Backreferences**, even in the restricted forms that match in linear or
  near-linear time.
- **The `v` flag's syntax**: set operations in a class (`[\p{L}--[a-z]]`) and
  properties of strings (`\p{RGI_Emoji}`).
- **Duplicate group names** in different alternatives (ES2025).
- **A pattern past one of Re's bounds**: more than 256 lookarounds, groups
  nested more than 256 deep, a repetition count above 4294967295, or a program
  over `re.max_program` instructions.

## Speed

- **A literal prefilter on `core:simd`** (planned), which skips to where a
  pattern's required literal occurs. Done when a search for a pattern with a
  required literal skips through it, and the benchmark's table is measured
  again.
- **Iterating every match is not linear.** Each search takes linear time, but
  `find_iter` with `.*a|b` over a run of `b` reads the rest of the text for each
  match, which is quadratic in all. So is `captures_iter` with `(?=(a*))a` over
  a run of `a`, where each match reads its lookahead's group to the text's end.
- **A lookaround reads the whole text first.** A search for a pattern with one
  answers only after that, even where a lookbehind is the only one and the match
  lies near the start. Only an iterator keeps what it read, so a caller's own
  loop over `find_at` or `captures_at` reads the text once for each call.
- **Some patterns are matched by the Pike VM alone**: one with `\b` or `\B`, one
  with `^` or `$` under `m`, and one of more than three lookarounds. A
  lookaround whose body holds such an assertion is marked by a scan as slow as
  the Pike VM.
- **CI does not hold Re's fuel to a baseline.** `benchmark/fuel.json` records
  the benchmarks under the repository's `benchmark/` only.

## The API

- **A malformed literal pattern panics when the program runs**, not when it
  compiles.
- **No whole-pattern flag.** ECMA-262 has only the scoped form `(?i:…)`, so a
  pattern cannot start with `(?i)`.
- **No match anchored at a given offset**, as ECMA-262's `y` flag gives:
  `find_at` finds the leftmost match at or after `start`.
- **Only UTF-8 text is searched**, not a `ByteList` that may hold other bytes.
- **No offsets in UTF-16 code units**, for a host that speaks JavaScript.
- **A `Replacer` closure cannot perform effects.**
- **A `contract` clause cannot search with a `Regex` it is handed.** A search
  writes to the DFAs the `Regex` holds, so the compiler rejects a clause that
  calls a method of a value holding one, as reaching state it may mutate.
