# TODO

- [ ] Read bytes: find the encoding as § 13.2.3 of the HTML Standard says, from
  the byte order mark, the `meta` element and what the caller knows.
- [ ] Write HTML: nothing here turns a tree back into markup.
- [ ] Find elements by a CSS selector.
- [ ] Report parse errors, with their places.
- [ ] Make a shadow root of a `template` with a `shadowrootmode`, and put the
  contents of one with a `for` where it names.
- [ ] Run under a script: with scripting enabled, `noscript` holds text, and a
  script may write into the page that is being read.
