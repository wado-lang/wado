# bluesky-mcp — Read Bluesky from an AI Client

A [Model Context Protocol](https://modelcontextprotocol.io/) server for
Bluesky's public posts and profiles. It needs no account and only reads.

| Tool              | Reads                                        |
| ----------------- | -------------------------------------------- |
| `search_posts`    | posts, by words, author, language and date   |
| `get_post_thread` | a post, those it replies to, and its replies |
| `get_author_feed` | an account's posts                           |
| `search_actors`   | accounts, by name, handle or profile text    |
| `get_profile`     | one account's profile                        |

Every tool returns a few fields by default, such as a post's `uri`, `author`,
`text` and `created_at`. A caller names others in `fields`. Bluesky's own answer
for a busy thread runs to 300 KB, most of which a model has no use for.

## Run

```sh
wado serve --addr 127.0.0.1:8080
claude mcp add --transport http bluesky http://127.0.0.1:8080/mcp
```

On Cloudflare Workers, from the repository root:

```sh
mise run jco-deps
cloudflare-worker/build.sh "$PWD/example/bluesky-mcp/src/service.wado"
mise run cloudflare-dev
```

[`cloudflare-worker/README.md`](../../cloudflare-worker/README.md) covers
deploying it.

## Protocol

The server speaks revision
[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) alone,
over Streamable HTTP at `/mcp`. A client that opens with the `initialize`
handshake of an earlier revision gets an error naming the supported version.

A request with an `Origin` header is refused, so a web page cannot call the
server.
