# Wado on Cloudflare Workers

`README.md` says how to build and serve the Worker, and what a Worker requires
of the build.

## The Live Worker

`example/http_bin.wado` runs at <https://http-bin.wado-lang.workers.dev>. It is
public, and answers a request with that request's own headers and body.

Deploying replaces it at once. It keeps no state, so a deploy loses nothing and
needs no approval. Run `npx cf dev` and `npx cf deploy --dry-run` first.

## Signing In

`cf` signs in by OAuth device authorization, which works from a cloud session:

```sh
npx cf auth login --no-browser --scopes account:read user:read workers_scripts:write
```

It prints a URL and a code, and waits five minutes. Run it in the background
and give the user both; they approve it in their own browser. These three
scopes are enough to deploy, and to list and delete Workers. They reach every
Worker in the account.

The credentials land in a plaintext file under `~/.config/cloudflare`. Run
`npx cf auth logout` when the work is done.

## Checking a Deploy

- A new `workers.dev` subdomain fails its TLS handshake until Cloudflare has
  issued the certificate, which takes a few minutes.
- `cf dev` rewrites `Accept-Encoding` to admit gzip and does not decode the
  reply, so pass `--compressed` to `curl`. The deployed Worker's reply is
  decoded for a client that does not take gzip.
- Cloudflare answers some requests itself, such as a `PURGE`, and `cf dev` does
  not. Run the homepage's commands against the live Worker before signing out.

## Versions

Every npm package here follows `latest`; Dependabot moves the lockfile. Nothing
moves `compatibilityDate` in `cloudflare.config.ts`. Before a deploy, set it to
the date in the locked `workerd` version, so `cf dev` runs what the deploy will.
