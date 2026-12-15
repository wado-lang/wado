# TODO

- [ ] `wss://`, once `wasi:tls` offers a server.
- [ ] Extensions, such as permessage-deflate (RFC 7692).
- [ ] A time limit on a client that never closes its side of the TCP
  connection after the closing handshake. Until then it keeps its slot.
- [ ] A time limit on a client that never finishes its opening handshake.
