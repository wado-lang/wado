# Wadopoet Development Guide

Wadopoet builds generated Wado source, and holds the reserved vocabulary a
minted name must avoid. The `wado-package-standard` skill says where each kind
of file goes. [README.md](./README.md) is the API. `src/vocabulary.wado` is
generated from the compiler: regenerate it with
`mise run update-wadopoet-vocabulary`.

## Round Trips

`tests/wadopoet_test.wado` has a `printed` helper. It wraps a body in a `run()`
that may call `print`, evaluates it, asserts it exited with 0, and returns
what it printed. A test of what Wadopoet writes builds a body that prints the
values it wrote, and asserts that `printed` gives back the values themselves.

When a body holds a template, write the body as a `"..."` literal. Written as a
template of the test's own, its `${...}` would be filled in by the test.
