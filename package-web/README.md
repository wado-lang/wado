# web — Web Platform Bindings for Wado

`wado-lang:web` binds the browser's DOM to Wado. The bindings are generated
from WebIDL, so a DOM type is a Wado resource and a DOM method is a method on
it.

<!-- {"source": "./tests/readme_run_test.wado"} -->

```wado
use { Dom, SurfaceDom } from "wado-lang:web";
use { Command } from "wasi:cli";

export(Command::run) fn run() with Dom {
    let doc = Dom::document();
    let el = doc.create_element("div");
    el.set_id("app");
    doc.body().unwrap().append_child(el);
}
```

A DOM method overloaded in WebIDL is one Wado method per overload, named by the
arguments that tell it apart: `scroll_with_options(options)` and
`scroll_with_x_y(x, y)`. A name leaves out the arguments every overload shares,
so the overload with no others keeps the bare name: `alert()` beside
`alert_with_message(message)`, and `set_range_text(replacement)` beside
`set_range_text_with_start_end_selection_mode(…)`. Where no overload does,
calling the bare name is an error that names the overloads.

A DOM object reaches the program as a reference the collector follows, which the
Component Model cannot carry. The DOM calls are therefore imports of the
component's main module, not of the component, and the component fills them
with traps. In a browser, `glue/dom.js` answers them from the page's own DOM:
the released-jco transpile (`tools/jco/transpile-released.mjs`) writes a
loader that puts the glue in the traps' place. `example/web-browser` runs one
program that way.

Under `wado run`, `wado test` and `wado serve` the traps stay, so the program
instantiates anywhere, and `SurfaceDom` answers the calls instead:

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Dom, SurfaceDom } from "wado-lang:web";

fn app() with Dom {
    let doc = Dom::document();
    let h1 = doc.create_element("h1");
    h1.set_id("title");
    h1.append_child(doc.create_text_node("Hello"));
    doc.body().unwrap().append_child(h1);
}

test "the app renders a heading" {
    let mut dom = SurfaceDom::new();
    with &mut dom do {
        app();
        let h1 = Dom::document().get_element_by_id("title").unwrap();
        assert h1.text_content() == Option::Some("Hello");
    };
}
```

`SurfaceDom` is the DOM's API surface with no browser engine behind it: no
layout, style or scripting. It holds a tree, text, attributes, an input's value
and the document's title. A call it does not answer traps, and so does a call
the DOM standard throws from, such as an insertion it rejects
(`HierarchyRequestError`) or an invalid name (`InvalidCharacterError`).

A server renders a page by serializing it. `dom.to_html()` gives the whole
document, doctype included, and `Element::get_html` an element's children. Both
follow the HTML standard's serialization. `example/web-ssr` prints a page with
`wado run` and serves it with `wado serve`.

See [WEP: The Web Interface for Wado](../docs/wep-2026-04-01-web.md) for the
design, and [TODO.md](./TODO.md) for the work ahead.
