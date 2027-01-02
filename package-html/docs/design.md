# html Design

[The README](../README.md) says how to use the package. This file says why it is
built this way, and [`TODO.md`](../TODO.md) lists what it cannot do yet.

## The Standard's Algorithm, Step by Step

Pages on the web depend on how browsers repair broken markup, and the HTML
Standard defines that repair as an algorithm rather than a grammar. The package
follows the algorithm as it is written: one method for each insertion mode, and
the same stack and lists. A change to the Standard then has one place to go, and
the tests of web-platform-tests judge the result.

A reading never fails, since the algorithm gives every text a tree. So `parse`
returns a `Document` and not a `Result`.

## Scripting Is Disabled

The tree is the one a browser makes with scripting disabled, because nothing
here runs a script. It shows in `noscript`, whose content is read as markup.

## Building and Reading Are Apart

The algorithm moves nodes it has already placed, so the builder links nodes by
their indices in one list, and moving one changes a few links.

A page never changes once it is read. The public types are views into the one
list, and a copy of a `Document` or an `Element` shares it. The cost is that
there is no way to edit a tree.

## Names Are Exact

The names of elements and attributes are compared as they are, here as in the
code of a caller that compares `name()` itself. HTML's are in lower case, which
the tokenizer sees to. `Element::parse` and `attribute` therefore take a name in
lower case too. Folding the case of an argument would hide a wrong name in one
call and not in the comparison beside it.

## The Bounds

A page may come from anyone, and the algorithm by itself lets a short page cost
much more than its length. Each bound closes one way to do so:

- Many rules search the open elements, so each tag could cost as much as the page
  is deep. At most 512 elements are open at a time. The oldest one that no
  insertion mode is for is forgotten first, so a table in a deep page still reads
  as a table.
- Each block may open again every formatting element left unclosed. The list of
  those holds at most 512, and how many are opened again in all is bounded by
  the length of the page.
- Each attribute of an element is compared with the others, to drop one given
  twice. An element keeps its first 512.

The Standard allows for the first: "practical concerns will likely force user
agents to impose nesting depth constraints" (§ 13.2.6).

What is nested too deep goes beside the element that would hold it. Dropping it
would lose text, and refusing the page would make `parse` fail. Placed so, the
text stays whole and in the order of the page.
