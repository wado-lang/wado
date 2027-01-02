# kite Design

[The README](../README.md) says how to use Kite. This file says why it works as
it does, and [`TODO.md`](../TODO.md) lists what it cannot do yet.

## The Text Comes From HTML

arXiv makes an HTML version of a paper from its TeX with LaTeXML. That version
says what each part is: a section, a theorem, a table cell. It also holds the TeX
of every formula. A PDF holds only where each letter goes, so its formulas and
tables must be guessed.

LaTeXML's class names carry the meaning, and Kite reads those. An element it does
not know gives its text.

## Sections, by the Page's Own Ids

A whole paper would fill much of a model's context. So `read` gives an outline
with lengths, and the model chooses.

A section is named by its id in the page, such as `S3.SS2`. A paper's own numbers
would not do: an appendix, the references and the acknowledgements may have none,
and two sections may have one title.

The paper is written as one Markdown text, and a section is a range of it. A
section thus holds those below it, and asking for a part never changes its text.

## Search Takes Conditions, Not arXiv's Query Language

The API's language has field prefixes, operators and a date range of its own. A
mistake in it does not fail; it finds other papers. Each condition is therefore an
argument with a type, and Kite writes the query.

The words are structured too, and no string has a syntax of its own: no quotes, no
`OR`, no `-`. A syntax in a string is a second language to get wrong in silence. A
condition has `allOf`, `anyOf` and `noneOf`, and `in` for the place. All conditions
must hold, and none holds another. So a search can ask for several sets of
synonyms at once, and the schema stays flat. What it cannot ask, such as "A and B,
or C", takes two searches.

## arXiv's Pace

arXiv asks for a pace, and the server must keep it, since a model sends several
calls at once. One request goes at a time, and the next waits for it to end and
for the gap to pass.

A waiting call reserves nothing, since a turn kept for a client that has left would
hold up everyone behind it. It gives up where its turn would come more than 20
seconds after the call, but never gives up a turn it need not wait for.

arXiv may refuse a request that was sent in time. Such a call takes another turn
if one comes before it gives up. The pace slows with each refusal in a row, and is
back to normal after one answer.

arXiv may redirect a request to another place on the same site. Following that is
one more request, so it takes a turn of its own, within the same 20 seconds. Kite
therefore follows redirects itself and does not leave them to the HTTP client. A
redirect to another site, or one whose turn would come too late, is an error that
names the place. Of two redirects in a row, the second of a paper's page always
comes too late.

An instance keeps its pace from one request to the next. On Cloudflare, requests
go to many instances in many places, which cannot see each other. So there one
Durable Object serves them all, and spaces the requests in the instances' place. It
does not know which call a request belongs to, so there each redirect may wait as
long as the first request did. The object also keeps each paper's page for a day, so
an id without a version may give the version of the day before.
