---
name: decision-models
description: "What a decision model (TypeSafe's Jev and its peers, a.k.a. System One models) is, how it works, and how to use one well: reading its probabilities, designing state and questions, and what differs between providers. Read before writing or changing code that calls a decision model, such as example/llm_decision.wado."
---

# Decision Models

A decision model reads content and answers typed questions about it with
probabilities. It writes no text. TypeSafe released the first, Jev, in
September 2026 and calls the class System One models, after Kahneman's fast,
intuitive System 1. Other makers serve their own behind the same request shape;
the listing under Where to Look names them.

## The Contract

A request carries a `state`, the content to judge, and named `questions`. Each
question fixes its answer space:

| Type     | Asks                                   | Answer                                         |
| -------- | -------------------------------------- | ---------------------------------------------- |
| `choice` | Which of the given options fits        | The option, and a probability for each         |
| `score`  | Where the state sits on ordered levels | The expected level, and a probability for each |
| `noul`   | Whether a statement is true            | Its probability                                |
| `box`    | Where a target is in an image          | Four edges as fractions of the image           |

The answer can never fall outside the space the question defines, so there is
no hallucinated value to parse or reject. A provider may instead refuse a
question, and then that one answer is a refusal.

Every question sees the same state and is answered independently, in one call.
Output tokens cost nothing, since nothing is generated: the price is per input
token, so another question on the same state costs only its own tokens.

## How It Works

TypeSafe trains Jev with what it calls RLCD, reinforcement learning for
calibrated decisions, where RLHF made chatbots and RLVR reasoning models. RLHF
rewards what people prefer to read, which rewards confident-sounding answers;
RLCD rewards probabilities that match outcomes. A calibrated 0.8 is right about
80% of the time across many answers. Calibration holds over a population, never
for one answer.

The other makers do not publish their methods. An open LLM can give the same
contract: label each option with a token, run the state and the question once,
and read the softmax of the logits at the labels as the probabilities. A
temperature fitted on questions with known answers then calibrates them.
`package-loam/TODO.md` plans Loam's decision module this way.

## Reading an Answer

- A score is the expectation over levels, `Σ level × p(level)`, so it falls
  between them. A score of 1.0 can be all weight on level 1 or a split between
  0 and 2; the probabilities tell which.
- `confidence` measures how concentrated the distribution is: 1 when all weight
  is on one outcome, 0 when it is spread evenly. For a choice of `n` options it
  is `(p_max − 1/n) / (1 − 1/n)`. A score's also weighs how far the weight lies
  from the top level: over three levels, (0, 0.5, 0.5) gives 0.25 and
  (0.5, 0, 0.5) gives 0. Neither is the probability of being right.
- Act on the probability of the outcome the code will act on: the chosen
  option's for a choice, `noul` itself for a noul, the deciding level's for a
  score. Use a score's `confidence` to catch an answer split between distant
  levels, which the score alone hides.
- Give each answer three outcomes, not two: act above a high threshold, refuse
  below a low one, and send what lies between to a person or a reasoning model.
  TypeSafe starts a noul at 0.7 and 0.3. Set the thresholds by what a wrong
  action costs: higher for a destructive action than a read-only one.

## Designing State and Questions

- Code owns the workflow; the model makes narrow judgments inside it. What code
  can decide, code decides.
- Put in the state only what the questions need. A string serves one piece of
  text; once there are several, a JSON object names each so a question can
  refer to it.
- The question's name is never sent to the model. The meaning goes in
  `instructions` and `criteria`.
- Ask atomic questions, one property each, and many of them in one request: the
  state is read and paid for once.
- A choice always picks an option. Pair it with a noul asking whether any
  option fits, so code can tell when none does.
- Screen with one cheap noul first only when the next step costs more than a
  question: a bigger state to fetch, a slower model, or a person.
- For a complex judgment, score each dimension separately and combine the
  scores with weights in code, where they can be tuned and inspected.

## Providers Differ

The request is the same for every maker, so switching is a change of model id.
What differs is what each accepts and returns: only Jev answers a `box`, a
provider may omit `probabilities` or `confidence`, and answers may come in an
order of the provider's own. Type the answers as the schema requires, not as
one provider returns them.

Models also disagree on judgment, most on a score, where levels leave room for
it. Calibration is per model, so
thresholds tuned on one do not carry to another; compare models on your own
questions with known answers before switching.

## Where to Look

- The models: `https://openrouter.ai/api/v1/models?output_modalities=decisions`.
  The default listing leaves them out. `typesafe/jev-router` is a text model
  that routes chat requests, not a decision model.
- The schema: OpenRouter's `https://openrouter.ai/openapi.json`, the
  `/api/alpha/decisions` path and its `Decisions*` types.
- TypeSafe's guidance on calibration and patterns: `https://docs.typesafe.ai`,
  indexed for agents at `https://docs.typesafe.ai/llms.txt`.
- A client in Wado: `example/llm_decision.wado`, whose `DECISION_MODEL` build
  input picks the model.
