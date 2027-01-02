# Kite — Read arXiv from an AI Client

Kite is a [Model Context Protocol](https://modelcontextprotocol.io/) server for
the papers on arXiv. It needs no account and only reads. A kite is high up and
far away, and its string brings it to hand.

| Tool     | Gives                                                                          |
| -------- | ------------------------------------------------------------------------------ |
| `search` | papers, by words, author, category and date                                    |
| `get`    | the abstract, comment, journal reference and DOI of papers, by their ids       |
| `read`   | a paper's outline, and then the sections asked for, as Markdown with TeX in it |

The words of a `search` are conditions that must all hold. This one finds the
papers with either name in the title that also speak of compilers, and leaves the
surveys out:

```json
{
  "query": [
    { "anyOf": ["WebAssembly", "Wasm"], "in": "title" },
    { "allOf": ["compiler"], "noneOf": ["survey"] }
  ]
}
```

A paper is long and a question is about a part of it. So `read` first gives the
outline, with the length of each section:

```text
# Attention Is All You Need

- `front` Title and abstract (1357)
- `S1` 1 Introduction (1937)
- `S3` 3 Model Architecture (10404)
  - `S3.SS2` 3.2 Attention (5352)
```

One call returns about 40,000 bytes at most, and says how to read on.

[`docs/design.md`](./docs/design.md) says why Kite works as it does, and
[`TODO.md`](./TODO.md) lists what it cannot do yet.

## What It Can Read

The text comes from the HTML version arXiv makes of a paper's TeX. Some papers
have none, because their authors sent a PDF or because arXiv could not convert
the TeX. `read` then answers with the address of the PDF.

## The Wait

arXiv asks a program for one request every 3 seconds to its API and every 15
seconds to its pages, and Kite keeps to both. A call waits for its turn, up to 20
seconds (50 on Cloudflare), and past that it says when to try again. The last 8
papers read are kept, so reading another section of one asks arXiv for nothing.

When arXiv is busy it refuses requests too. Turns then come further apart, and Kite
sends the request again if its next turn comes within the same time. For a page,
that is so only on Cloudflare.

## Run

Run the commands at the root of the repository. Over stdio, the client starts the
server itself:

```sh
claude mcp add kite -- wado run "$PWD/package-kite/src/stdio.wado"
```

Each start compiles what changed, so **Reconnect** in `/mcp` is all an edit
needs.

Over HTTP, the server runs on its own, at `/mcp`. One worker that is never
replaced keeps one pace and one set of papers, and a call may take longer than the
30 seconds `wado serve` gives it:

```sh
wado serve --addr 127.0.0.1:8080 --workers 1 --recycle-requests 0 --timeout 60 package-kite/src/service.wado
```

While it runs, add it from another terminal:

```sh
claude mcp add --transport http kite http://127.0.0.1:8080/mcp
```

[`cloudflare-worker/README.md`](../cloudflare-worker/README.md) says how to serve
it from a Cloudflare Worker.

## Protocol

[`package-mcp`](../package-mcp/README.md#protocol) says which revision of the
protocol the server speaks, and what of it.
