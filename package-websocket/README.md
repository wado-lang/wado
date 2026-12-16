# websocket

`wado-lang:websocket` is a WebSocket server ([RFC 6455](https://www.rfc-editor.org/rfc/rfc6455)) for `ws://` connections. It
listens on a TCP socket from `wasi:sockets`, so it runs under `wado run`. It has
no client: a browser program uses the platform's `WebSocket` through
`wado-lang:web`. [The design](./docs/design.md) says why it is built this way.

## Serving Connections

`listen` opens the server. `Server::next` waits for what a client does next and
returns it as a `ServerEvent`. Answer each event before asking for the next one.

```wado
use { println, Stdout } from "core:cli";
use { TcpSocket, IpSocketAddress, Ipv4SocketAddress } from "wasi:sockets";
use { listen } from "wado-lang:websocket";

export fn run() with (Stdout, TcpSocket, Stream, StreamWritable) {
    let address = IpSocketAddress::Ipv4(Ipv4SocketAddress { port: 8080, address: [127, 0, 0, 1] });
    let mut server = listen(address).unwrap();
    while let Some(event) = server.next() {
        match event {
            Connecting([id, _]) => server.accept(&id, null),
            Message([id, Text(text)]) => {
                let _ = server.send_text(&id, `echo: ${text}`);
            },
            Message([_, Binary(_)]) | Pong(_) => {},
            Closed([_, closure]) => println(`closed with ${closure.code}`),
        }
    }
}
```

A `Connecting` event carries the client's `Request`: its target, its headers,
its `Origin` and the subprotocols it offers. Answer it with `Server::accept`,
naming the subprotocol you chose, or refuse it with `Server::reject` and an
HTTP status such as 403. Nothing more is read from the client until you answer.

`Server::send_text`, `Server::send_binary` and `Server::ping` send to an open
connection. `Server::close` starts the closing handshake, and a `Closed` event
follows once the client answers. Each returns `SendError::Closed` once the
connection is closing.

Sending queues the bytes and returns at once. `Server::next` writes them while
it waits, so a client that stops reading holds up no other. Keep calling `next`
for as long as the server runs: a write still queued when you stop is lost.

The server answers a Ping and echoes a Close by itself. A client's Close is
reported once the echo is written, with `clean` false where it never was. The
answers are queued before the events of the read that called for them are
returned, and written as later calls to `next` let them. It fails a connection
that breaks the protocol, with the close code RFC 6455 gives for the fault, and
reports it as a `Closed` event whose `clean` is false.

## Limits

`Limits` bounds what a client may send: `max_frame` the payload of one frame,
`max_message` a whole message. A client that sends more fails with close code
1009. `max_frame` is at least 125, the largest control frame.

`max_backlog` bounds what a client may leave unread: the bytes queued for it
beyond what its socket has taken. A send to a client already past it cuts the
client off instead of queueing, returns `SendError::CutOff`, and reports a
`Closed` event with code 1008 whose `clean` is false. A single message larger
than `max_backlog` is still sent whole, and `max_backlog` is at least 0.

Pass your own `Limits` as `listen`'s second argument.

## Without I/O

The layers below the server do no I/O, and are public for a host that moves the
bytes itself:

- `parse_request` reads an opening handshake, and `Request::accept` writes the
  101 response.
- `Connection` is one open connection: bytes in, `Event`s and bytes to send out.
- `Frame` and `FrameDecoder` encode and decode single frames.
