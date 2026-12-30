# Testing

## The Package's Tests

`tests/server_test.wado` drives real clients, by hand or from a `core:worker`
worker, against a server on the loopback address. The other files test one
layer each, without I/O.

```sh
wado test package-websocket
```

## The Specification of a Connection

`tests/spec/connection.wado` states what a connection answers as one function,
`step`: the state and an input in, the next state and the answer out.
`tests/connection_spec_test.wado` holds `Connection` to it for every kind of
input in every state it reaches, and on random walks. It leaves out compression,
which `tests/deflate_test.wado` tests.

Read the RFC, not `src/connection.wado`, to change the specification: one
written from the implementation repeats its mistakes. Where the RFC allows
several answers, `step` states the one this package gives, and says so.

To judge what it says, walk it. The tool prints what each input does, and then
what every other input would do next:

```sh
wado run package-websocket/tools/walk.wado text=a.. ping close=1000
```

## Autobahn

Autobahn|Testsuite's `fuzzingclient` is the black-box oracle. The `autobahn`
task in this package's `mise.toml` serves `tools/echo_server.wado` on port 9001,
runs the suite against it in Docker, and fails on any case Autobahn does not
judge `OK` or `INFORMATIONAL`.

```sh
cd package-websocket && mise run autobahn
```

It needs a running Docker daemon. The container reaches the server through the
host's network, which Docker Desktop offers only once host networking is enabled
in its settings.

A shell runs Docker because `core:process` refuses a child a UNIX socket,
Docker's included.
