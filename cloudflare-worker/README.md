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

`--mode skein`, given to `cf dev` and `cf deploy`, serves
[Skein](../package-skein/README.md) as a Worker of its own:

```sh
./build.sh ../package-skein/src/service.wado
npx cf dev --mode skein
```

It needs keys in `.env`, as [its README](../package-skein/README.md#keys) says.
For a deployed Worker, upload them as secrets, without printing them:

```sh
npx wrangler secret bulk .env --name skein
```

It allows each client address 60 requests a minute, through the `RATE_LIMITER`
binding, and answers `429` past that. Cloudflare counts approximately, and each
location counts its own.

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
