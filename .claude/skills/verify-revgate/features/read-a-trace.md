# Read a trace

`revgate trace <trace-id>` prints the spans of one trace from IMBH as one JSON object, with the kind, service, start time, duration, status, HTTP status, revision, and the type and message of each exception event of every span. A caller passes it a trace ID from the `evidence` of `compare` and reads why that request failed. The output is bounded, and the text that the app wrote is untrusted.

## Sub-features

- `trace-exception` reads a trace whose root holds an exception message with quotes, a backslash, a line feed, a tab, control characters, a bidirectional override, a line separator, and 2000 more bytes. The message is cut at 1024 bytes with the hidden characters as U+FFFD, the CLIENT child keeps its HTTP 503 and its exception, the stack trace is left out, and `truncated` is true. `scripts/kind-traffic.py trace` rebuilds every span from the rows that `imbhd` stores and compares them with the report.
- `trace-resent` counts the two resent spans of that trace once: `span_count` is 4, and `imbhd` holds 6 rows.
- `trace-truncated` reads a trace of 81 spans. The report keeps 64 with `truncated` true, and both failing spans stay in view, although the CLIENT child starts last.
- `tls-trace-private-ca` reads the trace of `trace-exception` through the TLS proxy, with the CA file named by `REVGATE_IMBH_CA_FILE`.
- `trace-not-found` prints `{"schema_version":1,"status":"not_found","trace_id":"..."}` with exit code 6 for a trace ID that no span has.
- `trace-reject-bad-id` exits 2 with empty stdout for a trace ID followed by a quote and SQL.
- `schema-trace` prints the bytes of `schema/trace.v1.json`.
- `kind-trace` on kind reads the first `evidence` trace of `kind-regression`. Its SERVER span holds the `InjectedFailure` exception that the sample app recorded, with the request index that the sender logged for that trace ID.

## How to get to it (user POV)

- Run `revgate compare ...`, take a `trace_id` from `evidence`, and run `revgate trace <trace-id>`.
- Run `revgate schema trace`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed `launch: imbhd (...) answers at ...`.

- **Every journey.** Run `scripts/verify journeys`. The lines `PASS  trace-exception` through `PASS  schema-trace` appear. `check.txt` in each `trace-*` directory holds one `ok` line per comparison with `imbhd`, and the root of the run holds `trace-sent.json` and `trace-large-sent.json`, the traces that `scripts/send-spans.py --trace` sent.
- **By hand.** Run `scripts/verify send --trace by-hand 3`, which prints the trace ID, then `scripts/verify trace <trace-id>`. The root span `GET /checkout` has `"status_code":"error"`, `"http_status":500`, and the exception `PaymentError`.
- **On kind.** Run `scripts/verify-kind journeys`. The line `PASS  kind-trace` appears, and `stdout.json` in `kind-trace` holds the exception message `injected failure for request <i>: FAIL_PERCENT is 10`.

## Gotchas

- A trace that the app has not exported yet is `not_found`, exit code 6, and not `query_failed`. The command does not poll. Run it again after the exporter has run.
- `scripts/send-spans.py --trace` sends spans with the time of the call. Two calls with one seed send the same IDs with other start times, and `trace` then reports `query_failed` for rows of one span that differ. Use a new seed for each call against one `imbhd`.
- `scripts/kind-traffic.py resend` copies the SERVER spans of a run without their events and status. A resent span of the sample app would differ from its first row in `trace`, so the kind journey reads a trace of `kind-regression`, which resends nothing.
- The sender of the kind journeys sets a `traceparent` with a made-up parent span ID, so the SERVER span of the sample app has a parent that no exporter sent.
