# WEP: Network Grants

## Context

A guest may connect anywhere the host can. `wado run`, `wado test`,
`wado serve` and an executable from `wado exe` all grant the whole network, and
nothing narrows it.

That makes server-side request forgery (SSRF) easy. A service that fetches a URL
its caller supplied can be sent to an address only the host reaches: a database
on its own network, an admin page on its loopback, or the metadata server of its
cloud, which hands out credentials.

The program cannot defend itself well. It sees the name in the URL, not the
address the host connects to, and a public name may resolve to a private
address. The
[OWASP cheat sheet](https://cheatsheetseries.owasp.org/cheatsheets/Server_Side_Request_Forgery_Prevention_Cheat_Sheet.html)
therefore asks for two things: check the resolved address, and connect to that
address without resolving the name again. Only the host can do both.

Some programs do need such an address. A service on Google Cloud reads its
credentials from the metadata server, and many connect to a database on a
private network. So the host needs a default that refuses, and a way to grant.

## Decision

### The default reaches public addresses alone

A guest reaches the public internet and nothing else, unless a grant says
otherwise. The rule is the same for every subcommand, since one rule is easier to
remember than one for each.

The cost is that a program calling a server on the same machine needs a grant.
The refusal prints the option to add.

### Two options state the grant

| Options                                          | What the guest reaches        |
| ------------------------------------------------ | ----------------------------- |
| none                                             | public addresses              |
| `--no-net`                                       | nothing                       |
| `--net all`                                      | every address                 |
| `--net public --net metadata.google.internal:80` | public addresses and that one |
| `--net api.example.com:443`                      | that one alone                |

`--net` repeats, and the grants given replace the default, as `--dir` and
`--no-dir` do. `--no-net` beside `--net` is an error.

A grant is one of these:

- `public` or `all`.
- A host name, compared without regard to case. It does not cover subdomains.
- An IP address, with an IPv6 one in brackets.
- A range of addresses in CIDR notation, such as `10.0.0.0/8`.

Each but `public` and `all` may end in `:` and a port. Without one, the grant
covers every port.

An `--allow-net` with a `--deny-net` was rejected. Two lists need a rule for which
one wins, and an exception to `public` is the only case they would add.

### What is public

An IPv4 address is public unless one of these holds it:

- A block of IANA's
  [special-purpose registry](https://www.iana.org/assignments/iana-ipv4-special-registry/)
  that is not marked globally reachable. Where blocks nest, the smallest one
  holding the address decides.
- The multicast block, `224.0.0.0/4`.

An IPv6 address is public if it lies in `2000::/3`, the one block IANA assigns
global unicast addresses from, and no block of the
[IPv6 registry](https://www.iana.org/assignments/iana-ipv6-special-registry/)
excludes it by the same test. 6to4 and Teredo, which the registry marks neither
way, are excluded.

An IPv6 address that carries an IPv4 one is judged by the IPv4 one. These are the
IPv4-mapped addresses, `::ffff:0:0/96`, and the NAT64 ones, `64:ff9b::/96`.

`wado` already judges addresses for the redirects of a remote module. That check
uses the same function.

### The address is checked where the connection is made

- `wasi:http`: the host resolves the name, drops the addresses no grant covers,
  and connects to what is left. The name is not resolved again.
- `wasi:sockets`: the host checks the address of each TCP connection and of each
  UDP datagram sent.

A redirect needs no rule of its own. The guest follows one by a new request,
which is checked in turn.

A granted name covers what it resolves to, private addresses included. An HTTP
request names its host, so the name is compared as it is. A socket names only an
address, so the host resolves the granted names and compares the results. An
address that matched stays granted while the program runs, since a lookup for
every datagram would slow a stream to the pace of the resolver.

Listening is not restricted, since an incoming connection is not SSRF. Only
`--no-net` refuses it, along with name lookup. The port `wado serve` listens on
is the host's own.

### A refusal says how to grant

The guest learns an error code: `HTTP-request-denied` from `wasi:http`, and
`access-denied` from `wasi:sockets`. The host prints the rest to its own stderr:

```text
error: network access refused: metadata.google.internal:80 (169.254.169.254) is not a public address
If this program is meant to reach it, run with:
  --net public --net metadata.google.internal:80
```

- The options are the whole grant: what is in force, and the one that is missing.
  They can be pasted as they are. A host that no grant can name, such as
  `$(reboot)`, gets no options: a service's caller may have written it for a
  shell to run.
- The guest is not told the address. A service tends to repeat an error to its
  caller, who may be probing the network.
- In a service, the caller may have chosen the destination. So the message asks
  whether the program is meant to reach it, and appears once per destination. The
  host keeps a bounded number of destinations, and is silent past it.

### A child process gets the network under `--net all`

The sandbox of [`core:process`](./wep-2026-10-21-core-process.md) gives a child
the whole network or none. A child with the network would go around its guest's
grant, so it has the network only when the guest has all of it.

A guest whose child runs `curl` or `git fetch` therefore needs `--net all`. This
also lifts the limit on the guest itself.

A proxy that filters for both would avoid that. It is not planned. It reaches only
the tools that obey `HTTPS_PROXY`, which leaves out `ssh` and database clients,
and each platform's sandbox would have to close every other way out.

### A package states what its tests reach

A test of a server connects to its own machine. The manifest grants it, in the
syntax of `--net`:

```toml
[test]
net = ["public", "localhost"]
```

An empty list is `--no-net`. `--net` or `--no-net` on the command line replaces
the list.

Only `wado test` reads it. Under the other subcommands the user decides what a
program reaches, and a program that granted itself the network would take that
away.

### An executable carries its grant

An executable from [`wado exe`](./wep-2026-11-29-native-executables.md) leaves
every argument to the program, so it takes no option. `wado exe` takes `--net` and
`--no-net` instead, and the executable holds the grant they state. Its refusal
names the `wado exe` options to rebuild with.

## Roadmap

- [x] Judge an address in one function of `wado-host`, which the redirects of a
  remote module use too.
- [x] Hold `wasi:http` and `wasi:sockets` to the grant, and print the refusal.
- [x] Add `--net` and `--no-net` to every subcommand that runs a guest.
- [x] Give a child the network under `--net all` alone.
- [x] Read `[test].net`, and state it in the specification.
- [x] Embed the grant in an executable.

## Known gaps

- A cloud may serve something private at a public address. Azure's platform
  service at `168.63.129.16` is one. So is any public address of the host itself.
- Under a grant of names alone, a guest may still look up any name, and so send
  data out through DNS.
- A name whose DNS answer rotates may resolve to other addresses for the guest
  than for the host. A socket to one of them is then refused.
