---
name: documentation
description: "Applies to writing or editing any doc, comment, AGENTS.md, skill or Markdown (.md) file. Read this skill every time, rather than relying on memory of it."
---

# Documentation

The goal is text a reader understands on the first pass. Everything below
serves that.

## Prose

- Clear, simple English. One idea per sentence. The plain statement first, the
  reason for it after.
- A paragraph's first sentence states its one most important topic, simply, and
  nothing else. The rest of the paragraph supports it.
- Three habits make a reader decode instead of read: a second clause hung off a
  dash, an abstract noun standing where a verb would do, and the clever phrasing
  of a point arriving before the obvious one. Undo each where you find it.
- Cutting narration and redundancy is one way to get there. It is not the point.
  A passage that came out shorter and harder to follow has failed.

## Content

- Correct and fresh.
- Text states what is, never how it came to be written: who asked for it, which
  review or incident prompted it, what it replaced, or that it was changed.
- A doc states no implementation detail outside a WEP. It goes stale, and a
  reader that far from the code has no way to notice. Architecture is not
  implementation detail: the parts, what each is responsible for, and how they
  connect.
- Cutting cuts words, never a fact. A clause naming a pass, a type, a literal, a
  condition, an exception, a measurement, a name to grep for, or the bug behind
  the code is a fact, not detail.
- Before removing a passage, grep for what links to it.
- An issue or pull request in another repository is written fully qualified,
  `org/repo#num`. A bare `#num` means this repository.

## Numbers

- A measured figure belongs in the table that holds its measurement, not in
  prose beside it: the table gets refreshed and the prose does not.
- A table whose refresh you cannot see is a reason to find how it was measured,
  not to delete it. Name the command beside the table; deleting a measurement
  loses a fact.
- Name the shape to grep for, not how many sites there are. A count goes stale
  with the next site.

## Markdown

- Keep a document simple and MECE.
- Do not use `**...**` (bold) for sub-sections. Use Markdown sections instead.
- Use a Markdown checklist for TODOs (`- [ ] ...`) and what's done (`- [x] ...`).
- A gap in a `TODO.md` states the behaviour that is missing and what it admits,
  not how to close it: a written diagnosis anchors whoever comes next to what
  its writer saw. A planned item says what finishing it means. A finished entry
  leaves the file.
- A code block runs on its own: every name it uses is defined in it, and every
  command and path is real. Run only a block without side effects to check it.
- Run `mise run format` after editing.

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
  fences a principle against a reading broader than intended, and one that
  agents are seen to break although they could deduce it.
- State the rule, never an example of it. An LLM takes the example for the
  rule's whole extent and stops thinking past it.
- A skill's description names what it applies to and says to read the skill
  rather than rely on memory, and holds none of its rules. An agent that finds
  rules in a description acts on them and never loads the skill.
