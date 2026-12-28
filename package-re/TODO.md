# Re TODO

Open work on Re, each entry a gap. [`docs/design.md`](./docs/design.md) holds
the design.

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

- **Some searches run the DFA over every byte.** One for `[a-z]+ [a-z]+` does:
  most bytes may start a match, matches may be short, and all that every match
  holds is a common byte. A search for a pattern with a lookaround never uses a
  window or a landmark.
- **A landmark is one text that every match holds.** `\w+\s*[=:]\s*\w+` and
  `\w+(?:@|#)\w+` have none, though every match holds one of two bytes, so the
  DFA runs over every byte.
- **A search looks for one landmark, however many every match holds.**
  `[\w.+-]+@[\w-]+(?:\.[\w-]+)+` needs an `@` and then a `.`, and the DFA still
  runs around each `@` of a text that holds no `.` after it.
- **Iterating every match is not linear.** Each search takes linear time, but
  `find_iter` with `.*a|b` over a run of `b` reads the rest of the text for each
  match, which is quadratic in all. So is `captures_iter` with `(?=(a*))a` over
  a run of `a`, where each match reads its lookahead's group to the text's end.
- **Some lookarounds read the whole text first.** A search for a pattern with a
  lookahead that may match other than one byte, such as `(?=ab)`, `(?=a+)` or
  `(?!é)`, answers only after that, even where the match lies near the start.
  So does one with a lookbehind that may match more than 64 bytes, may match the
  empty text, or holds an assertion, and one with a negated lookaround that can
  match the empty text, such as `(?!a)\w*`. Only an iterator keeps what it read, so a
  caller's own loop over `find_from` or `find_at`, or their `captures_` forms,
  reads the text once for each call.
- **Reading a match's start or groups past a lookaround allocates a table as long
  as the text.** Little of it is filled, but a caller's own loop over
  `find_from` allocates it for each call.
- **Some patterns are matched by the Pike VM alone**: one with `\b` or `\B`, one
  with `^` or `$` under `m`, and one of more than six lookarounds. A
  lookaround whose body holds such an assertion is marked by a scan as slow as
  the Pike VM.
- **The first search with several lookarounds builds wide tables, however short
  its text.** For `(?!the)(?!and)(?!was)(?!for)(?!not)(?!you)[a-z]+` over
  `the cat sat` that takes many times what the Pike VM would. Later searches find
  them built.
- **CI does not hold Re's fuel to a baseline.** `benchmark/fuel.json` records
  the benchmarks under the repository's `benchmark/` only.

## The API

- **A malformed literal pattern panics when the program runs**, not when it
  compiles.
- **Only UTF-8 text is searched**, not a `ByteList` that may hold other bytes.
- **A `contract` clause cannot search with a `Regex` it is handed.** A search
  writes to the DFAs the `Regex` holds, so the compiler rejects a clause that
  calls a method of a value holding one, as reaching state it may mutate.
