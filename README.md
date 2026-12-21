<h1 align="center"><img src="https://raw.githubusercontent.com/chrysaor/revgate/main/assets/logo.svg" alt="revgate" width="300"></h1>

<p align="center"><strong>Compare two Kubernetes revisions before you promote a rollout.</strong></p>

<p align="center">
  <a href="https://github.com/chrysaor/revgate/actions/workflows/ci.yml"><img src="https://github.com/chrysaor/revgate/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  &nbsp; <a href="#quick-start">Quick start</a> · <a href="docs/rollouts.md">Rollout guide</a> · <a href="docs/usage.md">CLI reference</a> · <a href="https://github.com/chrysaor/revgate/releases">Releases</a>
</p>

`revgate` is a Rust CLI that compares HTTP 5xx rates and optional [p95 and p99 latency](docs/usage.md#select-tagged-percentiles) across up to 32 routes. It reads OpenTelemetry data and returns a verdict, an exit code and trace IDs for investigating failures.

![GET /checkout on kind. The baseline returned zero HTTP 5xx responses in 100 requests and the candidate returned ten. The increase of 10 percentage points exceeds the 5-point allowance. Regression, exit 1.](https://raw.githubusercontent.com/chrysaor/revgate/main/docs/assets/checkout-verdict.svg)

Each square is one request in a [kind test](docs/testing.md). The candidate returned 10 HTTP 5xx responses and the baseline returned none. The rate rose by 10 percentage points (pp), twice the allowance, so `compare` exited with **1**. [Choose a sample size](docs/usage.md#how-many-requests) before you run the check.

## Quick start

**Try four local outcomes.** With Rust 1.95 or later and a POSIX shell, run this from a source checkout. The first build downloads dependencies. No database, cloud account or cluster is needed.

```sh
sh scripts/quickstart.sh
```

Use [the pipeline command](docs/usage.md#evaluate-a-finite-pipeline-run) to compare stdin, a file or mounted logs and replay a saved baseline without a database.

The [pipeline example](examples/pipeline/README.md) prints four JSON reports. A complete run passes (0). One new 503 causes a regression (1). Raising the minimum above the sample count or interrupting the stream holds promotion (3). The demo itself exits 0 when all four outcomes match. Never use its exit code to promote a deployment.

### Install the CLI

Install with Rust 1.95 or later, or [download a binary](https://github.com/chrysaor/revgate/releases).

```sh
cargo install revgate --locked
```

For a trace-based comparison, keep both revisions serving and record [one SERVER span per request](docs/usage.md#what-your-app-must-record). Your app or [Collector](docs/collector.md) must copy the `x-revgate-run-id` header to `revgate.run_id`. Keep every trace in the run.

**1. Send test requests and identify the revisions.** This example uses a local checkout service and [IMBH](https://github.com/moriyoshi/imbh). Use a fresh run ID each time.

```sh
export REVGATE_IMBH_URL=http://127.0.0.1:4318
RUN_ID="checkout-$(date +%s)-$$"

revgate send --url 'http://127.0.0.1:8080/checkout?i=5' \
  --run-id "$RUN_ID" --count 300 --timeout 60s &&
revgate revisions --namespace demo --deployment checkout \
  --run-id "$RUN_ID" --route 'GET /checkout'
```

**2. Compare the revisions.** Replace the example hashes with the baseline and candidate from `revisions`. Stop if any probe went unanswered or either revision is missing.

```sh
revgate compare --namespace demo --deployment checkout \
  --run-id "$RUN_ID" --route 'GET /checkout' \
  --baseline 596f88bcfc --candidate 6f84cbbccd \
  --expected-per-revision 100 --max-delta-pp 5 --timeout 60s
```

The 100-request minimum applies to **each revision on each route**. A 210/90 split is inconclusive even if all 300 requests completed. A rise of exactly 5 pp is within the allowance.

## Exit codes

`compare` is read-only. It prints text at a terminal and JSON in a pipe. Progress goes to stderr. Use [Markdown output](docs/usage.md#write-the-report-as-markdown) for CI summaries. The optional [offline reporter](https://github.com/chrysaor/revgate/tree/main/report) turns one saved verdict into HTML, Markdown and presentation JSON.

| `compare` exit | Verdict | Rollout policy |
| --- | --- | --- |
| **0** | `pass` | Continue only after confirming the evidence is complete. |
| **1** | `regression` | Roll back. Inspect the failed requests with [`revgate trace`](docs/usage.md#read-a-failed-trace). |
| **3** | `inconclusive` | Hold. Check the sample count and availability of latency data. |
| **Other** | Argument, query, output or cluster error | Hold. Resolve the error before retrying. |

Warnings alone do not change the exit code. Use [`--strict`](docs/usage.md#fixed-look-confidence-policy) to hold an unresolved fixed-sample comparison. Add an [absolute 5xx ceiling](docs/usage.md#absolute-http-5xx-ceiling) to catch high error rates even when the difference is small. [`send`](docs/usage.md#send-the-test-requests) exits with 8 if any request went unanswered.

## Data sources

| Input | When to use it |
| --- | --- |
| [IMBH](docs/usage.md#compare-two-revisions), [ClickHouse](docs/usage.md#read-the-spans-from-clickhouse) or [Grafana Tempo](docs/usage.md#read-the-spans-from-tempo) | Compare traces from a test run. Use [`doctor`](docs/usage.md#check-what-your-app-records) to check span attributes. |
| [IMBH metrics](docs/usage.md#count-the-requests-from-metrics) | Count requests from histograms when traces are sampled. Keep spans for evidence and p95. |
| [Live traffic](docs/usage.md#judge-live-traffic) | Compare a fixed window with IMBH, [Prometheus](docs/usage.md#aligned-prometheus-counters) or [ClickHouse](docs/usage.md#aligned-clickhouse-counters). The latter two require aligned counters and can check [response deadlines](docs/usage.md#live-deadline-buckets). |

## Automate a rollout

- **CI** — Use the [GitHub Action](docs/usage.md#compare-in-github-actions) or the [Deployment and Argo Rollouts examples](docs/rollouts.md). The default CLI needs no cluster credentials.
- **Kubernetes** — Build with `--features kubernetes` to [discover revisions](docs/usage.md#add-what-the-cluster-knows). Only [`revgate gate`](docs/usage.md#gate-the-rollout-in-progress) writes to a Deployment. It can resume or undo an already paused rollout. Preview the action with `--dry-run`.
- **Agents** — Build with `--features mcp` to expose `compare`, `revisions`, `doctor` and `trace` through the [MCP server](docs/usage.md#serve-the-tools-over-mcp).

## Documentation

[Commands and flags](docs/usage.md) · [JSON schemas](schema/) · [Design](docs/design.md) · [Architecture](docs/architecture.md) · [Testing](docs/testing.md) · [Changelog](CHANGELOG.md)

## Contribute

Read [CONTRIBUTING.md](CONTRIBUTING.md). Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
