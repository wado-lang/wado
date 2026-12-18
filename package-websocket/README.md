# websocket

`wado-lang:websocket` is a WebSocket server ([RFC 6455](https://www.rfc-editor.org/rfc/rfc6455)) for `ws://` connections. It
listens on a TCP socket from `wasi:sockets`, so it runs under `wado run`. It has
no client: a browser program uses the platform's `WebSocket` through
`wado-lang:web`. [The design](./docs/design.md) says why it is built this way,
and lists each rule of the RFCs it follows.

## Usage

`Server::next` returns what a client did, one event at a time, and the program
answers each before asking for the next. This echo server accepts every client
on port 8080:

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Stdout, println } from "core:cli";
use { IpSocketAddress, Ipv4SocketAddress, TcpSocket } from "wasi:sockets";
use { MonotonicClock } from "wasi:clocks";
use { listen } from "wado-lang:websocket";

export fn run() with (Stdout, TcpSocket, MonotonicClock) {
    let address = IpSocketAddress::Ipv4(Ipv4SocketAddress {
        port: 8080,
        address: [127, 0, 0, 1],
    });
    let mut server = listen(address).unwrap();
    while let Some(event) = server.next() {
        match event {
            Connecting([id, request]) => {
                println(`connecting ${request.target}`);
                server.accept(&id, null);
            },
            Message([id, Text(text)]) => {
                let _ = server.send_text(&id, text);
            },
            Message([id, Binary(data)]) => {
                let _ = server.send_binary(&id, data);
            },
            Pong(_) => {
            },
            Closed([_, closure]) => println(`closed ${closure.code}`),
        }
    }
}
```

`Server::reject` refuses a handshake with an HTTP status instead, and
`Limits` bounds what each client may cost.
