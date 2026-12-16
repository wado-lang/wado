# wado

The Wado language as a package: `assets/grammar/Wado.g4`, the grammar of
Wado's whole syntax, and a parser [Gale](../package-gale) generates from it at
build time. A consumer depends on no Gale runtime.

## Library

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { parse } from "wado-lang:wado";

test {
    let result = parse(&"fn main() { let x = 1; }");
    assert result.ok();
}
```

- `parse(src) -> ParseResult` — Gale's resilient parse result (`.ok()`,
  `.diagnostics`).
- `diagnose(src) -> List<String>` — each syntax error rendered as a message;
  empty when `src` parses. The component's export.

## The Grammar

The package exports `assets/grammar/Wado.g4`, so a Kiln clause in another
package can generate its own parser from it, with its own options and inputs:

```text
use { highlight } from "wado-lang:wado/assets/grammar/Wado.g4"
    with {
        generator: {
            module: "wado-lang:gale",
            inputs: [{ path: "../assets/grammar/Wado.highlights.scm", type: "tree-sitter-highlights" }],
        },
    };
```

[`package-gale-highlight-wado`](../package-gale-highlight-wado) is built this
way.

## Held to the Compiler

`Wado.g4` states Wado's whole syntax, and `mise run check-grammar` holds it to
what `wado-compiler` parses.
