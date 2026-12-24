# websocket

`wado-lang:websocket` is a WebSocket server for `ws://` on a `wasi:sockets` TCP
listener. The `wado-package-standard` skill says where each kind of file goes,
and [the design](./docs/design.md) says why the package is built this way.

## Architecture

Four layers, each usable without the one above it: frames, the opening
handshake, a connection without I/O, and the server that moves bytes between
sockets and connections. `src/deflate.wado` holds permessage-deflate for the
middle two. `src/lib.wado` is the facade.

## Sources

The rules come from RFC 6455, and the request that opens a connection follows
RFC 9112 and RFC 9110. permessage-deflate follows RFC 7692. The accept key's SHA-1 comes from RFC 3174. A rule in the
code cites the section it follows. The close codes IANA registers beyond RFC
6455 come from its WebSocket Close Code Number Registry. No other
implementation's source is read.

A rule enters the code together with its row in the design's conformance table.
A row names the test that holds the rule.

## Tests

[Testing](./docs/testing.md) says how to run the package's tests and Autobahn's,
which CI does not run: run it for a change to what goes over the wire.
