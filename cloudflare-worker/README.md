# Wado on Cloudflare Workers

Serve a Wado `wasi:http/service` component from a Worker. `build.sh` compiles
the program and transpiles it with jco; `worker.mjs` bridges `fetch` to the
component's `handle`.

## Run

```sh
mise run jco-deps          # once, for the transpiler
npm install
./build.sh                 # defaults to ../example/http_bin.wado
npx cf dev
```

```sh
curl --compressed localhost:8787/get
curl localhost:8787/status/418
curl --compressed -X POST -d '{"a":1}' localhost:8787/post
```

`./build.sh path/to/service.wado` builds a different program. Deploy with
`npx cf deploy` once the `name` in `cloudflare.config.ts` suits the account. `cf`
builds and serves the Worker with the `wrangler` installed beside it.

`--mode`, given to `cf dev` and `cf deploy`, serves an MCP server as a Worker of
its own: `skein` is [Skein](../package-skein/README.md), and `kite` is
[Kite](../package-kite/README.md). Build the one you name:

```sh
./build.sh ../package-skein/src/service.wado
npx cf dev --mode skein
```

<<<<<<< HEAD
It needs keys in `.env`, as [its README](../package-skein/README.md#keys) says.
For a deployed Worker, upload them as secrets, without printing them:

```sh
npx wrangler secret bulk .env --name skein
```

It allows each client address 60 requests a minute, through the `RATE_LIMITER`
||||||| 036d00dee10
It allows each client address 60 requests a minute, through the `RATE_LIMITER`
=======
```sh
./build.sh ../package-kite/src/service.wado -D HOST_KEEPS_PACE=true
npx cf dev --mode kite
```

Each allows a client address 60 requests a minute, through the `RATE_LIMITER`
>>>>>>> origin/main
binding, and answers `429` past that. Cloudflare counts approximately, and each
location counts its own.

`REQUEST_GAPS_MS` names the hosts that ask for a pace, and how far apart the
requests to each must be. Kite's are arXiv's. A request that would wait longer
than 50 seconds is answered at once by a `429`, whose `Retry-After` says when to
come back. A `GET` that the host itself refuses is sent again if another turn comes
within the same 50 seconds.

An isolate keeps that pace in its memory, and Cloudflare spreads requests over
isolates. So Kite binds `SERVICE`, a Durable Object that serves every request in
one place. It stays in memory for 10 minutes after the last request, and runs near
whoever called it first, so it is farther from everyone else. While it is in
memory, a deploy may take 5 minutes to reach it.

`KEEP` names the hosts whose answers that object keeps in its storage, for how
long, and the text an answer must hold to be kept. Kite's is the host of the
papers, for a day. What is kept needs no turn, and outlives the object's memory
and a deploy.

## What the platform requires

- **`--instantiation async`.** jco's default output initializes under a
  top-level await and fetches its core modules by URL; a Worker rejects both.
- **One request at a time per instance.** An instance two requests share loses
  some of what the guest writes after `task return`, such as access-log lines.
  `worker.mjs` keeps a pool of instances and takes one back once it is idle, so
  a guest's globals outlive a request. One that trapped is dropped, and so is
  one that started with another environment.
- **An environment named in the config.** The guest reads the variables and
  secrets that the `GUEST_ENV` binding lists, and no other binding.
- **`ctx.waitUntil`.** A guest goes on writing after `task return` — `http_bin`
  logs its access line there — and returning ends that work unpumped.
- **`-f no-wide-arithmetic`.** No V8 implements the proposal that Wado's float
  formatting emits.

`shims/clocks.js` reads `Date.now()`, which a Worker advances only on I/O. A
body is sent whole, except an event stream, which is sent as the guest writes it.
