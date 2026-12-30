# Re — Linear-Time Regular Expressions for Wado

`wado-lang:re` matches ECMA-262 patterns, read as the `u` flag reads them, in
time linear in the input for every pattern. Lookahead and lookbehind match,
with the groups inside them. Backreferences are refused, since no linear-time
engine can run them.
[`docs/design.md`](./docs/design.md) holds the design, and
[`TODO.md`](./TODO.md) what Re cannot do yet.

## Writing a Pattern

`re` takes a pattern as written, and `rex` is Perl's `/x`: outside a character
class it ignores whitespace, and `#` starts a comment to the end of the line.
Write either as a raw template, ``re#`…`#``, so each backslash reaches the
pattern as written. `Regex::new` builds one at run time and returns a malformed
pattern as an `Err`; the tags panic on one.

<!-- {"source": "./tests/readme_tags_test.wado"} -->

```wado
use { re, rex, Regex } from "wado-lang:re";

global DATE: Regex = re#`(?<y>\d{4})-(?<m>\d{2})-(?<d>\d{2})`#;

global FLOAT: Regex = rex#`
    ^ [+-]?
    ( \d+ (\.\d*)? | \.\d+ )   # mantissa
    ( [eE] [+-]? \d+ )?        # exponent
    $
`#;

fn year(text: String) -> Option<String> {
    let caps = DATE.captures(text)?;
    return Some(caps["y"]?.as_str().to_string());
}
```

A hole holding text matches that text literally, so text from a user cannot
inject syntax. A hole holding a `Regex` is spliced in as a non-capturing group,
and its own groups keep capturing.

<!-- {"source": "./tests/readme_holes_test.wado"} -->

```wado
use { re } from "wado-lang:re";

test {
    let word = re#`\w+`#;
    let prefix = "Re: [draft]";
    let greeting = re#`^${prefix}: ${word}$`#;  // `prefix` matches as plain text
    assert greeting.is_match("Re: [draft]: hello");
    assert !greeting.is_match("Re: d: hello");
}
```

The modifiers `(?ims-ims:…)` set `i`, `m` and `s` for a group, since a tag
takes no flag argument. `\p{…}` reads its properties from `core:icu`.

A pattern compiles to at most 1,000,000 instructions, so that one read at run
time cannot spend unbounded memory. `-D re.max_program=…` sets that bound.

## Searching

The text is any `AsStrSlice`, and a match is a `StrSlice` over it, so neither
copies. Offsets count bytes.

- `is_match`, `find` and `captures` answer the leftmost match.
- `find_from` and `captures_from` answer the leftmost at or after a byte offset.
  `find_at` and `captures_at` answer the one that starts at that offset, and no
  other. The text before the offset is still read as context by both.
- `longest_at` answers the longest match that starts at an offset, where the
  others answer the one ECMA-262 prefers: `a|ab` over `ab` is `ab` to it, and
  `a` to them.
- `find_iter` and `captures_iter` find each match left to right, and skip an
  empty match where the previous one ended.
- `replace` and `replace_all` call a function with the `Captures` of each match,
  and insert what it returns as it is.
- `split` yields one more piece than there are matches, so the pieces and the
  matches between them spell the text again. `splitn` stops at `n` pieces, the
  last holding the rest.

A `Match` answers `start()`, `end()` and `as_str()`, and the text around it as
`before()` and `after()`. `Captures::expand` fills in a template as ECMA-262's
`GetSubstitution` does: `$1` and `$<name>` are groups, `$&` the match, `` $` ``
and `$'` the text before and after it, and `$$` a `$`.

<!-- {"source": "./tests/readme_replace_test.wado"} -->

```wado
use { re } from "wado-lang:re";

test {
    let range = re#`(\d+)-(\d+)`#;
    assert range.replace_all("1-2 3-4", &|_| "$1") == "$1 $1";
    assert range.replace_all("1-2 3-4", &|caps| caps.expand("$2-$1")) == "2-1 4-3";
}
```

### Scanning Tokens

`scan` yields the `Captures` of each match, every one starting where the last
ended. It skips no text: it stops where nothing matches, or where the match is
empty, as `\d*|[a-z]+` is before a letter. After the loop,
`pos()` says where that is, and `rest()` is the text from there.

<!-- {"source": "./tests/readme_scan_test.wado"} -->

```wado
use { rex, Regex } from "wado-lang:re";

global TOKEN: Regex = rex#`
    (?<num>\d+) | (?<ident>[a-z]\w*) | (?<op>[-+*/()]) | \s+
`#;

/// The names and numbers of `source`, or the offset where no token starts.
fn words(source: String) -> Result<List<String>, i32> {
    let mut found: List<String> = [];
    let mut tokens = TOKEN.scan(source);
    for let caps of tokens {
        if let Some(m) = caps["num"] {
            found.push(`number ${m.as_str()}`);
        } else if let Some(m) = caps["ident"] {
            found.push(`name ${m.as_str()}`);
        }
    }
    if !tokens.rest().is_empty() {
        return Err(tokens.pos());
    }
    return Ok(found);
}
```

A lexer that changes its rules partway, such as inside a string literal, calls
`captures_at` with the expression of the moment instead.

## Checking a Pattern's Syntax

`validate_ecma262_syntax` accepts every pattern the `u` flag reads, including
those Re cannot match, as JSON Schema's `regex` format asks.
