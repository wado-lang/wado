# Skein — Read Bluesky from an AI Client

Skein is a [Model Context Protocol](https://modelcontextprotocol.io/) server for
Bluesky's posts and profiles. It only reads. A skein is a bundle of thread, and a
flight of geese.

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

## Sign In

Over HTTP, Skein reads Bluesky as you see it, so you sign in first. The client
opens a page that asks for your handle, and you sign in at your own account's
server. Skein never sees the password. It asks for the five queries above and
nothing else, so it cannot post, follow, or read your messages.

Skein stores nothing. Your session is encrypted, and the client holds it. To end
it, remove Skein from your account's connected apps.

Over stdio there is no sign-in, and Skein reads what anyone can.

## Run

Run the commands at the root of the repository. Over stdio, the client starts the
server itself:

```sh
claude mcp add skein -- wado run "$PWD/package-skein/src/stdio.wado"
```

Each start compiles what changed, so **Reconnect** in `/mcp` is all an edit
needs.

Over HTTP, it runs on a Cloudflare Worker, here or deployed. Install what
[the Worker needs](../cloudflare-worker/README.md#run) first:

```sh
<<<<<<< HEAD
wado run tools/keys.wado > ../cloudflare-worker/.env
cd ../cloudflare-worker
./build.sh ../package-skein/src/service.wado
npx cf dev --mode skein
claude mcp add --transport http bluesky http://127.0.0.1:8787/mcp
||||||| 036d00dee10
wado serve --addr 127.0.0.1:8080
claude mcp add --transport http bluesky http://127.0.0.1:8080/mcp
=======
wado serve --addr 127.0.0.1:8080 package-skein/src/service.wado
```

While it runs, add it from another terminal:

```sh
claude mcp add --transport http bluesky http://127.0.0.1:8080/mcp
>>>>>>> origin/main
```

Name the server `127.0.0.1`, not `localhost`: Bluesky sends a browser back to an
address alone.

### Keys

The environment holds the keys, and `tools/keys.wado` makes new ones.

| Variable           | What the key does                                     |
| ------------------ | ----------------------------------------------------- |
| `SKEIN_SEAL_KEY`   | encrypts the sessions that clients hold               |
| `SKEIN_CLIENT_KEY` | signs Skein's requests to the servers of the accounts |

To replace a key, keep the old one as the same name with `_PREVIOUS` after it.
Whoever signed in under the old `SKEIN_CLIENT_KEY` signs in again once that is
gone.

`wado serve` passes no environment on, so it cannot serve Skein.

## Protocol

[`package-mcp`](../package-mcp/README.md#protocol) says which revision of the
protocol the server speaks, and what of it.
