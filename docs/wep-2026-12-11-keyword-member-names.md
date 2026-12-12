# WEP: A Keyword Names a Member

## Context

A keyword could name a struct field (`s.match`, `S { if: 1 }`), but not a case,
an associated constant or a method. A name that comes from outside Wado had to
be escaped where it became one of those:

- Gale writes a grammar's rules and tokens as cases, methods and constants. A
  grammar names a rule `struct` or a token `MATCH` freely, so Gale appended
  `__` or `_`, and a reader of the generated parser met `NodeKind::struct__`.
- Each escape had to avoid every name the grammar could also write, which is
  what made the escaping hard to get right.

A member is never written alone: it follows `::` or `.`, or stands in its own
declaration. A keyword there cannot be read as the keyword, so the parser has
no reason to refuse it.

## Decision

A keyword may name a member, as it already named a field:

- a case of an `enum`, `variant` or `flags`;
- an associated constant;
- a method, trait methods and interface operations included.

The parser reads the name as a member wherever one is written after `::` (a
path in an expression, a pattern, a turbofish tail, `_::`) or after `.`.

Everywhere else a keyword stays one. A case named by a keyword is written
`_::else` where a bare case would do, and a field named by one is never
shorthand: `S { if: value }`, `let S { if: x } = s`.

`_` stays the wildcard and names nothing.

The names an item or import refuses for another reason, `resume` (which begins
`resume value;`) and `builtin` (the prefix of `builtin::`), name a case for the
same reason: written after `::`, neither is read as what it refuses.

A binding generated from WIT or WebIDL follows: an operation, a resource
method, an attribute getter or a dictionary field keeps a keyword name
(`Element::matches`), while a world function, a core module's export, a
parameter, and the bare name a default interface's operation is also offered
under (`use { match_ }`) still take a trailing `_`.

## Known gaps

- An associated type cannot take a name from
  [the keyword list](./spec-lexical.md#keywords), so `Self::match` and
  `T: Tr<match = i32>` are errors.
- A `use` cannot name a member by a keyword, so `Gate::{if as when}` is an
  error and `Gate::if` is reached only through `Gate`.
