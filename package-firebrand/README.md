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
holds it ranks first. With `--exact`, only those are printed.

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

The last segment is the declaration's name. The one before it names the owner
when it starts with a capital: the type an `impl` names (either side of
`impl Trait for Type`), or a trait, interface or resource. A symbol without an
owner names only top-level declarations. Each remaining segment must name a
directory or the file of the declaration's path, in order. `-` reads as `_`, a
`wado-lang:<name>` module is the `package-<name>` directory, and `crate`,
`self` and `super` match anywhere. A symbol that names nothing prints the
nearest matches of the free-text search instead, after a line on standard
error saying so.

Each hit is one line: the path and line, the owner in brackets, the signature,
and the first line of the doc comment.

```text
wado-compiler/lib/core/collections/hashmap.wado:457: [impl<V: Ref> HashMap<String, V>] pub fn get_ref_str<S: AsStrSlice>(&self, key: S) -> Option<&V>  // Returns a reference to the value stored under text equal to `key`.
```

The paths default to the current directory. Firebrand reads the files Git
tracks or would track under them, less those `.gitattributes` marks
`linguist-generated`. It also leaves out the compiler's e2e fixtures and
Gale's generated tests, which are test programs rather than code to call;
`--all` keeps them. A Rust item under `#[test]` or `#[cfg(test)]` and a Wado
`test` block are left out.

## Cache

Parsing every file takes most of a cold run, so Firebrand keeps each file's
declarations in `--cache` (by default `scratchpad/firebrand-cache.json`). A file
whose size and modification time are unchanged is not parsed again.
