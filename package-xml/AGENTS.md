# xml

XML 1.0 and Namespaces in XML 1.0 for Wado: a non-validating processor that
reads a document as events or as a tree. The `wado-package-standard` skill says
where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`TODO.md`](./TODO.md) — open work.

## Sources

The rules come from the specifications: [XML 1.0 (Fifth
Edition)](https://www.w3.org/TR/xml/) and [Namespaces in XML 1.0 (Third
Edition)](https://www.w3.org/TR/xml-names/). No parser's source is read.

Compliance comes first. Where the specifications leave a non-validating
processor a choice, it reads nothing outside the document entity.

## Conformance Suite

`mise run suite-xml` fetches the W3C's XML Conformance Test Suite into
`target/` and holds the package to it. Run it after every change to `src/`: CI
does not. The suite may not be handed on in another form, so nothing of it is
committed, and no test here is copied from it.

## Architecture

- Decoding turns bytes into text, and normalization makes its line breaks and
  refuses the characters XML does not allow. Everything after reads only text
  that passed both.
- A cursor reads the syntax every part of a document shares.
- The document type declaration is read into the entities and the attribute
  rules that the rest of the document needs.
- The reader makes events. An entity's replacement text is read by the same code
  as the document, which waits for it.
- The tree is built from the events alone.

Input is not trusted. What a document can make grow past its own size is
charged to one budget, and nothing recurses as deep as a document nests.
