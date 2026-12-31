---
name: wado-package-naming
description: "Applies to choosing or changing the name of a package, and to proposing a new package. Read this skill every time, rather than relying on memory of it."
---

# Naming a Wado Package

Propose the name and its reason, and let the user choose.

- A package that faithfully implements a standard and has no value of its own
  takes the standard's name.
- Where the standard is itself close to being software, as Protocol Buffers is,
  the package avoids a plain name that reads as the official one.
- A package with value of its own, in its architecture for instance, or one that
  does not aim at full compatibility, takes a proper name.
- A proper name relates to one of the four classical elements: earth, water, air
  and fire.
- A package that implements a cryptographic computation starts with `crypto-`. A
  package that only uses one does not.
