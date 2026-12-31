# Skein — Read Bluesky from an AI Client

Skein is a [Model Context Protocol](https://modelcontextprotocol.io/) server for
Bluesky's public posts and profiles. It needs no account and only reads. A skein
is a bundle of thread, and a flight of geese.

| Tool                 | Reads                                                     |
| -------------------- | --------------------------------------------------------- |
| `feed.searchPosts`   | posts, by words, author, linked domain, language and date |
| `feed.getPostThread` | a post, those it replies to, and its replies              |
| `feed.getAuthorFeed` | an account's posts                                        |
| `actor.searchActors` | accounts, by name, handle or profile text                 |
| `actor.getProfile`   | one account's profile                                     |

A tool is named after the query it runs, `app.bsky.` and a version such as `V2`
left out, and its parameters after that query's.

Every tool returns a few fields by default, such as a post's `uri`, `author`,
`text` and `createdAt`. A caller names others in `fields`. Bluesky's own answer
for a busy thread runs to 300 KB, most of which a model has no use for.

## Run

```sh
wado serve --addr 127.0.0.1:8080
claude mcp add --transport http bluesky http://127.0.0.1:8080/mcp
```

[`cloudflare-worker/README.md`](../cloudflare-worker/README.md) says how to
serve it from a Cloudflare Worker.

## Protocol

The server speaks revision
[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) alone,
over Streamable HTTP at `/mcp`. A client that opens with the `initialize`
handshake of an earlier revision gets an error naming the supported version.

A request with an `Origin` header is refused, so a web page cannot call the
server.
