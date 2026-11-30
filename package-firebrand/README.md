# Firebrand

Firebrand searches the declarations of Rust and Wado code by what they are,
not by the text around them. A coding agent calls it where it would grep for a
function it cannot name yet. It reads each declaration's name, owner,
signature and doc comment, ranks them against the query, and prints only the
best few, one line each.

## Usage

```sh
wado run package-firebrand/src/main.wado -- [--exact] [--limit N] [--all] [--cache FILE] <query> [path…]
```

The query is free text. Its words match a declaration's name, the `impl`,
trait, interface or resource it belongs to, the identifiers of its signature,
and its doc comment. A word matches by its stem (`parsing` finds `parse`), by
prefix, by containment or by one edit, and a rare word weighs more than a
common one.

A query that also spells a signature's punctuation (`(`, `->`, `&`, `<`, `:`)
is a pattern as well. A signature holds the pattern when it has the pattern's
tokens in order, gaps allowed, and `_` matches any one token. A signature that
holds it ranks first. With `--exact`, only those are printed, and a query
without that punctuation is refused.

```sh
wado run package-firebrand/src/main.wado -- "hashmap get by view"
wado run package-firebrand/src/main.wado -- --exact "-> Option<&V>" wado-compiler/lib
```

### Symbols

A query that is one symbol prints exactly the declarations it names. Firebrand
reads three spellings of one:

| Spelling                                                      | Example                                                            |
| ------------------------------------------------------------- | ------------------------------------------------------------------ |
| `Owner::name` or `Owner.name`                                 | `HashMap::get_ref_str`                                             |
| A Rust path                                                   | `wado_compiler::type_table::TypeTable::find_builtin_array`         |
| A Wado module and member, as `wado query --symbol` takes them | `core:cbor#CborDeserializer.peek_byte`, `./example/hello.wado#run` |

The last segment is the declaration's name. The one before it names the owner:
the type an `impl` names (either side of `impl Trait for Type`, and `f64` in
`impl f64`), or a trait, interface or resource. In a path that segment may
instead be the last module segment, so `type_table::find` names a top-level
function. A symbol without an owner names only top-level declarations. Each
remaining segment must name a directory or the file of the declaration's path,
or an inline `mod` around it, in order. `-` reads as `_`, a `wado-lang:<name>` module is the `package-<name>`
directory, and `crate`, `self` and `super` match anywhere.

A symbol prints at most `--limit` declarations, saying on standard error how
many more it names. One that names nothing prints the nearest matches of the
free-text search instead, after a line on standard error saying so.

Each hit is one line: the path and line, the owner in brackets, the signature,
and the first line of the doc comment.

```text
wado-compiler/lib/core/collections/hashmap.wado:457: [impl<V: Ref> HashMap<String, V>] pub fn get_ref_str<S: AsStrSlice>(&self, key: S) -> Option<&V>  // Returns a reference to the value stored under text equal to `key`.
```

The paths default to the current directory. Firebrand reads the files Git
tracks or would track under them, generated ones included: `wasi:*` and the
DOM bindings are code to call. It leaves test code out, which `--all` keeps: a
file under a `tests` directory, a `tests.rs` or a `*_test.wado`; a Rust item
under `#[test]`, a harness's test attribute, or a `cfg` that holds only under
test. A declaration inside a function's body or a Wado `test` block is local to
it and never listed.

## Cache

Parsing every file takes most of a cold run, so Firebrand keeps each file's
declarations in `--cache` (by default `scratchpad/firebrand-cache.json`). A file
whose size and modification time are unchanged is not parsed again. The cache
is stamped with a digest of the extraction's sources and the grammars, so a
change to either drops it whole.
