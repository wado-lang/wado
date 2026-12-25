# TODO

- [ ] `wss://`, once `wasi:tls` offers a server.
- [ ] Autobahn's verdict on permessage-deflate, which it has not given yet. Done
  means: cases 12.\* and 13.\* run with 0 failures.
- [ ] The cost of an empty fixed Huffman block. `core:deflate` builds the fixed
  tables again for each one, so 10 bits from a client cost the server a table.
  Done means: a frame of them costs no more a byte than one of empty dynamic
  blocks, and the Lean proofs of the decoder hold.
- [ ] A handler per client, each run as its own Component Model async task, in
  place of one event loop the program drives through `Server::next`. Done
  means: a program writes how one client is served as straight-line code that
  awaits what it needs; a handler that blocks or traps holds up no other
  client; the tests and Autobahn pass on it; and the docs describe the API it
  replaces `next` with.
- [ ] Other extensions. Until one is supported, a client that asks for it is
  answered without it.
