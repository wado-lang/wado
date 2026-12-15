# websocket

`wado-lang:websocket` is a WebSocket server for `ws://` on a `wasi:sockets` TCP
listener. The `wado-package-standard` skill says where each kind of file goes,
and [the design](./docs/design.md) says why the package is built this way.
[`TODO.md`](./TODO.md) holds the open work.

## Architecture

Four layers, each usable without the one above it: frames, the opening
handshake, a connection without I/O, and the server that moves bytes between
sockets and connections. `src/lib.wado` is the facade.

## Sources

The rules come from RFC 6455, and the accept key's SHA-1 from RFC 3174. A rule
in the code cites the section it follows. The close codes IANA registers beyond
RFC 6455 come from its WebSocket Close Code Number Registry. No other
implementation's source is read.

## Tests

`tests/server_test.wado` drives a real client from a `core:worker` worker
against a server on the loopback address.

```sh
wado test package-websocket
```
