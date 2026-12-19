# TODO

- [ ] `wss://`, once `wasi:tls` offers a server.
- [ ] permessage-deflate (RFC 7692), with and without context takeover, on a
  `core:zlib` extension: streaming deflate that ends each message with a sync
  flush and keeps its window, and streaming inflate that keeps its window
  across messages, each bounded by `max_window_bits`. Done means: the server
  accepts every parameter of §7.1 a client offers; `max_message` bounds the
  inflated size; the per-client window memory is bounded by `Limits`; and
  Autobahn runs cases 12.\* and 13.\* with 0 failures.
- [ ] Other extensions. Until one is supported, a client that asks for it is
  answered without it.
