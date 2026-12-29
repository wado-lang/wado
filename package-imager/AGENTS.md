# Imager Development Guide

Imager decodes image files into memory, and encodes PNG. The
`wado-package-standard` skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`TODO.md`](./TODO.md) — the kinds of file it does not decode yet.
- [`tests/images/README.md`](./tests/images/README.md) — where each test file
  comes from.

## Rules

- No file may make a decoder panic. A file that breaks its format, or is of a
  kind that is not supported, is an `ImageError`. An assertion or a contract
  states only what the package's own code owes.
- A header may state any size. Check what it states against the caller's limit
  before allocating it, the image and everything else whose size the header
  sets, and give `TooLarge` past it. After a change to what a decoder holds in
  memory, decode an image of `DEFAULT_MAX_BYTES` and see that it fits.
- A decoder writes each sample through `to_sample`, so it answers in 8 and in 16
  bits.
- The rules come from the specification each module names, and a comment quotes
  the sentence. A decoder in another language may be run as an oracle, never
  read.

## Architecture

Each format has a module, and the larger ones a few beside it. `lib` tells the
formats apart and calls one. They share the image itself, the numbers a file
stores, and the planes a chroma is widened from.

A reader answers `Option` where the file can only be damaged, and `Result` where
it can also be too large, or of a kind that is not supported.

`tests/damage_test.wado` decodes files damaged at random. After a change to a
decoder, run it longer, as its comment says.
