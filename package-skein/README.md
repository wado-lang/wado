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

Over stdio, the client starts the server itself:

```sh
claude mcp add skein -- wado run "$PWD/src/stdio.wado"
```

Each start compiles what changed, so **Reconnect** in `/mcp` is all an edit
needs.

Over HTTP, the server runs on its own. A client that subscribed to changes, as
Claude Code's interactive session does, reads the tools again once a new server
takes the old one's place. `wado serve` told to stop waits for a subscription to
end, up to 35 seconds; `kill -9` does not wait.

```sh
wado serve --addr 127.0.0.1:8080
claude mcp add --transport http bluesky http://127.0.0.1:8080/mcp
```

[`cloudflare-worker/README.md`](../cloudflare-worker/README.md) says how to
serve it from a Cloudflare Worker.

## Protocol

The server speaks revision
[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) alone,
over stdio, and over Streamable HTTP at `/mcp`. A client that opens with the
`initialize` handshake of an earlier revision gets an error naming the supported
version.

`subscriptions/listen` reports `notifications/tools/list_changed` once, as the
subscription begins: the tools change only with the server, so a client that has
just subscribed may hold an earlier server's.

A request with an `Origin` header is refused, so a web page cannot call the
server.
