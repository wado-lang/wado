# Design

## A TCP Listener, Not `wasi:http`

The opening handshake is an HTTP request that asks to upgrade the connection.
`wasi:http` cannot carry it: wasmtime refuses the `Connection` and `Upgrade`
headers as hop-by-hop, and a handler hands back a response, not the connection.
So the server listens on a `wasi:sockets` TCP socket and reads the HTTP request
head itself.

## `ws://` Only

`wasi:tls` offers a client and no server, so the server cannot terminate TLS.
A `wss://` endpoint is served by a proxy in front of it.

## Layers

Each layer is usable without the one above it, and only the last does I/O.

1. `frame` encodes and decodes frames (RFC 6455 §5). It enforces each rule a
   single frame can break.
2. `handshake` reads the client's opening handshake and writes the server's
   answer (RFC 6455 §4.2, RFC 9112, RFC 9110).
3. `connection` is one open connection. It reassembles fragments, answers
   Pings, runs the closing handshake, and fails the connection on a protocol
   error (RFC 6455 §5.4, §5.5, §7).
4. `server` moves bytes between the sockets and the connections.

`deflate` holds the rules of permessage-deflate (RFC 7692). `handshake` asks it
which parameters to accept, and `connection` has it compress and decompress each
message.

## A Request Is Bytes

RFC 9112 §2.2 requires a recipient to "parse an HTTP message as a sequence of
octets". `handshake` splits the head into lines and fields as bytes, and keeps
each field value as bytes. A value is read as text only where its grammar is
ASCII, such as a token list, and otherwise offered as bytes with a text view
that fails on what is not UTF-8. An `obs-text` octet passes through untouched
(RFC 9110 §5.5).

The handshake describes no content (RFC 6455 §4.2.1), so a request that frames
any is refused with 400: a `Transfer-Encoding`, or a `Content-Length` other
than 0.

## One Event at a Time

`Server::next` returns one event, and the program answers it before asking for
the next. The server needs no callbacks and no concurrency from its user. A
`Connecting` client is not read until the program accepts or rejects it, so a
program can decide on its own time.

A program that must wait to decide, on a lookup or a timer, hands that waitable
to `Server::wait_for`. The server waits on it in the same set as the clients,
and `next` returns it in a `Ready` event once it is ready, so the other clients
are served meanwhile. The waitable's type is the server's type parameter, which
defaults to `Nothing`, a type with no value, so a program that hands over none
writes no arm for `Ready`. A `next` with nothing to wait on but the program,
every client waiting for an answer and no waitable handed over, can never
return: it is a broken contract, and traps.

A `Connection` is pulled the same way: `push` hands it bytes, and `next` reads
only as far as the next event. What the program sends in answer to a message
is therefore queued before a frame after it is read, and a later frame that
fails the connection cannot discard the answer. The server reads a client's
socket again only once its connection has turned every byte into events, and
takes events from the clients in turn.

Every read and every write is in flight in one `Selector`, which `next`
waits on. Nothing waits for one client alone, so a client that stops reading
holds up no other.

## permessage-deflate

`Limits::deflate_window_bits` turns the extension on. It is off by default, for
two reasons: a connection then keeps memory for its windows, and compressing a
secret beside text an attacker chooses leaks the secret through the message's
length, TLS or not (RFC 7692 §8).

The server accepts the first offer that breaks no rule, with every parameter it
carries. Its own bound goes into the answer only where the client lets it:

- `server_max_window_bits` and `client_max_window_bits` are answered with the
  smaller of the offer's value and the bound.
- A client that does not offer `client_max_window_bits` may compress with a
  window of 32 KiB. Under a smaller bound it is told
  `client_no_context_takeover`, so that window lasts one message and is not kept.

A connection makes each direction's stream at the first message that needs it,
and drops it after a message whose window the next does not take over. So a
connection that has carried no compressed message costs nothing, and one
without context takeover costs nothing between messages.

With context takeover every message is sent compressed. Without it, a message
that compression would not shorten is sent as it is.

Each fragment is decompressed as it arrives, so `max_message` bounds what a
message decompresses to, and stops it there rather than after. A payload that
does not decompress fails the connection with 1007.

## A Client Is One State

A client's whole lifecycle is one enum, and each case holds exactly what that
stage needs:

1. reading the request head, against the handshake deadline;
2. waiting for the program to accept or reject it;
3. open;
4. closing: the Close frames are exchanged or the connection failed, the queue
   is being written, and then the read side is drained until the client closes
   its side, against the closing deadline;
5. gone, once it is reported.

The read side and the write side are each one enum too, not a set of flags: a
read in flight, paused or ended; a write idle, in flight, shut by the FIN, or
failed. A closing client leaves once its read has ended and its write is shut
or failed. An open client whose read ends is closing from then on.

## Limits

`Limits` bounds what a client may cost:

- `max_head`: the size of the request head. Past it, the request is refused
  with 414 where the target is what is long, 501 where the method is, and 431
  otherwise.
- `max_frame` and `max_message`: what a client may send (RFC 6455 §10.4). Past
  either, the connection fails with 1009. A compressed message counts by what
  it decompresses to.
- `deflate_window_bits`: the windows permessage-deflate keeps for a client
  between messages. [WEP: DEFLATE Streams](../../docs/wep-2026-12-24-deflate-streams.md#the-encoder-keeps-its-hash-chains)
  gives the memory each size takes.
- `max_backlog`: what a client may leave unread. A send to a client already
  past it cuts the client off with 1008, or with the code its connection had
  closed with, whose Close then goes unsent. A single message larger than it is
  still sent whole.
- `max_clients`: how many clients the server holds at once, in any state. The
  listener is not accepted from while the server is full, so the kernel's
  backlog holds the rest.
- `handshake_timeout`: how long a client may take to send its request head. A
  client past it is dropped without an answer.
- `close_timeout`: how long a client may take to answer the server's Close,
  and how long a closing client may take to close its side of the TCP
  connection. A client past it is dropped, and reported closed abnormally if
  it was not yet.

The deadlines are read from `wasi:clocks`' monotonic clock. A timer in the
same selector as the reads and writes wakes the server by the earliest. A
timer is added only for a deadline sooner than every pending one, so there is
at most one per timeout. When one fires, the clients past their deadlines are
dropped.

## A Client Belongs to Its Server

A `ClientId` carries the server that issued it. Passing it to another server
breaks the method's contract, which the call checks.

## Closing the TCP Connection

After the Close frames are exchanged, the server writes what is queued, shuts
its side of the TCP connection down and reads until the client closes its side
(RFC 6455 §5.5.1, §7.1.1). A connection that fails, or a client cut off for
reading too slowly, is shut down the same way. A
client's Close is reported once its echo is written and the FIN has followed
it, since only then is the closing handshake complete (RFC 6455 §7.1.4).

## Conformance

Every MUST and SHOULD a server is bound by in RFC 6455 and RFC 7692, and in
RFC 9112 and RFC 9110 where they govern the request that opens the connection.
A rule aimed only at clients or intermediaries is not listed. Each table holds
the rules one layer decides, and each row names the test in
`tests/<layer>_test.wado` that holds it.

### `handshake`

| §                           | Rule                                                                                                                                                                  | Held by                                                                                                                   |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| 9112 §2.2                   | "A recipient MUST parse an HTTP message as a sequence of octets in an encoding that is a superset of US-ASCII"                                                        | a field value is bytes, with a text view                                                                                  |
| 9112 §2.2                   | "A recipient of such a bare CR MUST consider that element to be invalid or replace each bare CR with SP"                                                              | a bare CR is malformed                                                                                                    |
| 9112 §2.2                   | "a server that is expecting to receive and parse a request-line SHOULD ignore at least one empty line (CRLF) received prior to the request-line"                      | empty lines before the request line are ignored, and a bare LF ends a line                                                |
| 9112 §2.2                   | "A recipient that receives whitespace between the start-line and the first header field MUST either reject the message as invalid or consume …"                       | a field line that starts with whitespace is malformed                                                                     |
| 9112 §2.2                   | a request that "does not match the HTTP-message grammar … SHOULD respond with a 400 (Bad Request) response and close the connection"                                  | a request line that breaks its grammar is malformed                                                                       |
| 9112 §3                     | "A server that receives a method longer than any that it implements SHOULD respond with a 501 (Not Implemented)"                                                      | a method other than GET is refused                                                                                        |
| 9112 §3                     | "A server that receives a request-target longer than any URI it wishes to parse MUST respond with a 414 (URI Too Long)"                                               | a head past the limit is refused, by its target where that is what is long                                                |
| 9112 §3.2                   | "Recipients of an invalid request-line SHOULD respond with either a 400 (Bad Request) error or a 301"                                                                 | a request line that breaks its grammar is malformed                                                                       |
| 9112 §3.2                   | "A server MUST respond with a 400 (Bad Request) status code to any HTTP/1.1 request message that lacks a Host header field … more than one Host …"                    | a Host that is missing, repeated or invalid is refused                                                                    |
| 9112 §3.2.2                 | "the origin server MUST ignore the received Host header field (if any) and instead use the host information of the request-target"                                    | an absolute-form target names the host and the resource                                                                   |
| 9112 §3.2.2                 | "A server MUST accept the absolute-form in requests"                                                                                                                  | an absolute-form target names the host and the resource                                                                   |
| 9112 §5.1                   | "A server MUST reject, with a response status code of 400 (Bad Request), any received request message that contains whitespace between a header field name and colon" | a field name that is no token, or is followed by whitespace, is malformed                                                 |
| 9112 §5.2                   | "A server that receives an obs-fold in a request message … MUST either reject the message by sending a 400 (Bad Request) … or replace each received obs-fold"         | a field line that starts with whitespace is malformed                                                                     |
| 9112 §6.3                   | Transfer-Encoding on a request without chunked last: "the server MUST respond with the 400 (Bad Request) status code and then close the connection"                   | a request that carries or frames content is refused                                                                       |
| 9112 §6.3                   | an invalid Content-Length in a request: "the server MUST respond with a 400 (Bad Request) status code and then close the connection"                                  | a request that carries or frames content is refused                                                                       |
| 9110 §4.2.1                 | "A recipient that processes such a URI reference MUST reject it as invalid", of an "http" URI "with an empty host identifier"                                         | a Host that is missing, repeated or invalid is refused; an absolute-form target names the host and the resource           |
| 9110 §5.1                   | "Other recipients SHOULD ignore unrecognized header and trailer fields"                                                                                               | an unknown field is ignored                                                                                               |
| 9110 §5.3                   | "A server MUST NOT apply a request to the target resource until it receives the entire request header section"                                                        | a head split at any byte is read once its end arrives, and what follows it is kept                                        |
| 9110 §5.4                   | "A server that receives a request header field line, field value, or set of fields larger than it wishes to process MUST respond with an appropriate 4xx"             | a head past the limit is refused, by its target where that is what is long                                                |
| 9110 §5.5                   | "a field parsing implementation MUST exclude such whitespace prior to evaluating the field value"                                                                     | a field value is trimmed of whitespace, and refuses a control but keeps obs-text                                          |
| 9110 §5.5                   | "A recipient SHOULD treat other allowed octets in field content (i.e., obs-text) as opaque data"                                                                      | a field value is bytes, with a text view                                                                                  |
| 9110 §5.5                   | "a recipient of CR, LF, or NUL within a field value MUST either reject the message or replace each of those characters with SP"                                       | a field value is trimmed of whitespace, and refuses a control but keeps obs-text                                          |
| 9110 §5.6.1.2               | "a recipient MUST parse and ignore a reasonable number of empty list elements"                                                                                        | Sec-WebSocket-Protocol is a token list, split across lines or not                                                         |
| 9110 §5.6.4                 | "Recipients that process the value of a quoted-string MUST handle a quoted-pair as if it were replaced by the octet following the backslash"                          | Sec-WebSocket-Extensions is checked against its grammar, and the answer lists none unasked                                |
| 9110 §7.8                   | "recipients SHOULD use case-insensitive comparison when matching each protocol-name"                                                                                  | Upgrade and Connection are token lists, matched case-insensitively                                                        |
| 9110 §7.8                   | "A server that sends a 101 (Switching Protocols) response MUST send an Upgrade header field"                                                                          | the handshake of RFC 6455 §1.2 is answered with a 101                                                                     |
| 9110 §7.8                   | "A server MUST NOT switch to a protocol that was not indicated by the client"                                                                                         | a request that does not ask to upgrade to websocket is told to                                                            |
| 9110 §7.8                   | "A server that sends a 426 (Upgrade Required) response MUST send an Upgrade header field"                                                                             | a request that does not ask to upgrade to websocket is told to                                                            |
| 9110 §7.8                   | "A sender of Upgrade MUST also send an "Upgrade" connection option in the Connection header field"                                                                    | a request that does not ask to upgrade to websocket is told to                                                            |
| 9110 §7.8                   | "A server that receives an Upgrade header field in an HTTP/1.0 request MUST ignore that Upgrade field"                                                                | a request below HTTP/1.1 is not an upgrade, and one above HTTP/1 is not served                                            |
| 9110 §7.8                   | "If a server receives both an Upgrade and an Expect header field with the "100-continue" expectation … MUST send a 100 (Continue) response before … 101"              | an expectation of 100-continue is met before the 101, and another refused                                                 |
| 9110 §8.6                   | `Content-Length = 1*DIGIT`                                                                                                                                            | a request that carries or frames content is refused                                                                       |
| 9110 §9.1                   | "An origin server that receives a request method that is unrecognized or not implemented SHOULD respond with the 501 (Not Implemented) status code"                   | a method other than GET is refused                                                                                        |
| 9110 §15.5.2                | "The server generating a 401 response MUST send a WWW-Authenticate header field"                                                                                      | refusing with 401 breaks the contract                                                                                     |
| 9110 §15.5.6                | "The origin server MUST generate an Allow header field in a 405 response"                                                                                             | refusing with 405 breaks the contract                                                                                     |
| 9110 §15.5.8                | "The proxy MUST send a Proxy-Authenticate header field (Section 11.7.1) containing a challenge applicable to that proxy for the request"                              | refusing with 407 breaks the contract                                                                                     |
| 9110 §15.5.22               | "The server MUST send an Upgrade header field in a 426 response"                                                                                                      | a 426 the program chooses carries its Upgrade field                                                                       |
| 6455 §4.2.1                 | a handshake that does not match, "including … any violations of the ABNF grammar", "the server MUST stop processing … and return … (such as 400 Bad Request)"         | a request line that breaks its grammar is malformed; an Upgrade or Connection member that breaks its grammar is malformed |
| 6455 §4.2.1 ¶1              | "An HTTP/1.1 or higher GET request"                                                                                                                                   | a request below HTTP/1.1 is not an upgrade, and one above HTTP/1 is not served                                            |
| 6455 §4.2.1 ¶3–4            | `Upgrade` holds "websocket", `Connection` holds "Upgrade", each "treated as an ASCII case-insensitive value"                                                          | Upgrade and Connection are token lists, matched case-insensitively                                                        |
| 6455 §4.2.1 ¶5              | `Sec-WebSocket-Key`: "a base64-encoded … value that, when decoded, is 16 bytes in length"                                                                             | a Sec-WebSocket-Key that is missing, repeated or not 16 bytes of base64 is refused                                        |
| 6455 §4.2.1 ¶6              | `Sec-WebSocket-Version` "with a value of 13"                                                                                                                          | a Sec-WebSocket-Version other than 13 is refused with the version served                                                  |
| 6455 §4.2.2 /origin/        | "If the server does not wish to accept this connection, it MUST return an appropriate HTTP error code (e.g., 403 Forbidden)"                                          | a refusal the program chooses closes the connection                                                                       |
| 6455 §4.2.2 /version/       | "the server MUST abort … and instead send an appropriate HTTP error code (such as 426 Upgrade Required) and a Sec-WebSocket-Version header field"                     | a Sec-WebSocket-Version other than 13 is refused with the version served                                                  |
| 6455 §4.2.2 /resource name/ | "If the requested service is not available, the server MUST send an appropriate HTTP error code (such as 404 Not Found)"                                              | a refusal the program chooses closes the connection                                                                       |
| 6455 §4.2.2 /subprotocol/   | "The value chosen MUST be derived from the client's handshake"                                                                                                        | accepting with a subprotocol the client did not offer breaks the contract                                                 |
| 6455 §4.2.2 /subprotocol/   | "if the server does not wish to agree to one of the suggested subprotocols, it MUST NOT send back a Sec-WebSocket-Protocol header field"                              | the handshake of RFC 6455 §1.2 is answered with a 101                                                                     |
| 6455 §4.2.2 /extensions/    | "Extensions not listed by the client MUST NOT be listed"                                                                                                              | Sec-WebSocket-Extensions is checked against its grammar, and the answer lists none unasked                                |
| 6455 §4.2.2 ¶5              | the 101 response: status line, `Upgrade: websocket`, `Connection: Upgrade`, and `Sec-WebSocket-Accept`                                                                | the handshake of RFC 6455 §1.2 is answered with a 101                                                                     |
| 6455 §4.3                   | `Sec-WebSocket-Protocol-Client = 1#token`                                                                                                                             | Sec-WebSocket-Protocol is a token list, split across lines or not                                                         |
| 6455 §4.3                   | `version` is 0–255 "with no leading zeros"                                                                                                                            | a Sec-WebSocket-Version other than 13 is refused with the version served                                                  |
| 6455 §4.4                   | "it MUST respond with a Sec-WebSocket-Version header field … containing all versions it is willing to use"                                                            | a Sec-WebSocket-Version other than 13 is refused with the version served                                                  |
| 6455 §9.1                   | "If a value is received … that does not conform to the ABNF below, the recipient of such malformed data MUST immediately _Fail the WebSocket Connection_"             | Sec-WebSocket-Extensions is checked against its grammar, and the answer lists none unasked                                |
| 6455 §10.7                  | "If the invalid data is sent during the WebSocket handshake, the server SHOULD return an appropriate HTTP [RFC2616] status code"                                      | a request line that breaks its grammar is malformed                                                                       |
| 6455 §11.3.1                | "The Sec-WebSocket-Key header field MUST NOT appear more than once in an HTTP request"                                                                                | a Sec-WebSocket-Key that is missing, repeated or not 16 bytes of base64 is refused                                        |
| 6455 §11.3.5                | "the Sec-WebSocket-Version header field MUST NOT appear more than once in an HTTP request"                                                                            | a Sec-WebSocket-Version other than 13 is refused with the version served                                                  |

### `frame`

| §          | Rule                                                                                                                                      | Held by                                                                                                                |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| 6455 §5.1  | "The server MUST close the connection upon receiving a frame that is not masked"                                                          | a frame breaking the framing rules is refused                                                                          |
| 6455 §5.1  | "A server MUST NOT mask any frames that it sends to the client"                                                                           | a single-frame unmasked text message                                                                                   |
| 6455 §5.2  | RSV1–3: "If a nonzero value is received and none of the negotiated extensions defines the meaning … MUST _Fail the WebSocket Connection_" | a frame breaking the framing rules is refused                                                                          |
| 6455 §5.2  | "If an unknown opcode is received, the receiving endpoint MUST _Fail the WebSocket Connection_"                                           | a frame breaking the framing rules is refused                                                                          |
| 6455 §5.2  | a 64-bit length: "the most significant bit MUST be 0"                                                                                     | a frame breaking the framing rules is refused                                                                          |
| 6455 §5.2  | "in all cases, the minimal number of bytes MUST be used to encode the length"                                                             | a 256-byte payload takes the 16-bit length, and a 64 KiB one the 64-bit; a frame breaking the framing rules is refused |
| 6455 §5.4  | "Control frames themselves MUST NOT be fragmented"                                                                                        | a frame breaking the framing rules is refused                                                                          |
| 6455 §5.5  | "All control frames MUST have a payload length of 125 bytes or less"                                                                      | a frame breaking the framing rules is refused                                                                          |
| 6455 §6.2  | "A server MUST remove masking for data frames received from a client"                                                                     | a single-frame masked text message                                                                                     |
| 6455 §10.4 | a frame past the size limit: "MUST protect themselves against exceeding those limits"                                                     | a payload past the limit is refused before it arrives                                                                  |

### `connection`

| §               | Rule                                                                                                                                                                                                           | Held by                                                                                                                                                                                                                                                                                                                         |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 6455 §5.1, §5.2 | a frame `frame` refuses: "MUST close the connection", "MUST _Fail the WebSocket Connection_"                                                                                                                   | an unmasked frame fails with 1002                                                                                                                                                                                                                                                                                               |
| 6455 §5.4       | "An endpoint MUST be capable of handling control frames in the middle of a fragmented message"                                                                                                                 | a control frame between fragments is handled at once                                                                                                                                                                                                                                                                            |
| 6455 §5.4       | "Clients and servers MUST support receiving both fragmented and unfragmented messages"                                                                                                                         | a message split into fragments arrives whole, and the next frame starts a new one                                                                                                                                                                                                                                               |
| 6455 §5.4       | a continuation with no message open, and a data frame inside an open one, break "a single frame with the FIN bit clear and an opcode other than 0, followed by … opcode set to 0"                              | a continuation with no message, or a message inside one, fails with 1002                                                                                                                                                                                                                                                        |
| 6455 §5.5.1     | a Close body: "the first two bytes of the body MUST be a 2-byte unsigned integer", followed by UTF-8                                                                                                           | a Close with a one-byte body or a reserved code fails with 1002; a close reason that is not UTF-8 fails the connection with 1007                                                                                                                                                                                                |
| 6455 §5.5.1     | "The application MUST NOT send any more data frames after sending a Close frame"                                                                                                                               | a server-started close ends when the client answers                                                                                                                                                                                                                                                                             |
| 6455 §5.5.1     | "If an endpoint receives a Close frame and did not previously send a Close frame, the endpoint MUST send a Close frame in response"; "SHOULD do so as soon as practical"                                       | a client's Close is echoed with its code                                                                                                                                                                                                                                                                                        |
| 6455 §5.5.2     | "Upon receipt of a Ping frame, an endpoint MUST send a Pong frame in response, unless it already received a Close frame"; "SHOULD respond … as soon as is practical"                                           | a control frame between fragments is handled at once; bytes after the close are ignored                                                                                                                                                                                                                                         |
| 6455 §5.5.3     | "A Pong frame sent in response to a Ping frame must have identical "Application data""                                                                                                                         | a control frame between fragments is handled at once                                                                                                                                                                                                                                                                            |
| 6455 §5.6, §8.1 | text: "the whole message MUST contain valid UTF-8"; otherwise "that endpoint MUST _Fail the WebSocket Connection_"                                                                                             | text that is not UTF-8 fails the connection with 1007; text fails with 1007 at the fragment that breaks UTF-8, before the message ends; text fails with 1007 at the bytes that break UTF-8, before their frame ends; a code point split across fragments arrives whole; text whose last code point is cut short fails with 1007 |
| 6455 §6.1       | the server's own messages: the opcode of the first frame, and "The FIN bit … of the last frame … MUST be set to 1"                                                                                             | the server's messages are each one final frame with their opcode                                                                                                                                                                                                                                                                |
| 6455 §6.2       | "Subsequent data frames MUST be interpreted as belonging to a new WebSocket message"                                                                                                                           | a message split into fragments arrives whole, and the next frame starts a new one                                                                                                                                                                                                                                               |
| 6455 §7.1.2     | "an endpoint MUST send a Close control frame … whose status code is set to /code/"; "Once an endpoint has both sent and received a Close control frame, that endpoint SHOULD _Close the WebSocket Connection_" | a server-started close ends when the client answers                                                                                                                                                                                                                                                                             |
| 6455 §7.1.5–6   | the close code is 1005 when the Close carries none and 1006 when none arrived; the reason is "the empty string" without data                                                                                   | a Close without a body is echoed without one, and reports 1005; the transport ending first closes with 1006                                                                                                                                                                                                                     |
| 6455 §7.1.7     | "the endpoint SHOULD send a Close frame with an appropriate status code … before proceeding to _Close the WebSocket Connection_"                                                                               | a Close with a one-byte body or a reserved code fails with 1002                                                                                                                                                                                                                                                                 |
| 6455 §7.1.7     | "An endpoint MUST NOT continue to attempt to process data (including a responding Close frame) … after being instructed to _Fail the WebSocket Connection_"                                                    | nothing is read after the connection fails                                                                                                                                                                                                                                                                                      |
| 6455 §7.4.1     | 1005, 1006 and 1015 "MUST NOT be set as a status code in a Close control frame by an endpoint"                                                                                                                 | the codes an endpoint may send; a server closing with 1005, which names a Close without a code, breaks the contract                                                                                                                                                                                                             |
| 6455 §7.4.1     | 1010: "Note that this status code is not used by the server"                                                                                                                                                   | a client's Close with 1010 is reported with it, and echoed without a code; a server closing with 1010, which only a client sends, breaks the contract                                                                                                                                                                           |
| 6455 §7.4.2     | a received code below 1000, or in 1000–2999 and not defined, is not one an endpoint may send                                                                                                                   | a Close with a one-byte body or a reserved code fails with 1002                                                                                                                                                                                                                                                                 |
| 6455 §10.4      | a message past the size limit: "MUST protect themselves against exceeding those limits"; "SHOULD impose a limit"                                                                                               | a frame or message past the limits fails with 1009; a frame that would pass the message limit fails with 1009 once its header arrives                                                                                                                                                                                           |
| 6455 §10.7      | "If the invalid data was received after a successful WebSocket handshake, the endpoint SHOULD send a Close frame with an appropriate status code"                                                              | text that is not UTF-8 fails the connection with 1007                                                                                                                                                                                                                                                                           |

### `deflate`

| §                    | Rule                                                                                                                                                          | Held by                                                                                                             |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| 7692 §5              | "A server declining all offered PMCEs MUST NOT include any element with PMCE names"                                                                           | an offer with a parameter that is unknown, invalid or repeated is declined                                          |
| 7692 §6              | "An endpoint MUST NOT set the "Per-Message Compressed" bit of control frames and non-first fragments of a data message"                                       | control frames are never compressed                                                                                 |
| 7692 §6              | "An endpoint receiving such a frame MUST _Fail the WebSocket Connection_"                                                                                     | RSV1 is refused where no compressed message may start                                                               |
| 7692 §6.1            | to send a compressed message: compress its payload, "set the "Per-Message Compressed" bit of the first frame"                                                 | the server's messages are compressed, each with the window of the last                                              |
| 7692 §6.1            | to send an uncompressed message: "unset the "Per-Message Compressed" bit"                                                                                     | without server context takeover each message stands alone, and goes as it is where that is shorter                  |
| 7692 §6.2            | to receive a compressed message: "Concatenate the payload data portion of the received frames", then "Decompress the concatenation"                           | the compressed messages of RFC 7692 §7.2.3 are read; a compressed message fragmented anywhere arrives whole         |
| 7692 §6.2            | an uncompressed message is delivered "as is"                                                                                                                  | an uncompressed message is read as it is, and leaves the window alone                                               |
| 7692 §7              | "A server MUST decline an extension negotiation offer" with a parameter that is not defined, "with an invalid value" or "with the same name" as another       | an offer with a parameter that is unknown, invalid or repeated is declined                                          |
| 7692 §7.1.1.1        | "It is RECOMMENDED that a server supports the "server_no_context_takeover" extension parameter"                                                               | each parameter a client offers is accepted                                                                          |
| 7692 §7.1.2.1        | "server_max_window_bits" is answered "with the same or smaller value as the offer", "a decimal integer value without leading zeroes between 8 to 15"          | each parameter a client offers is accepted; the server's bound holds each window the client lets it bound           |
| 7692 §7.1.2.2        | an offer without "client_max_window_bits": the response "MUST NOT include the "client_max_window_bits" extension parameter"                                   | the server's bound holds each window the client lets it bound                                                       |
| 7692 §7.2.1          | to compress: "Remove 4 octets (that are 0x00 0x00 0xff 0xff) from the tail end"                                                                               | the server's messages are compressed, each with the window of the last                                              |
| 7692 §7.2.1          | "server_no_context_takeover": "the server MUST start compressing each new message with an empty LZ77 sliding window"                                          | without server context takeover each message stands alone, and goes as it is where that is shorter                  |
| 7692 §7.2.1          | "server_max_window_bits" of w: "the server MUST NOT use an LZ77 sliding window longer than the w-th power of 2 bytes"                                         | the server compresses within the window the client asked for                                                        |
| 7692 §7.2.2          | without "client_no_context_takeover", "the server MUST decompress each new message using the LZ77 sliding window used to process the last compressed message" | the compressed messages of RFC 7692 §7.2.3 are read                                                                 |
| 7692 §7.2.2          | without "client_max_window_bits", "the server MUST use a 32,768-byte LZ77 sliding window to decompress received messages"                                     | a client that did not agree to a smaller window may use one of 32 KiB                                               |
| 6455 §8.1, 7692 §6.2 | "the payload data portion after decompression is subject to the constraints for the original data type again"                                                 | text is checked as UTF-8 once decompressed; a code point split across compressed fragments arrives whole            |
| 6455 §10.4           | a message past the size limit, once decompressed                                                                                                              | a message past the limit once decompressed fails with 1009; the fragments of a message count together, decompressed |
| 6455 §7.4.1, §10.7   | 1007 for "data within a message that was not consistent with the type of the message"                                                                         | a payload that does not decompress fails with 1007                                                                  |

### `server`

| §           | Rule                                                                                                                                                                        | Held by                                                                                                                                                       |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 6455 §5.5.1 | "After both sending and receiving a Close message, an endpoint … MUST close the underlying TCP connection. The server MUST close the underlying TCP connection immediately" | a client's handshake, message, ping and close are each answered                                                                                               |
| 6455 §7.1.1 | "An endpoint SHOULD use a method that cleanly closes the TCP connection … discarding any trailing bytes"                                                                    | a client that closes its side right after its Close gets the echo, and what follows is discarded; a client cut off by a send is read until it closes its side |
| 6455 §7.1.1 | "when a server is instructed to _Close the WebSocket Connection_ it SHOULD initiate a TCP Close immediately"                                                                | a client's handshake, message, ping and close are each answered; a client that never answers this end's Close is dropped once the close timeout passes        |
| 6455 §7.1.7 | to fail, "the server MUST _Close the WebSocket Connection_, and SHOULD log the problem"                                                                                     | a connection that fails is reported with its reason, and its TCP connection closed                                                                            |
| 6455 §7.2.2 | to abort during the opening handshake, "the server MUST simply _Close the WebSocket Connection_"                                                                            | a request head past the limit is refused; a client that sends no request head in time is dropped unanswered                                                   |

### Left Out

| §                     | Rule                                                                                                                         | Why                                                                                     |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| 6455 §4.2.2 ¶1, §10.6 | TLS: "all further communication … MUST run through the encrypted tunnel"; "WebSocket implementations MUST support TLS"       | `wasi:tls` has no server; a proxy in front terminates `wss://`.                         |
| 6455 §10.2            | "Servers that are not intended to process input from any web page but only for certain sites SHOULD verify the Origin field" | The program verifies it with `Request::field`, since only it knows the sites it serves. |
