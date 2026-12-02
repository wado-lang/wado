---
name: decision-models
description: "What a decision model (TypeSafe's Jev and its peers on OpenRouter, a.k.a. System One models) is, how to list them, and how to call them: the Decisions API's request and answer shapes, how it differs from chat completions and from TypeSafe's own API, and what each provider leaves out. Read before writing or changing code that calls a decision model, such as example/llm_decision.wado."
---

# Decision Models

A decision model reads content and answers typed questions about it with
probabilities. It writes no text. TypeSafe calls the class System One models,
after Kahneman's fast System 1; Jev, released in September 2026, was the first.
OpenRouter serves it and its peers from Google, OpenAI, Microsoft, Perplexity
and others behind one API, the Decisions API. A working client is
`example/llm_decision.wado`.

Everything below was checked against the live APIs on 2026-12-03. The API is
`alpha` on OpenRouter, so check again before relying on a detail. The schema is
the source to check against: OpenRouter publishes its OpenAPI 3.1 document at
`https://openrouter.ai/openapi.json` (and `.yaml`), where the Decisions API is
`/api/alpha/decisions` and its types are the `Decisions*` schemas. The
`description` of each field states rules this skill does not repeat.

## How It Differs from a Chat Model

|                     | Chat model                      | Decision model                                    |
| ------------------- | ------------------------------- | ------------------------------------------------- |
| Input               | `messages`                      | `state`: the content to judge                     |
| What to ask         | A prompt                        | `questions`: named and typed                      |
| Output              | Text                            | One typed answer per question, with probabilities |
| Output tokens       | Billed                          | Free; the price is per input token                |
| OpenRouter endpoint | `POST /api/v1/chat/completions` | `POST /api/alpha/decisions`                       |

Each endpoint refuses the other kind of model with a 400. A chat model on the
Decisions API reads "Model … does not exist"; a decision model on chat
completions names the endpoint to use instead.

The model is trained so its probabilities are calibrated: across many answers,
0.8 means right about 80% of the time. That is what the output is for. Code
acts on a high probability, asks a person or a reasoning model on a middle one,
and refuses on a low one, with thresholds set by what a wrong action costs.
Calibration holds over a population of answers, not for any single one.

## Listing the Models

```sh
curl -sS 'https://openrouter.ai/api/v1/models?output_modalities=decisions'
```

The default listing leaves decision models out, and `output_modalities=all`
mixes them with every other model. In an entry, a decision model has
`architecture.output_modalities: ["decisions"]` and `pricing.completion: "0"`.
Its `endpoints` field names the APIs it serves. Most list only
`/api/alpha/decisions`; a few also list `/api/alpha/extractions`, a sibling API
this skill does not cover, and `cloudflare/clairic` lists only that one.

An id starting with `~` is an alias that follows the newest version, such as
`~typesafe/jev-latest`. A response names the snapshot that answered
(`typesafe/jev-1.14-20261014`). Read it there: an alias can reach a version
older than the newest id in the list, as `~perplexity/pplx-decider-latest`
reached v1.2 while v1.3 was listed.

`typesafe/jev-router` is not a decision model. It is a text model that routes a
chat request to another model, and it appears in the default listing.

## The Request

```sh
curl -sS https://openrouter.ai/api/alpha/decisions \
  -H "Authorization: Bearer $OPENROUTER_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "~typesafe/jev-latest",
    "state": {"message": "I was charged twice for order A-104.", "charges": [49, 49]},
    "questions": {
      "refund": {"type": "noul", "instructions": "The customer asks for a refund"},
      "tone": {"type": "choice", "instructions": "Tone of the message",
               "criteria": {"angry": "Upset or hostile", "calm": "Neutral or polite"}},
      "urgency": {"type": "score", "instructions": "How urgent",
                  "criteria": ["Can wait", "This week", "Today"]}
    }
  }'
```

`state` is a string, a JSON object, or an array. An object lets the
instructions name its fields.

`questions` maps a name you choose to a question. The name is never sent to the
model, so the meaning goes in `instructions` and `criteria`. Every question
sees the same state and is answered independently, in one call.
`instructions` and each description in `criteria` may be a string, or a JSON
object or array of structured guidance.

| `type`   | Asks                           | `criteria`                                                     |
| -------- | ------------------------------ | -------------------------------------------------------------- |
| `choice` | Which option fits              | Required: an object, option name to description                |
| `score`  | Where on an ordered rubric     | Required: an array of levels, lowest first; Jev takes 1 to 10  |
| `noul`   | How likely a statement is true | Optional: `{"true": …, "false": …}`, what counts as yes and no |
| `box`    | Where something is in an image | None                                                           |

OpenRouter checks that a noul's `criteria` is an object but not its keys, so a
misspelled key passes and is silently not the guidance meant.

The other request fields are optional: `provider` (routing preferences, as on
chat completions), `session_id`, `trace` and `user`.

### Images

An image goes in one of two ways, and one request may use both:

- An `image_url` part as an item of a `state` array:
  `{"type": "image_url", "image_url": {"url": "data:image/png;base64,…"}}`.
- An entry of `assets`, named and written once, then referred to by its name:
  `"assets": {"photo": {"type": "image", "format": "png", "data_base64": "…"}}`
  with the bare base64, no `data:` prefix. Every asset must be referred to, or
  the request fails.

Jev reads an asset's name anywhere in `state`, `instructions` or `criteria`,
even inside longer text. For every other provider OpenRouter turns the
reference into an `image_url` part, so there it must be a whole string that is
an item of a `state` array; inside longer text it fails with 400.

## The Answer

```json
{
  "model": "typesafe/jev-1.14-20261014",
  "answers": {
    "refund": {"type": "noul", "noul": 0.49},
    "tone": {"type": "choice", "choice": "calm",
             "probabilities": {"angry": 0.07, "calm": 0.93}, "confidence": 0.86},
    "urgency": {"type": "score", "score": 1.34,
                "legend": {"0": "Can wait", "1": "This week", "2": "Today"},
                "probabilities": {"0": 0.04, "1": 0.58, "2": 0.38}, "confidence": 0.37}
  },
  "usage": {"input_tokens": 407, "output_tokens": 65, "cost": 0.000017094, "...": "..."},
  "id": "gen-dec-…",
  "provider": "TypeSafe"
}
```

- `choice` is the most probable option.
- `score` is the expected level, `Σ level × probability`, so it falls between
  levels: 1.34 above is "this week", leaning toward "today".
- `noul` is the probability the statement is true.
- `box` holds `top`, `bottom`, `left` and `right` as fractions of the image's
  height and width.
- `confidence` is 1 when all probability sits on one outcome and 0 when it is
  spread evenly. For a choice of `n` options it is
  `(p_max − 1/n) / (1 − 1/n)`.
- `{"type": "refusal"}` is a question the provider declined. It carries no
  value, and the other questions are still answered.

Only `type` and the value itself (`choice`, `score`, `noul`, `box`) are
required of an answer; `probabilities`, `confidence` and `legend` may be
absent. A client that types the answers makes those optional and has a case for
`refusal`, as `example/llm_decision.wado` does. Answers come in an order of the
provider's own, not the questions'.

Beside `answers`, a response may carry `annotations`, the web sources the
provider used (`url_citation`), and `usage.input_tokens_details.cached_tokens`.

`confidence` measures how concentrated the answer is, not how likely it is to
be right. To decide whether to act, threshold the probability itself: the
chosen option's for a choice, `noul` for a noul (TypeSafe suggests reading
above 0.7 as yes, below 0.3 as no, and handling the band between on its own),
and the deciding level's for a score. A score's `confidence` is still the check
for an answer split between distant levels, which `score` alone hides.

## What Each Provider Leaves Out

The request is the same for every model; the providers differ in what they
accept and return.

| Model                         | `box` | Noul `confidence`        | `output_tokens` |
| ----------------------------- | ----- | ------------------------ | --------------- |
| `typesafe/jev-1.14`           | Yes   | Absent                   | Nonzero         |
| `typesafe/jev-1.13`           | 400   | Absent                   | Nonzero         |
| `google/gemini-decision-1`    | 400   | Present, equal to `noul` | 0               |
| `openai/gpt-6-luna-decisions` | 400   | Absent                   | 0               |

Jev rejects a tiny image ("Invalid image dimensions"); a 16×16 PNG fails and a
400×300 one passes. Input modalities differ by model and are in the listing's
`architecture.input_modalities`: Gemini Decision also takes audio, video and
files.

On the ticket in `example/llm_decision.wado`, eight models agreed on the choice
and the noul but spread over half of the 0–2 score scale. Compare models on
your own questions before switching.

## Errors

OpenRouter validates the request first and answers 400 with a JSON-encoded list
of issues in `error.message`, each carrying the offending `path`. What passes
goes to the provider, whose error comes back as a string inside
`error.message`, prefixed with its own status (`HTTP 422: {"detail": …}`). The
outer `error.code` repeats that status. An error body may carry the caller's
`user_id`, so do not paste one into a log or an issue as it is.

## TypeSafe's Own API

TypeSafe also serves Jev directly, with its own key, at
`POST https://api.typesafe.ai/v1/systemone`. The question and answer shapes are
the same. The differences:

|                 | OpenRouter                                       | TypeSafe                                                                            |
| --------------- | ------------------------------------------------ | ----------------------------------------------------------------------------------- |
| Model id        | `~typesafe/jev-latest`, `typesafe/jev-1.14`      | `jev-latest`, `jev-1.14`                                                            |
| Images          | `assets` or `image_url` parts; no header         | `assets` behind the `TypeSafe-Danger-Zone-Images: true` header, or a multipart body |
| Response extras | `id`, `provider`, `usage.cost`                   | None                                                                                |
| Model list      | `GET /api/v1/models?output_modalities=decisions` | `GET /v1/models`                                                                    |

TypeSafe's documentation is at `https://docs.typesafe.ai`; its index for agents
is `https://docs.typesafe.ai/llms.txt`.

## In Wado

`example/llm_decision.wado` types a question and an answer each as a
`variant` under `#[wire(tag = "type", name_policy = "snake_case")]`, which
reads and writes the `type` key beside the case's fields. The answer variant
has a payload-less `Refusal` case, and its optional fields are
`Option<f64> = null`. A payload struct lists only the fields it reads;
deserialization skips the rest. The model is the `DECISION_MODEL` build input,
so trying another model needs no edit:

```sh
wado run -D DECISION_MODEL=google/gemini-decision-1 example/llm_decision.wado
```
