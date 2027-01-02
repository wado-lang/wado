# HTML

`wado-lang:html` reads HTML into a tree, the same one a browser makes of it.

<!-- {"source": "./tests/readme_page_test.wado"} -->

```wado
use { Document } from "wado-lang:html";

test {
    let page = Document::parse(
        "<!DOCTYPE html>
         <title>Cats &amp; dogs</title>
         <ul class='big list'>
           <li><a href=/1>Cats</a>
           <li><a href=/2>Dogs</a>
         </ul>",
    );

    let title = page.root().descendants().find(&|e| e.name() == "title").unwrap();
    assert title.text() == "Cats & dogs";

    let list = page.root().descendants().find(&|e| e.has_class("list")).unwrap();
    let links = list.descendants().filter(|e| e.name() == "a").collect();
    assert links.len() == 2;
    assert links[1].attribute("href").unwrap() == "/2";
}
```

There are no errors: the HTML Standard gives every text a tree. Tags the page
leaves out are filled in, so there is always an `html` element, and misnested
ones are put right.

[`docs/design.md`](./docs/design.md) says why the package is built this way, and
[`TODO.md`](./TODO.md) lists what it cannot do yet.

## The Tree

`children` gives every node of an element: elements, text, comments and
processing instructions. `elements` gives the elements alone, and `descendants`
the elements at any depth. `text` joins all the text inside, that of a `script`
or a `style` included.

Names are in lower case, however the page writes them. SVG and MathML keep the
few names they write otherwise, such as `viewBox`, and `namespace` tells their
elements from those of HTML. An attribute's prefix is part of its name, as in
`xlink:href`.

A `template` has no children. What the page writes in it is its `contents`,
which neither `descendants` nor `text` goes into.

## Fragments

<!-- {"source": "./tests/readme_fragment_test.wado"} -->

```wado
use { Element } from "wado-lang:html";

test {
    let row = Element::parse("<td>1<td>2", "tr");
    assert row.elements().count() == 2;

    // There is no cell outside a table.
    let block = Element::parse("<td>1<td>2");
    assert block.elements().count() == 0;
    assert block.text() == "12";
}
```

`Element::parse` reads a text as the content of an element, as a script does
when it sets `innerHTML`. The element is a `div` unless you name another.

## Bytes

`Document::parse` takes text. Decode the bytes of a page first, by the encoding
its HTTP header or its `meta` element names.

## Pages from Strangers

Reading takes time and memory in proportion to the length of the page, whatever
it holds. To keep it so, three things stop at 512: the elements open at one
time, the formatting elements remembered to be opened again, and the attributes
of an element. What is nested deeper goes beside the element that would hold it,
in the order of the page.

## Conformance

The package follows the parsing algorithm of the
[HTML Standard](https://html.spec.whatwg.org/multipage/parsing.html) with
scripting disabled, so what is in a `noscript` is read as markup. It passes the
tree construction tests of web-platform-tests and the tokenizer tests of
html5lib.

Two things that the Standard makes of markup are left out: a `template` with a
`shadowrootmode` or a `for` attribute is a template like any other, and a
`selectedcontent` element stays as the page writes it.
