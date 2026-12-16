# websocket

`wado-lang:websocket` is a WebSocket server for `ws://` on a `wasi:sockets` TCP
listener. The `wado-package-standard` skill says where each kind of file goes,
and [the design](./docs/design.md) says why the package is built this way.

## Architecture

Four layers, each usable without the one above it: frames, the opening
handshake, a connection without I/O, and the server that moves bytes between
sockets and connections. `src/lib.wado` is the facade.

## Sources

The rules come from RFC 6455, and the request that opens a connection follows
RFC 9112 and RFC 9110. The accept key's SHA-1 comes from RFC 3174. A rule in the
code cites the section it follows. The close codes IANA registers beyond RFC
6455 come from its WebSocket Close Code Number Registry. No other
implementation's source is read.

A rule enters the code together with its row in the design's conformance table.
A row names the test that holds the rule.

## Tests

`tests/server_test.wado` drives a real client from a `core:worker` worker
against a server on the loopback address.

```sh
wado test package-websocket
```

Autobahn|Testsuite's `fuzzingclient` is the black-box oracle. The `autobahn`
task in this package's `mise.toml` serves `tools/echo_server.wado`, runs the
suite against it in Docker, and fails on any case Autobahn does not judge `OK`
or `INFORMATIONAL`. It needs a running Docker daemon. A shell runs Docker
because `core:process` refuses a child a UNIX socket, Docker's included. The
suite skips cases 12 and 13, which need `permessage-deflate`.

```sh
cd package-websocket && mise run autobahn
```
