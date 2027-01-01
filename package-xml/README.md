# XML

`wado-lang:xml` reads XML 1.0 with namespaces, as a tree or as a run of events.

## As a Tree

<!-- {"source": "./tests/readme_tree_test.wado"} -->

```wado
use { Document } from "wado-lang:xml";

global ATOM: String = "http://www.w3.org/2005/Atom";

test {
    let doc = Document::parse(
        "<feed xmlns='http://www.w3.org/2005/Atom'>
           <entry><title>Cats &amp; dogs</title><link href='/1'/></entry>
           <entry><title>Birds</title></entry>
         </feed>",
    ).unwrap();

    let entries = doc.root().elements_named(ATOM, "entry").collect();
    assert entries.len() == 2;
    assert entries[0].element(ATOM, "title").unwrap().text() == "Cats & dogs";
    // An attribute without a prefix has no namespace.
    assert entries[0].element(ATOM, "link").unwrap().attribute("href").unwrap() == "/1";
}
```

A name is a namespace and a local part, and the prefix a document happens to
use does not matter. An empty namespace is none.

`children` gives every node: elements, text, comments and processing
instructions. References are replaced in the text and CDATA sections are part of
it, so no two text nodes are neighbours.

## As Events

<!-- {"source": "./tests/readme_events_test.wado"} -->

```wado
use { Reader } from "wado-lang:xml";

test {
    let mut reader = Reader::new("<list><item>1</item><item>2</item></list>").unwrap();
    let mut items = 0;
    for let event of reader {
        if let StartElement(e) = event.unwrap() && e.name.local == "item" {
            items += 1;
        }
    }
    assert items == 2;
}
```

`Reader` makes no tree. It still holds the whole text of the document.

## Errors

<!-- {"source": "./tests/readme_error_test.wado"} -->

```wado
use { Document } from "wado-lang:xml";

test {
    let Err(e) = Document::parse("<a>\n  <b></a>") else {
        panic("accepted");
    };
    assert `${e}` == "2:8: expected `</b>`, not `</a>`";
}
```

Reading ends at the first error, as the specification asks. There is no mode
that guesses what a malformed document meant, so this is no parser for HTML.

## Bytes

`Document::parse` and `Reader::new` take text. `Document::parse_bytes` and
`Reader::from_bytes` take bytes and find the encoding from the byte order mark
and the XML declaration: UTF-8, UTF-16, US-ASCII or ISO-8859-1. Where something
else gives the encoding, such as an HTTP header, decode the bytes by it and pass
the text.

## Documents from Strangers

Nothing outside the document is ever read: no external entity, no external DTD.
Nor is a parameter entity. A reference to an entity that was not read becomes a
`SkippedEntity`, and one in an attribute is an error.

What the internal DTD declares does count: entities are replaced, and default
attributes are supplied. Together they may add 10,000,000 bytes to a document,
or as many as `Options::max_expansion` says, before it is refused.

## Conformance

The package is a non-validating processor of
[XML 1.0 (Fifth Edition)](https://www.w3.org/TR/xml/) and
[Namespaces in XML 1.0 (Third Edition)](https://www.w3.org/TR/xml-names/). It
checks that a document is well-formed, not that it is valid against its DTD.
`Options { namespaces: false }` reads a document that uses colons some other
way.
