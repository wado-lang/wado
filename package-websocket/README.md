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
use { Command } from "wasi:cli";
use { IpSocketAddress, Ipv4SocketAddress, TcpSocket } from "wasi:sockets";
use { MonotonicClock } from "wasi:clocks";
use { listen } from "wado-lang:websocket";

export(Command::run) fn run() with (Stdout, TcpSocket, MonotonicClock) {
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

`Limits { deflate_window_bits: Option::Some(12) }`, passed to `listen`, compresses
messages for each client that offers permessage-deflate, as browsers do. It is
off by default; [the security notes](#security-considerations) say what it costs.

`Server::reject` refuses a handshake with an HTTP status instead, and
`Limits` bounds what each client may cost. A program that waits on something of
its own before answering, such as a lookup, hands it to `Server::wait_for`:
`next` returns it in a `Ready` event once it is ready, and serves the other
clients meanwhile.

## Protocol Conformance

The server follows RFC 6455, RFC 7692 for permessage-deflate, and RFC 9112 and
RFC 9110 for the request that opens a connection. [The design's conformance table](./docs/design.md#conformance)
lists every MUST and SHOULD that binds a server, each with the test that holds
it. Two are left out:

- TLS. `wasi:tls` offers no server, so `wss://` takes a proxy in front.
- Verifying the `Origin`, which the program does, as
  [below](#security-considerations).

No other extension is supported, so a client that asks for one is answered
without it.

[Autobahn|Testsuite](https://github.com/crossbario/autobahn-testsuite)'s
`fuzzingclient` judges the server from outside, as the client. The run fails on
any case it does not judge `OK` or `INFORMATIONAL`, so a `NON-STRICT` verdict
fails it too. It has not yet judged cases 12 and 13, which test
permessage-deflate.
`mise run autobahn` in this directory runs it, in Docker. CI does not.

Autobahn sends only well-formed handshakes, and one connection at a time. The
package's own tests cover what it leaves out: refused requests, the limits,
the deadlines, and closing the TCP connection.

## Security Considerations

Each bound in `Limits` holds per client:

| Threat                                           | Bound                                                                |
| ------------------------------------------------ | -------------------------------------------------------------------- |
| A large frame or message                         | `max_frame`, checked at the frame's header, and `max_message`        |
| A small message that decompresses to a large one | `max_message`, which counts what it decompresses to                  |
| Windows kept for compression                     | `deflate_window_bits`: off, or 13 KiB a client at 9 to 454 KiB at 15 |
| A large request head                             | `max_head`                                                           |
| A request head sent slowly, or never             | `handshake_timeout`                                                  |
| A client that does not read what it is sent      | `max_backlog`: the client is cut off with 1008                       |
| A client that never answers the server's Close   | `close_timeout`                                                      |
| Too many connections                             | `max_clients`; the rest wait in the kernel's backlog                 |
| Request smuggling through the handshake          | content, `Transfer-Encoding`, bare CRs and folded lines refused      |

These hold nothing back:

- An open connection that sends nothing is kept as long as it stays open. The
  server sends no Ping of its own and has no idle timeout; the program decides,
  with `Server::ping` and `Server::close`.
- The bounds are per client, not per address or in total. One host can take
  every one of `max_clients`, and what the clients may make a server hold is
  each client's bound times `max_clients`. With the defaults that is tens of
  GiB, so lower them to what the host can hold. With permessage-deflate a client
  sends about a thousandth of what it makes the server hold: 16 KiB fill the
  default `max_message`, and stay held while the message is unfinished.
- `max_backlog` does not bound one message the program sends. A client under its
  backlog is sent the whole message, however large, so the program bounds the
  size of what it sends.
- The server checks no `Origin`. A browser lets any page open a WebSocket to
  any server, sending the cookies it holds for that server, so a server that
  authenticates by cookie reads `request.field("origin")` and refuses an origin
  it does not serve with `Server::reject(&id, 403)` (RFC 6455 §10.2).
- With permessage-deflate, a message's length says how well it compressed. Where
  one connection carries a secret and text an attacker chooses, the lengths leak
  the secret, through TLS too (RFC 7692 §8). Leave it off for such a server.
- With permessage-deflate, a client can make the server work on frames that
  decompress to nothing, which `max_message` does not count. A frame of empty
  fixed Huffman blocks costs about 10 µs a byte, and the server reads one frame
  whole before it turns to the next client. A lower `max_frame` bounds that wait,
  but not the work a client causes by sending more frames.
- `ws://` is plaintext. Put a TLS proxy in front of a server that the internet
  reaches.
- One program answers every event in turn, so a slow answer to one client
  delays all of them.

The framing, the handshake and the connection are not fuzzed, and the server
is not tested against many hostile clients at once.
