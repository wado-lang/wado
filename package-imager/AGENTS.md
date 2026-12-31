# Imager Development Guide

Imager decodes image files into memory, and encodes PNG. The
`wado-package-standard` skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`TODO.md`](./TODO.md) — the kinds of file it does not decode yet.
- [`tests/images/README.md`](./tests/images/README.md) — where each test file
  comes from.

## Rules

- Imager accepts malicious input. It answers with an `ImageError`, never with a
  panic or a hang. An assertion or a contract states only what the package's own
  code owes.
- Read each field of a file through `Reader`, which checks that it is there.
  Take bytes by their place only from what is already known to be long enough,
  such as a row of samples.
- A few bytes may ask for any amount of memory. Decoding one file has one
  `Budget`, which sums what is held at a time. Count in it everything whose size
  the file sets, before allocating it: the image as a `Canvas`, and what is beside
  it with `hold`. The limit is a guide to what a decoder holds, not an exact
  count. After a change to what a decoder holds in memory, decode an image of
  `DEFAULT_MAX_BYTES` and see that it fits.
- A few bytes may ask for any amount of time. A step costs what it reads of the
  file or writes of the image. Where a step may cost more, `spend` it from the
  `Budget` first, and take a view where a copy would be of all the file.
- A decoder draws on a `Raster<S>`, whose depth `is_deep` decides from what the
  file states, and `finished` makes the public `Image` of it. It writes each
  sample through `to_sample` where the file's have another range.
- The rules come from the specification each module names, and a comment quotes
  the sentence. A decoder in another language may be run as an oracle, never
  read.

## Architecture

Each format has a module, and the larger ones a few beside it. The module knows
the signature of its files, and `lib` asks each and calls one. They share the
image itself, the numbers a file stores, the planes a chroma is widened from, and
the orientation an image is turned by, which Exif states in the fields of a TIFF.

What reads through a `Reader` or draws on the `Budget` answers `Result`. The
decoders of bits and of compressed data answer `Option`, as their input can only
be damaged.

`tests/limit_test.wado` and `tests/time_test.wado` hold the files made to use up
memory and time. `tests/damage_test.wado` decodes files damaged at random. After
a change to a decoder, run it longer, as its comment says.
