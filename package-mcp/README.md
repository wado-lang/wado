# mcp — An MCP Server from Wado Types

Write a [Model Context Protocol](https://modelcontextprotocol.io/) server by
declaring one variant. Each case is a tool, and its payload the tool's
arguments. The list a client reads, the check of a call and the dispatch all
follow from that type.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { About, answer, Server } from "wado-lang:mcp";

/// Each case is a tool, and its payload the arguments.
pub variant Tool {
    /// Count a text
    ///
    /// Count the words or the characters of a text.
    #[wire(name = "text.count")]
    Count(Count),
}

pub struct Count {
    /// The text to read.
    pub text: String,
    /// What to count.
    pub unit: Unit = Unit::Words,
}

#[wire(name_policy = "camelCase")]
pub enum Unit {
    Words,
    Characters,
}

pub struct TextServer {
}

impl Server for TextServer {
    type Tool = Tool;

    fn about(&self) -> About {
        return About { name: "text", version: "1" };
    }

    fn call(&mut self, tool: Tool) -> Result<String, String> {
        let Count({ text, unit }) = tool;
        if text.is_empty() {
            return Result::Err("`text` is empty");
        }
        return Result::Ok(match unit {
            _::Words => `${text.split_whitespace().count()} words`,
            _::Characters => `${text.chars().count()} characters`,
        });
    }
}
```

## Tools

| Wado                  | What the client sees                                                                            |
| --------------------- | ----------------------------------------------------------------------------------------------- |
| a case's wire name    | the tool's name                                                                                 |
| a case's `///`        | its description, whose first paragraph is the title where it is one line and more text follows  |
| a case's payload      | its arguments: a struct as visible as each of its fields, or nothing for a tool that takes none |
| a field's wire name   | the argument's name                                                                             |
| a field's `///`       | the argument's description                                                                      |
| a field's default     | the argument's default, and that it may be left out                                             |
| an `Option<T> = null` | an argument of type `T` that may be left out                                                    |

A rule on an argument is a type. `Count<B>` is a number within the bounds `B`
gives, `AtLeastOne<T>` a list that is not empty, and `Text<F>` text that the form
`F` reads, such as `Filled`, which is anything but blank.
[Jade](../package-jade/README.md#deriving-a-schema) derives the schema, so any
other type with rules of its own implements Jade's `JsonSchema` and
`core:serde`'s `Deserialize`.

`call` is reached only with arguments that fit. Any other call is answered by an
error the model can act on, such as `unit: unknown variant: lines; expected words, characters`. An argument the tool does not have is an error too, and so is an unknown field of a struct that an argument is or lists.

`hints` says what a client may assume of a tool, such as that it only reads.

## Serve

Over stdio, for a client that starts the server itself:

```text
export fn run() with (Stdin, Stdout) {
    let mut server = TextServer {};
    serve_stdio(&mut server);
}
```

Over Streamable HTTP, at `/mcp` unless `HttpOptions` says otherwise:

```text
export async fn handle(request: Request) -> Result<Response, ErrorCode> with (Request, Response, MonotonicClock) {
    let mut server = TextServer {};
    let [response, pending] = respond(&mut server, move request);
    task return Result::<Response, ErrorCode>::Ok(move response);
    (move pending).send();
}
```

A request with an `Origin` header is refused, so a web page cannot call the
server.

`answer` is the protocol alone, one message in and its answer out. A test calls
it without a transport, as [Skein](../package-skein/README.md)'s do. `test_call`
writes the message of a tool's call, `test_message` that of any other request, and
`test_outcome` reads what a call returned.

## Protocol

The server speaks revision
[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) alone. A
client that opens with the `initialize` handshake of an earlier revision gets an
error naming the supported version.

Of what a server may offer, it offers tools, and results of text.

`subscriptions/listen` reports `notifications/tools/list_changed` once, as the
subscription begins: the tools change only with the server, so a client that has
just subscribed may hold an earlier server's. Over HTTP a subscription ends
after 90 seconds, and the client opens another.
