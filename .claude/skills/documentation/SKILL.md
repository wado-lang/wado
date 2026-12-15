---
name: documentation
description: "The rules for what docs and comments say, wherever they are: why rather than what, no implementation detail outside a WEP, nothing an agent can deduce, no example in a general rule. Read before writing or editing any doc, comment, AGENTS.md or skill. Markdown's form is the `markdown` skill's."
---

# Documentation

Write all documentation and comments in clear, simple English.

## Content

- A doc states no implementation detail outside a WEP. It goes stale, and a
  reader that far from the code has no way to notice.
- Cutting a doc or a comment cuts words, never a fact. A clause naming a pass, a
  type, a literal, a condition, an exception, a measurement, a name to grep for,
  or the bug behind the code is a fact, not detail.
- Before removing a passage, grep for what links to it.
- A code block runs on its own: every name it uses is defined in it, and every
  command and path is real. Run only a block without side effects to check it.
- An issue or pull request in another repository is written fully qualified,
  `org/repo#num`. A bare `#num` means this repository.
- No wall-clock seconds. This machine is the fastest one, so write the ratio.

## Comments

- Write one only for what the code cannot say, and make it say why: why this
  way, a tradeoff, a constraint, a spec or bug reference.
- Make the code say what it can: rename and decompose until the comment is
  redundant, then delete it.
- State an invariant as an assertion, not a comment. An assert is checked; a
  comment goes stale.
- A comment cites no process document (an `AGENTS.md`, a `TODO.md`, a skill, a
  dead-ends log): those move, and the pointer dangles.
- A contract message is written only for what the condition cannot say, phrased
  as what must hold.

## Text for Agents

This covers an instruction file (an `AGENTS.md`, a skill) and every doc or
comment written for an AI agent to act on.

- Cut what can be deduced from a fact or a principle already stated, in the
  file or in the root `AGENTS.md`, and what is common knowledge. The agent
  deduces it, and the detail dilutes the rules that matter. Keep a rule that
  fences a principle against a reading broader than intended.
- State the rule, never an example of it or the incident behind it. An LLM takes
  the example for the rule's whole extent and stops thinking past it.
