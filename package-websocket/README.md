# websocket

`wado-lang:websocket` is a WebSocket server ([RFC 6455](https://www.rfc-editor.org/rfc/rfc6455)) for `ws://` connections. It
listens on a TCP socket from `wasi:sockets`, so it runs under `wado run`. It has
no client: a browser program uses the platform's `WebSocket` through
`wado-lang:web`. [The design](./docs/design.md) says why it is built this way,
and lists each rule of the RFCs it follows.
