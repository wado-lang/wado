# Re Design

[The README](../README.md) says how to use Re. This file says why it is built
this way, and [`TODO.md`](../TODO.md) lists what it cannot do yet.
[WEP: Re](../../docs/wep-2026-11-02-re.md) is the proposal Re came from: it
weighs a component built from Rust's `regex`, and a Kiln generator, and cites
the papers the design follows.

## A Package

Nothing of Re is in the standard library or the compiler, because its API is not
settled and the standard library's is hard to change. The cost is that no module
of the standard library can depend on it. Re moves to `core:re` once one needs a
regular expression, or once its API settles. The move changes only the import
path.

## The Syntax Is ECMA-262's

A pattern is an ECMA-262 `Pattern` (§22.2.1), read as the `u` flag reads it:
the strict grammar, without Annex B, over code points rather than UTF-16 code
units. JSON Schema's `pattern` keyword names this syntax. Every rule follows
ECMA-262, the surprising ones included:

- `\d`, `\w` and `\b` are ASCII. Under `i`, two characters match when their
  simple case foldings are equal, so `\w` also matches U+017F and U+212A, which
  fold to `s` and `k`.
- `.` and the `m`-mode anchors treat `\n`, `\r`, U+2028 and U+2029 as line
  terminators.
- The leftmost match wins, and within it the priority ECMA-262 gives the
  alternatives and quantifiers: leftmost-first, not POSIX's leftmost-longest.
- A pattern may name a lone surrogate (`\uD800`). No UTF-8 text holds one, so
  that atom never matches.

`\p{…}` accepts every property and value `core:icu` knows, at its Unicode
version. So Re may accept a name ECMA-262's tables do not list, and a character
may have a property here that it lacks in a JavaScript engine. `Any`, `ASCII`
and `Assigned` are no Unicode property, so Re defines them as ECMA-262 does.

### No Flag for a Whole Pattern

A pattern sets a flag with the modifiers `(?ims-ims:…)` of ES2025, so
`(?i:…)` around a whole pattern says what `/…/i` says.
Neither a flag argument to `Regex::new` nor Perl's `(?i)` at the start of a
pattern is offered: each would be a second way to say it, and `(?i)` is not
ECMA-262's syntax.

### What Is Refused

Backreferences are refused because matching them takes more than linear time.
One group with a backreference already takes time quadratic in the text, unless
the Orthogonal Vectors Conjecture fails, and a quadratic match over request data
is the denial of service Re exists to rule out.

The parser still reads what ECMA-262 admits and Re refuses, under all of
ECMA-262's early errors. So a syntax error anywhere in a pattern is reported
first, and a refusal names the construct instead of calling it a syntax error.
`validate_ecma262_syntax` stops at the syntax. Two of Re's own rules still apply
there: the bound on nesting, and `\p{…}` reading `core:icu`.

### Bounds

A pattern may be read at run time, so its size cannot be trusted:

- Groups nest at most 256 deep, so that parsing cannot exhaust the stack.
- A pattern compiles to at most 1,000,000 instructions, since a count expands
  its atom (`(?:a{1000}){1000}`). The bodies of lookarounds count toward this.
  An instruction inside a repetition whose atom can match empty counts once more
  for each such repetition around it, since the Pike VM tracks a thread there
  once for each. `#[param]` `re.max_program` sets the bound. The error names no
  byte, so its offset is 0.
- A pattern holds at most 256 lookarounds, since a search spends one bit for
  each at every position of the text. The number is a first guess.

## Matching Takes Linear Time

A match takes O(m × n) steps for a pattern of size m and a text of n bytes, for
every pattern and every text. A step that records a position copies the thread's
slots, two per group and one per repetition of a body that can match empty. With
s slots a match takes O(m × s × n) time in the worst case.

A pattern compiles to a program over UTF-8 bytes: each character class becomes
the byte sequences of its code points. So no engine decodes the text, and an
offset needs no conversion. Only an assertion (`\b`, `^` and `$` under `m`)
decodes the characters around its position. Case folding is compiled in too, so
matching folds nothing.

Three engines run a program:

- The Pike VM simulates the NFA one position at a time. It runs every program
  and reports the groups.
- The lazy DFA answers `is_match` and the bounds of a match. Its states are the
  Pike VM's ordered thread lists, so it prefers what the Pike VM prefers. One
  DFA over the program finds where the match ends. One over the reversed program
  scans back from there for the start, and is skipped where every match spans as
  many bytes. A match that must start at a given offset has a DFA of its own,
  which starts no thread further on, so a search that fails stops at once
  instead of reading to the next match.
- The backtracker reads the groups of a span the DFAs found, up to a bound on
  the memory that takes. It marks each state at each position so that none runs
  twice, which keeps it linear, and it needs one set of slots where the Pike VM
  copies one for each thread.

A search does not hand the DFA every byte. Where every match is long and tells
its bytes well (`Sherlock Holmes`, `(?i:sherlock holmes)`, `\d{4}-\d{2}-\d{2}T`),
a window as long as the shortest match moves over the text, up to 32 bytes.
The pair of bytes at its end says how far it can move before a match could have
that pair there, mostly the whole window. The DFA runs only from where a match
may start. The window never moves back, so the search stays linear. It is a
table over sets of bytes, not a literal, so it serves a class or a folded case
as well. A pattern whose window would move under four bytes on average has none,
and the scan reads each byte until one may start a match. Where only one byte may
start a match that scan is faster, so there the window must move six.

Where there is no window and many bytes may start a match, the search first
finds a landmark: text that every match holds, such as the `@` of
`[\w.+-]+@[\w-]+` or the `://` of `[a-z]+://\S+`. From there it walks back over
the bytes a match may have ahead of its landmark, and the DFA runs from where
that walk stops. It walks back from each landmark once, and never past where the
search already stands, so the search stays linear. A text without the landmark
costs one search for a byte. Lowercase letters, spaces, line breaks and
non-ASCII text are too common to be landmarks by themselves.

SIMD does not search the text. Text is a GC array, which no Wasm SIMD
instruction reads, so it would first be copied to linear memory. The copy costs
as much as the byte-at-a-time search it would replace.

A DFA holds a bounded number of transitions and of threads in its states. A
pattern that would pass either bound makes it give up, and the Pike VM answers
for that expression from then on.

The DFAs of an expression belong to it and to every copy of it, so a search
finds the states an earlier one built. They are no part of what the expression
is: two that compile alike are equal and print alike, whichever has searched.

## Lookarounds

### A Lookaround Is Read from a Table

Running a lookaround's body wherever a thread meets it would cost a whole match
each time. So Re answers for every position before the search starts, except as
the next section says. A lookahead holds where a match of its body starts, which
one pass from the text's end back tells for every position. A lookbehind holds
where a match of its body ends, which one pass from the start tells. A lookaround
inside another is answered first. The search then reads a lookaround as it reads `\b`.

- A DFA fills the table where it can run the body. A body that matches one byte
  and nothing else (`(?!\d)`, `(?<=,)`) needs none: one pass over the text marks
  every lookaround of that kind.
- A bit says that the body matches, whether or not the lookaround is negated. So
  the bits set are few for either kind, and a scan skips through a stretch that
  holds none.
- No lookaround passes inside a character. A DFA starts a thread at every byte,
  and `(?!^)` would otherwise match in the middle of `é`.
- To a DFA a lookaround is part of what it reads beside each byte. Each one
  doubles the width of a row of its table, so the DFAs run a pattern of at most
  six.

### The Search Answers a Short Lookaround Itself

A lookbehind asks about text the search has read already, and a lookahead of one
byte about the byte it reads next. So where each lookaround of a pattern is such
a lookahead, or a lookbehind of at most 64 bytes, the forward DFA answers them
itself. The search then finds where a match ends with no table:

- For a lookbehind, a state holds the threads of its body beside the program's.
  Where the body matches, the program's threads pass.
- For a lookahead, a transition reads the byte after its own as well, for what it
  says of the position between the two.

What that costs, and where it does not apply:

- A search that starts inside the text first reads as many bytes before its start
  as the longest body may match.
- The scan back for a match's start, and the backtracker, still ask a table. It
  is filled only as far as they read.
- Both cost something for each match. Where matches lie close together that is
  more than a table of the whole text costs, so an iterator goes on from such a
  table once its searches have fallen behind.
- Where one lookaround of a pattern needs a table, each is read from it. A body
  that holds an assertion or matches the empty text needs one, and so does any
  body once a DFA that follows them grows too large. So does a negated lookaround
  in a pattern that can match the empty text, which would otherwise match inside
  a character.

### Groups Are Read after the Match

A positive lookaround keeps the groups of the first match its body finds
(CompileAssertion, §22.2.2.4). That match depends on the position alone, since a
backreference is what would make it read an earlier group. So a thread records
only where such a lookaround last held, and its body runs once from there after
the match is known. A lookbehind's body is read backward, as ECMA-262 compiles
it: `(?<=(\d+)(\d+))$` captures `1` and `053` in `1053`.

## The Tags

`re` and `rex` read the template's literal text, so a raw template hands them
each backslash as written. `rex` is the only place Re extends ECMA-262. The
whitespace it ignores is Pattern_White_Space, the set Perl ignores. They panic on
a malformed pattern, since a literal one is a bug in the program.

Perl interpolates text as pattern syntax. Re matches a text hole literally, so
that text from a user cannot inject syntax, and a program that means to build a
pattern from text says so with `Regex::new`. The rest follows from a hole being
an atom:

- A quantifier after a hole repeats the whole hole. A hole inside a class, an
  escape, a count, a group's opening or a `rex` comment is malformed.
- A `Regex` hole keeps the meaning it had alone, so the modifiers around the
  hole do not reach into it.
- Its groups are numbered by where they fall in the combined pattern, and two
  groups there may not share a name.

`Display` on `Regex` prints the parsed tree in `re`'s syntax, which `Regex::new`
reads back to the same regular expression.

Compiling a constant pattern ahead of time is the compiler's job: `re` is a pure
function, so a template with no holes is a call with constant arguments. A
`global` builds its regular expression once, on first read. A template with holes
builds a new one each time it is evaluated.

## The API

Only the pattern syntax and the template `expand` reads are ECMA-262's. The API does
not follow `RegExp` or `String.prototype`, so that a design mistake there is not
inherited:

- Offsets count bytes, as every offset in a Wado string does, not UTF-16 code
  units. A host that counts those, such as the DOM or an LSP client, needs any
  offset into a string converted, not only a match's. So the conversion belongs
  to the string, and Re offers none.
- An iterator skips an empty match where the previous match ended. So `a*` finds
  `""`, `"aaa"` and `""` in `"baaac"`, and `replace_all` with `-` gives `-b-c-`.
  `matchAll` reports a second `""` before the `c`, and `replace` there gives
  `-b--c-`.
- `split` yields one more piece than there are matches, with no special case. An
  empty text yields `[""]`, or `["", ""]` where the pattern matches `""`, and a
  match at either end yields an empty piece there. `String.prototype.split`
  breaks that rule, and mixes captured groups in among the pieces.
- `splitn` keeps the rest of the text in its last piece, where the `limit` of
  `String.prototype.split` drops it.

### Where a Search Starts

A method's suffix says where a match may start: `_from` at or after an offset,
`_at` at that offset only. `_at` is what ECMA-262's `y` flag asks. It is a
method, not a flag, since it is a property of the search and not of the pattern.

`scan` repeats `captures_at` from where each match ended. It yields `Captures`
only, since a lexer asks which alternative matched. It ends at an empty match,
which could not advance it; stepping past one, as `find_iter` does, would skip
text. So the matches and `rest()`, in turn, always spell the text. It is an
iterator rather than a loop over `captures_at` so that the text's lookarounds
are read once.

### A Replacement Is a Function

`replace` and `replace_all` take a function, never a string.
`String.prototype.replace` takes either, and reads `$&` and `$1` in the string.
So text from a user changes meaning there, which a text hole in a pattern rules
out here. `String::replace` in Wado inserts its text as it is, and a string that
Re read otherwise would break that expectation.

A program that wants the `$` forms asks for them by name, with
`Captures::expand`. It also works on a match that is not being replaced.

A function that parses a template once and returns the replacing function, so
that a call reads `replace_all(text, &template("$2-$1"))`, was weighed and
refused. It says what `&|caps| caps.expand("$2-$1")` says, in a second way. Nor
can it parse the template fully: whether `$12` is group 12, or group 1 and a
`2`, depends on how many groups the expression has.
