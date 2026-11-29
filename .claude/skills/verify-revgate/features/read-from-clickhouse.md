# Read the spans from ClickHouse

`revgate compare`, `revisions`, `doctor`, and `trace` read the spans from the table of the OpenTelemetry Collector `clickhouse` exporter when `--store clickhouse` or `REVGATE_STORE=clickhouse` is set. The output, the verdict, and the exit code are the ones that the same spans give in `imbhd`. The user and the password come only from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD`, travel in headers, and appear in no output.

## Sub-features

- Every journey of `compare`, `revisions`, `doctor`, and `trace` that `scripts/verify journeys` runs against `imbhd` runs again against ClickHouse as `clickhouse-<journey>`, and passes when the exit code and stdout are byte for byte the same. A journey that `imbhd` fails passes when the ClickHouse error starts with `ClickHouse` and holds the text that the journey wants.
- `clickhouse-tls-private-ca`, `clickhouse-tls-untrusted-ca`, and `clickhouse-tls-imbh-ca-file-only` reach ClickHouse through the TLS proxy with `--clickhouse-ca-file`, without a CA file, and with only `--imbh-ca-file`.
- `clickhouse-database-and-table` reads the same spans from another database and table that a second exporter writes, with `--clickhouse-database` and `--clickhouse-table`.
- `clickhouse-unknown-table` reports `query_failed` with `Code: 60`, and `clickhouse-wrong-password` reports `query_failed` with `Code: 516`.
- `compare-quoted-route` and its twin select the spans of the route `GET /o'brien\N\` in both stores.
- `clickhouse-send-then-compare` judges the run that `send` sent to the stand-in app.
- `clickhouse-no-password-in-evidence` finds no password in any file of the evidence.
- The flags, the variables, the headers, the SQL, and the parameters that ClickHouse receives are proven by `cargo test --test clickhouse` against a fake ClickHouse.

## How to get to it (user POV)

- Set `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD`, then run `revgate compare --store clickhouse --clickhouse-url http://<host>:8123 ...`. `--clickhouse-database` and `--clickhouse-table` default to `otel` and `otel_traces`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed the `launch: ClickHouse (...)` and `launch: the Collector (...)` lines. With the default port, ClickHouse answers at `http://127.0.0.1:14322` and the Collector takes OTLP/HTTP at `http://127.0.0.1:14323`.
- `scripts/verify send` posts every span to `imbhd` and to the Collector. The Collector writes to ClickHouse within a few seconds, so wait until both stores hold the same number of spans before an ad hoc run.

- **Every journey.** Run `scripts/verify journeys`. Each `PASS  clickhouse-<journey>` line has its ClickHouse evidence in the `clickhouse/` directory of the journey.
- **Ad hoc.** `scripts/verify compare` reads `imbhd` only. Run the binary yourself with the read-only user that launch created: `REVGATE_CLICKHOUSE_USER=revgate_reader REVGATE_CLICKHOUSE_PASSWORD="$(cat .verify/revgate-verify-ch/reader-password)" target/debug/revgate compare --store clickhouse --clickhouse-url http://127.0.0.1:14322 --namespace demo --deployment checkout --run-id journey-pass --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100; echo $?`.

## Gotchas

- Every attribute is text in ClickHouse. A run ID or a status sent as a number is a value in ClickHouse and null in `imbhd`, so a journey whose spans record them as numbers does not give the same output in both stores. `scripts/send-spans.py` records the run ID as a string.
- The row number in a `query_failed` error differs between the stores, because they return rows in different orders.
- Never send spans to ClickHouse with `INSERT`. The journeys prove what the exporter writes, so every span goes through the Collector.
- The reader password changes on every `launch`. Read it from the file, and never paste it into a report.
