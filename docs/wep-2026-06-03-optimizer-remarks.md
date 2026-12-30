# WEP: Optimizer Remarks for Missed Optimizations

## Context

"AI Coding Agents Need Better Compiler Remarks" (Deo, Campanoni and McMichen,
[arXiv:2604.13927](https://arxiv.org/abs/2604.13927), 2026) argues that a
compiler's optimization remarks should be written for the coding agent that
reads them. Such an agent speeds a program up by refactoring its source until
the compiler's own optimizations apply. It is limited by what the compiler tells
it, because remarks were designed for human intuition and are vague and lossy.

The paper asks for remarks that are:

- Insightful: they say why an optimization failed. That also lets the agent tell
  a genuine hazard from a conservative approximation by the compiler.
- Prescriptive: they say where to change the source, and how.

It measured this on the 151 loops of the TSVC auto-vectorization suite, with one
7B model and one attempt per trial:

- Adding Clang's remarks raised the success rate from 0.80% to 2.68%, and adding
  Intel's from 2.38% to 6.95%, at temperature 0.8.
- The gain depends on the remark. Naming an output dependence added 26 points,
  while some vague remarks lowered the rate. Clang's `NonReductionValue` often led
  the agent to break the program's logic to satisfy it.
- Hand-written remarks that name both accesses of a dependence, with their
  locations and a suggested change, added up to 45 points for a write after a
  read and up to 59 for a read after a write. For a write after a write they
  added at most 9, so naming the dependence is not always enough.

Someone working on the compiler reads for another purpose: to learn what a pass
decided and what it missed. The paper does not discuss that reader.

## Decision

Wado adopts the paper's position. A remark is written for whoever writes the
program, a coding agent first of all. It says where in the source a cost
survives optimization or a marker does not hold, why, and what to change where a
change is known. A mistake in how a build is run, such as a profile left out of
date, is not about how the program is written, so it is a warning.

A vague remark is worse than none, so a finding whose cause the compiler cannot
name is not a remark.

What the compiler reports about its own work, for whoever develops it, is a
developer trace. It is a separate kind of output with a name of its own, and is
never shown as a remark.

[Remarks](./spec-diagnostics.md#remarks) in the specification lists the remarks,
and [the compiler guide](./compiler.md#output) says where each kind of output
goes.

## Known gaps

- A remark on a surviving copy says why only for a destructuring assignment.
  Any other names the copied type and the place alone.
- No remark suggests a change to the source, except that a needless `vouched`
  implies removing it.
- The remark on a contradicted rare path is not limited to the package being
  compiled.
- A struct or tuple that stays allocated on the heap gets no remark.
- Two marked calls whose checks the optimizer removes only with each other's
  facts both get the needless-`vouched` remark, while a build without either
  marker keeps one of the two checks.
