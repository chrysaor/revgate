# Serve the tools over MCP

`revgate mcp`, in a build with the `mcp` feature, serves `compare`, `revisions`, `doctor`, and `trace` as MCP tools over stdio. The flags of `mcp` fix the store, and the result of a call is the JSON report of the command.

## Sub-features

- `mcp-compare-same-as-cli` calls `compare` with the arguments of the journey `compare-regression`, by MCP 2026-07-28, and the text of the result and its `structuredContent` equal the stdout of that journey.
- `mcp-revisions-same-as-cli` does the same for `revisions` and the journey `revisions-oldest-first`.

## How to get to it (user POV)

- Build with `cargo build --features mcp`, then start `revgate mcp --imbh-url <url>`, or `revgate mcp --store clickhouse --clickhouse-url <url>` with the user and the password in the environment, from an MCP client.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold. `scripts/verify launch` builds `target/mcp/debug/revgate` with the `mcp` feature.

- **All scripted cases.** Run `scripts/verify journeys`. The lines `PASS  mcp-compare-same-as-cli`, `PASS  mcp-revisions-same-as-cli`, and each of them with the `clickhouse-` prefix appear.
- **One call by hand.** After `scripts/verify send case-m1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:10`, write one line to `target/mcp/debug/revgate mcp --imbh-url http://127.0.0.1:14319`: `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},"name":"compare","arguments":{"namespace":"demo","deployment":"checkout","run_id":"case-m1","route":["GET /checkout"],"baseline":"aaaaaaaaaa","candidate":"bbbbbbbbbb","expected_per_revision":100,"max_delta_pp":"5","timeout":"3s"}}}`. The reply has `"isError":false` and `structuredContent` with `"status":"regression"`.

## Gotchas

- A call reads the store of the server. A tool has no store argument.
- `isError` is true only for `query_failed`. A regression is an answer.
- The journeys reuse the stdout of other journeys, so they run after them.
