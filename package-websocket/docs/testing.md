# Testing

## The Package's Tests

`tests/server_test.wado` drives real clients, by hand or from a `core:worker`
worker, against a server on the loopback address. The other files test one
layer each, without I/O.

```sh
wado test package-websocket
```

## Autobahn

Autobahn|Testsuite's `fuzzingclient` is the black-box oracle. The `autobahn`
task in this package's `mise.toml` serves `tools/echo_server.wado` on port 9001,
runs the suite against it in Docker, and fails on any case Autobahn does not
judge `OK` or `INFORMATIONAL`. The suite skips cases 12 and 13, which need
`permessage-deflate`.

```sh
cd package-websocket && mise run autobahn
```

It needs a running Docker daemon. The container reaches the server through the
host's network, which Docker Desktop offers only once host networking is enabled
in its settings.

A shell runs Docker because `core:process` refuses a child a UNIX socket,
Docker's included.
