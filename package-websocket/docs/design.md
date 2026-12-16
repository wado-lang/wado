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

Each layer is usable without the one above it.

1. `frame.wado` encodes and decodes frames (§5). It enforces each rule a single
   frame can break: reserved bits, opcodes, masking, minimal lengths, and the
   size of control frames.
2. `handshake.wado` reads the client's opening handshake and writes the
   server's answer (§4.2).
3. `connection.wado` is one open connection without I/O. It reassembles
   fragments, answers Pings, runs the closing handshake, and fails the
   connection on a protocol error (§5.4, §5.5, §7).
4. `server.wado` moves bytes between the sockets and the connections.

## One Event at a Time

`Server::next` returns one event, and the program answers it before asking for
the next. The server needs no callbacks and no concurrency from its user. A
`Connecting` client is not read until the program accepts or rejects it, so a
program can decide on its own time.

Every read and every write is in flight in one waitable set, which `next`
waits on. Nothing waits for one client alone, so a client that stops reading
holds up no other. What it leaves unread queues up to `Limits::max_backlog`;
a send that finds the queue past it cuts the client off instead. Checking
before the send, not after, lets one message larger than the backlog through.
A cutoff cancels the write waiting on the client, which it may never read, and
drops one that settled with bytes left unwritten, so the FIN waits on neither.
`WriteCopy::end` tells the client's write apart either way. The answer to what
a client sent is queued before what it sent is reported, so a client its answer
cuts off is reported closed by the cutoff alone.

A write offers the host at most `WRITE_CHUNK` bytes from an offset into the
queue. What the host leaves is not copied out again, and what was written is
dropped from the queue once it is half of it, so each byte moves a bounded
number of times however the host splits the writes.

A client's Close is reported once its echo is written and the FIN has followed
it, since only then is the closing handshake complete (§7.1.4). A write that
fails first reports it unclean.

## Closing the TCP Connection

After the Close frames are exchanged, the server writes what is queued, shuts
its side of the TCP connection down and reads until the client closes its side (§7.1.1). A
connection that fails is shut down the same way. A client that closes its side
first is still held until what it was owed is written.
