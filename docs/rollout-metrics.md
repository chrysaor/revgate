# Choosing rollout metrics

For a comparison against the baseline, see [live percentile bounds](usage.md#compare-live-percentiles). The objectives below use fixed deadlines.

For a live rollout, start with one customer-facing route, a minimum request count for **each** revision, a 5xx budget and a latency objective. Decide these before the run. A canary receiving 1% of traffic will often need a longer observation window than blue-green traffic split evenly.

For a saved CLI verdict, install the [offline reporter](https://github.com/chrysaor/revgate/tree/main/report) separately. It renders the recorded checks without a store connection.

## One query and a Markdown report

The Rust example runs from this checkout. It uses the [aligned counters](usage.md#aligned-prometheus-counters) of Prometheus or [ClickHouse](usage.md#aligned-clickhouse-counters). It needs no cluster credentials. Build once and call the binary directly so the caller receives its exit code.

```sh
cargo build --locked --example rollout_report
export REVGATE_OBJECTIVES='{"p95":{"ms":250,"mode":"report"},"p99":{"ms":2000,"mode":"required"}}'
target/debug/examples/rollout_report compare \
  --namespace demo --deployment checkout --route 'GET /checkout' \
  --baseline blue --candidate green --baseline-pods a,b --candidate-pods c,d \
  --expected-per-revision 1000 --max-delta-pp 0.02 --max-5xx-pct 0.5 --ceiling-scope both \
  --live 15m --until 2026-01-01T00:00:00Z \
  --prometheus-url http://127.0.0.1:9090 > rollout.md
```

Replace the sample inventory, times, limits and origin. For ClickHouse replace the Prometheus option with `--store clickhouse --clickhouse-url http://127.0.0.1:8123 --clickhouse-metrics-table snapshots`. Use a fully ingested window with stable Pod identities. See [the exact deadline examples](usage.md#check-p95-and-p99-deadlines-together).

Select p95, p99 or both. Omit an objective to disable it. Each selected objective needs a positive integer deadline in milliseconds and an explicit mode. Use `required` to block on a breach or missing evidence. Use `report` to observe an objective without giving it a vote. A missing advisory bucket can coexist with a passing required check. Invalid data or an unavailable query invalidates the snapshot. Request coverage, the sample floor and 5xx checks always apply. The example rejects strict mode, automatic cluster selection and separate deadline flags.

Every row reports counts for the baseline and candidate, in that order. A latency row counts requests within the deadline. Only the candidate must meet the percentage. Both revisions must have the required evidence. Latency includes 5xx. Every required check on every route must pass. Exit 0 means pass, 1 regression, 2 invalid configuration, 3 inconclusive, 4 query failure and 5 report write failure. Only consider a complete successful invocation. A known regression remains visible when another check is inconclusive. The example writes Markdown only and never changes a Deployment.

## Which signals deserve a vote?

| Signal | Use | What could mislead a rollout |
| --- | --- | --- |
| Request volume and coverage | Require both revisions, every route and the expected replicas over the same fixed window. | A healthy high-volume route can hide a silent low-volume one. |
| 5xx relative change and absolute ceiling | Check both. Use both-revision scope to hold on an unhealthy baseline. | An absolute outage can look like a relative improvement. |
| p95 and p99 deadlines | Count requests at exact bucket boundaries. Aggregate counts across Pods before dividing. | Averaging Pod percentiles gives a low-traffic replica too much weight. |
| Client timeouts, retries and incorrect successful responses | Measure at the caller or with an independent synthetic journey. | A server cannot count requests that never reached it. |
| Saturation, restarts and readiness | Start with diagnostic context and require revision ownership before using an independent safety check. | HPA changes or a shared dependency can affect both revisions. |
| Error budget burn | Track short and long windows separately from rollout comparisons. | A low-traffic canary can exhaust a short-window budget in one event. |

The last three rows describe external signals. They are outside the example. A passing observed fraction gives no confidence guarantee about the next request. A threshold such as 99% is a service objective, not a statistical confidence level.

## Design references

- [Google SRE on the four golden signals](https://sre.google/sre-book/monitoring-distributed-systems/) and [low-traffic SLOs](https://sre.google/workbook/alerting-on-slos/) explain the limits of single-window alerts.
- [Argo Rollouts analysis](https://argo-rollouts.readthedocs.io/en/stable/features/analysis/) keeps an inconclusive result distinct from success and failure. [Flagger metrics](https://docs.flagger.app/usage/metrics) combine HTTP checks with service-specific objectives.
- [Prometheus histograms](https://prometheus.io/docs/practices/histograms/) describe interpolation error. [OpenTelemetry HTTP metrics](https://opentelemetry.io/docs/specs/semconv/http/http-metrics/) recommend explicit boundaries in seconds. The examples require custom aligned series. Configure an exact 2 s boundary since the recommended list jumps from 1 s to 2.5 s.

## Export an offline HTML report

Create a private output directory for each invocation and set `REVGATE_REPORT_DIR` to it before running the example. The program publishes `rollout.html` there. Set `REVGATE_REPORT_FORMAT=json` to write the same report as JSON on stdout or leave it unset for Markdown. Both formats and the HTML use one evaluation. These variables belong to the checkout example. They do not affect the installed CLI.

The report starts with the verdict and blocking checks, followed by the selected policy, coverage and counts. Unknown means the observation was unavailable. Omitted means the policy did not request that objective. The HTML needs no network or JavaScript. Use the browser print dialog for A4 or Letter PDF output. Share only after reviewing the route labels. Use normalized routes without identifiers or credentials. Query parameters and URL-like routes are redacted.

Use a dedicated local directory with locking and atomic rename support. After it acquires the directory lock, the program replaces an old result with a hold page before parsing arguments. A completed page replaces the hold only after stdout succeeds. On a lock or filesystem error a prior file can still exist. Always verify the exit code of the current job before using its artifact. No upload occurs.

## Replay fixed SLO windows

Run `cargo run --locked --example windows < examples/windows/pass.json` from source. This optional Rust example adds a required check to an existing decision. Never promote on this output alone. A trusted producer must pin the rollout, revisions, routes, policy and clock, verify coverage and freeze counts before evaluation. Include every mandatory route even when evidence is unavailable. This example cannot detect a producer omitting a route from the plan or falsely asserting completeness.

Set times in seconds. Skip warmup after start, then collect 2–256 adjacent equal windows per route, in order. Use counter differences between each pair of boundaries. Only complete windows with a finalization time from end through now count. Emit a non-complete quality for resets, partial queries or unknown coverage. Missing, repeated, displaced, delayed or extra windows hold. Retry the same plan only to fill missing observations. Never replace finalized observations, slide boundaries or restart the clock. Stop at the first complete evaluation or at start plus max_wait, whichever comes first. At or beyond that deadline the outcome is always hold.

Both revisions must reach min in **each** window. Candidate share of combined requests must be within tolerance_bps of candidate_bps in basis points. Burn is candidate HTTP 5xx divided by all observed candidate HTTP requests, divided by the allowed error fraction (budget_ppm / 1,000,000). For example, a 99.9% objective allows 1,000 ppm. Sum counts before division. Compare exact integers, using floating point only for display.

- Regression requires burn at or above both limits over the last short windows and all windows, plus at least consecutive trailing windows individually at or above short_limit.
- A breach of either aggregate or the latest window alone holds. An earlier spike can recover when both aggregates and the last window clear.
- All routes must pass. Hold takes precedence over regression across routes. Exit codes are 0 for pass, 1 for regression, 2 for invalid input and 3 for hold. Input is limited to 4 MiB and 32 routes.

Following the [Google SRE Workbook](https://sre.google/workbook/alerting-on-slos/), evaluate the two time scales together. This is a single fixed decision with no repeated confidence claim. Run `cargo test --locked --example windows seeded_frozen_trials -- --nocapture` to reproduce these synthetic results with seed 134 and the [example settings](../examples/windows/pass.json). Each trial uses four independent 1,000-request candidate windows with matching baseline volume.

| Candidate error probability | Pass | Hold | Regression |
| --- | ---: | ---: | ---: |
| 0.1% (healthy) | 975 | 25 | 0 |
| 0.6% (sustained incident) | 0 | 284 | 716 |

There were 25 false holds and zero observed false promotions in these two sets of 1,000 trials. Correlated bursts, skewed traffic and delayed ingestion can change both rates. Calibrate against local history before selecting thresholds.
