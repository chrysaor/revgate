# Read the spans from Tempo

`revgate compare`, `revisions`, `doctor`, and `trace` read the spans from Grafana Tempo when `--store tempo` or `REVGATE_STORE=tempo` is set. The output, the verdict, and the exit code are the ones that the same spans give in `imbhd`, except for a status recorded as a string, which a Tempo search shows as no value.

## Sub-features

- Every journey of `compare`, `revisions`, `doctor`, `trace`, and the MCP server that `scripts/verify journeys` runs against `imbhd` runs again against Tempo as `tempo-<journey>`, and passes when the exit code and stdout are byte for byte the same. A journey that `imbhd` fails passes when the Tempo error starts with `Tempo` and holds the text that the journey wants.
- The journeys that record a status as a string have their own Tempo result in `scripts/verify`, which names each one.
- The flags, the TraceQL, the window, and the paths that Tempo receives are proven by `cargo test --test tempo` against a fake Tempo, and the parsing of real answers by the unit tests in `src/tempo.rs`.

## How to get to it (user POV)

- Run `revgate compare --store tempo --tempo-url http://<host>:3200 ...`. `--tempo-window` sets how far back each search looks, one hour by default.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed the `launch: Tempo (...)` line. With the default port, Tempo answers at `http://127.0.0.1:14325`.
- `scripts/verify send` posts every span to `imbhd` and to the Collector, which exports it to ClickHouse and to Tempo. A span shows in a Tempo search some seconds later, so wait until both stores hold the same number of spans before an ad hoc run.

- **Every journey.** Run `scripts/verify journeys`. Each `PASS  tempo-<journey>` line has its Tempo evidence in the `tempo/` directory of the journey.
- **Ad hoc.** `target/debug/revgate compare --store tempo --tempo-url http://127.0.0.1:14325 --namespace demo --deployment checkout --run-id journey-pass --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100; echo $?`.

## Gotchas

- Tempo drops the spans of more than `max_traces_per_user` live traces, 10000 by default, with the reason `live_traces_exceeded`. The journeys send more, so `scripts/verify` raises the limit in the configuration of Tempo. Read `tempo_discarded_spans_total` at `/metrics` when Tempo holds fewer spans than `imbhd`.
- A search shows the leading zeros of a trace ID cut off. Compare trace IDs from the output of `revgate`, which restores them.
