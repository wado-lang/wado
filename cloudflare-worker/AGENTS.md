# Wado on Cloudflare Workers

`README.md` says how to build and serve the Worker, and what a Worker requires
of the build.

## The Live Workers

| Worker     | Serves                  | At                                        |
| ---------- | ----------------------- | ----------------------------------------- |
| `http-bin` | `example/http_bin.wado` | <https://http-bin.wado-lang.workers.dev>  |
| `skein`    | `package-skein`         | <https://skein.wado-lang.workers.dev/mcp> |
| `kite`     | `package-kite`          | <https://kite.wado-lang.workers.dev/mcp>  |

All are public. `http-bin` answers a request with that request's own headers
and body.

Deploying replaces one at once. None holds data of its own (`kite`
keeps only copies of arXiv's pages), so a deploy loses nothing
and needs no approval. Run `npx cf dev` and `npx cf deploy --dry-run` first.

## Signing In

`cf` signs in by OAuth device authorization, which works from a cloud session:

```sh
npx cf auth login --no-browser --scopes account:read user:read workers_scripts:write
```

It prints a URL and a code, and waits five minutes. Run it in the background
and give the user one link that holds the code, to approve in their own browser:

```text
https://dash.cloudflare.com/oauth2/device/verify?user_code=<code>
```

These three scopes are enough to deploy, and to list and delete Workers. They
reach every Worker in the account.

The credentials land in a plaintext file under `~/.config/cloudflare`. Stay
signed in from one deploy to the next. Once the user says there are no more, run
`npx cf auth logout`.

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
