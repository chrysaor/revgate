<p align="center"><img src="https://raw.githubusercontent.com/chrysaor/revgate/main/assets/logo.svg" alt="revgate" width="300"></p>

# revgate

[![ci](https://github.com/chrysaor/revgate/actions/workflows/ci.yml/badge.svg)](https://github.com/chrysaor/revgate/actions/workflows/ci.yml)

`revgate` tells an agent or a CI job whether a new revision of a Kubernetes Deployment is worse than the revision before it: more HTTP 5xx responses, or, when you ask, a slower p95 latency.

You send the same test requests to both revisions. `revgate` reads the OpenTelemetry traces of those requests from [IMBH](https://github.com/moriyoshi/imbh), from the ClickHouse table of the OpenTelemetry Collector `clickhouse` exporter, or from Grafana Tempo, and answers with one JSON verdict, the trace IDs of failed requests, and an exit code that a script acts on. It does not pause, resume, or undo a rollout. Your script does that, and [`examples/rollout`](examples/rollout) has one.

The default build is a small CLI that reads traces and needs no cluster access. A Kubernetes mode and an MCP server for agents are opt-in features. See [the direction](docs/design.md#direction).

At a terminal, `revgate compare` prints the verdict first and ends with the command to run next. This is the report of a run on kind, where the candidate failed 10 of 100 requests:

```text
$ revgate compare --imbh-url http://127.0.0.1:31461 --namespace demo --deployment checkout \
    --route 'GET /checkout' --run-id kind-regression-20261129T130220 \
    --baseline 596f88bcfc --candidate 6f84cbbccd --expected-per-revision 100 --max-delta-pp 5 --timeout 60s
revgate: query 1: baseline 596f88bcfc observed 100/100, candidate 6f84cbbccd observed 100/100
REGRESSION  the 5xx rate of the candidate rose by more than the allowance

  revision    requests  5xx    rate
  596f88bcfc       100    0   0.00%  baseline
  6f84cbbccd       100   10  10.00%  candidate

  difference  +10 pp
  allowed     5 pp
  resolution  1 pp per failed request
  interval    +3.49 to +16.12 pp (95%)
  expected    100 spans per revision

  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

  evidence
    14d54121a7942cd3b06a37162e22147e  HTTP 500
    21d710929cf44b3f8d589d56b380b7f8  HTTP 500
    22980f610c55eb7a4ff48874f2ca9683  HTTP 500

next
  revgate trace 14d54121a7942cd3b06a37162e22147e --imbh-url http://127.0.0.1:31461
```

The first line is progress on stderr. A pipe, a file, or an agent gets the same report as one JSON object, and `--output json` or `--output text` chooses one. `--output markdown` puts the text in a code block for a CI summary or a pull request comment. The status word and the word `warning` are colored on a terminal, unless `NO_COLOR` is set.

The warning says that 100 requests per revision are too few to tell a rise of 5 points from chance. It does not change the verdict or the exit code. [How many requests](docs/usage.md#how-many-requests) shows how many are enough.

## Why

A rollout that finishes is not a rollout that works. `kubectl rollout status` reports that the new Pods are ready. It does not report that they answer requests correctly. An agent that deploys a change needs a yes or a no that it can act on without reading dashboards or Pod logs.

`revgate` gives that answer from traces. It does not read Pod logs and it does not call the Kubernetes API. Each Pod records one span per request with the revision it belongs to, and `revgate` counts the spans of the two revisions that carry the ID of your test run.

## How it works

```text
 revgate send ──requests with x-revgate-run-id──▶ Service ──▶ Pods of the baseline revision
                                                        └──▶ Pods of the candidate revision
                                                                    │ one SERVER span per request
                                                                    ▼
 revgate compare ──one SQL query, repeated until both sides are complete──▶ imbhd
        │
        ▼
 one report on stdout, JSON or text, and an exit code
```

1. Pause the rollout while both revisions serve, or keep the old revision next to the new one.
2. Send test requests with a run ID that no other run uses, with `revgate send` or a sender of your own. The app, or a Collector in front of it, copies the ID to the span attribute `revgate.run_id`.
3. Run `revgate revisions` to read the two revisions that served the run.
4. Run `revgate compare` with the two revisions and the fewest spans you expect from each.
5. Act on the exit code. Continue the rollout on 0, roll back on 1, and treat every other code as no answer. [Gate a rollout](docs/rollouts.md) does all five steps with a script.

`revgate` polls IMBH until both revisions report at least `--expected-per-revision` spans or `--timeout` is near. It then compares the 5xx rates:

```text
rate     = http_5xx / observed * 100
delta_pp = candidate rate - baseline rate
pass       when delta_pp <= --max-delta-pp
```

`--max-delta-pp` is a plain decimal with at most 9 digits after the point, such as `5` or `0.25`, and the comparison is exact. A baseline of 100 spans with 2 failures and a candidate of 100 spans with 6 failures give a `delta_pp` of 4. That passes with `--max-delta-pp 5` and is a regression with `--max-delta-pp 3`. Failures that the baseline already has do not count against the candidate.

## Quick start

### 1. Install

```sh
cargo install revgate --locked
```

[The releases](https://github.com/chrysaor/revgate/releases) have archives with a built binary for Linux on x86-64 and ARM64 and for macOS on Apple silicon. Each archive has a `.sha256` file. The build needs Rust 1.95 or later.

| Build | Adds |
| --- | --- |
| `--features kubernetes` | `revisions --cluster`, which reads the ReplicaSets of the Deployment from the Kubernetes API, and `compare --cluster`, which judges the rollout in progress without `--baseline` and `--candidate`. |
| `--features mcp` | `revgate mcp`, which serves `compare`, `revisions`, `doctor`, and `trace` as MCP tools. |
| `--no-default-features` | A smaller binary without TLS, which rejects `https://`. |

### 2. Record what revgate reads

Each Pod records one SERVER span per request, named `{method} {route}`, with its namespace, its Deployment, the `pod-template-hash` of its Pod, the HTTP status, and the run ID from the `x-revgate-run-id` request header in `revgate.run_id`. The app sets them with the OpenTelemetry SDK, or a Collector adds them without a change to the app. [What your app must record](docs/usage.md#what-your-app-must-record) has the attribute names, and `revgate doctor` checks the spans that the app already writes.

### 3. Gate a rollout

```sh
NAMESPACE=demo DEPLOYMENT=checkout ROUTE='GET /checkout' \
APP_URL='http://127.0.0.1:8080/checkout?i=5' REVGATE_IMBH_URL=http://127.0.0.1:4318 \
	examples/rollout/deployment.sh set image deployment/checkout checkout=registry.example/checkout:1.2.0
```

The script holds the rollout while both revisions serve, sends 200 test requests with `revgate send`, judges them with `revgate compare`, and then resumes the rollout on a pass, undoes it on a regression, and leaves it paused for a person on anything else. [Gate a rollout](docs/rollouts.md) explains each step and its traps, and has an Argo Rollouts analysis step that does the same.

In a workflow, [the GitHub Action](docs/usage.md#compare-in-github-actions) of this repository installs a pinned release, checks its SHA-256, and runs `compare`.

By hand, the same check is three commands. `send` prints the responses of each revision, and the smaller count is the `--expected-per-revision` that `compare` can reach:

```sh
revgate send --url 'http://127.0.0.1:8080/checkout?i=5' --run-id smoke-42 --count 200 --timeout 60s
revgate revisions --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout'
revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 90 --max-delta-pp 5
```

## Exit codes

| Code | Status | Meaning |
| --- | --- | --- |
| 0 | `pass`, `ok` | The candidate is no worse than the allowance, or the command did its work. |
| 1 | `regression`, `checks_failed` | The candidate is worse than the allowance, or `doctor` found spans that break a check. |
| 2 | none | An argument is missing or malformed. |
| 3 | `inconclusive` | A revision has too few spans for a verdict. |
| 4 | `query_failed` | The trace store did not answer, or its answer could not be read. |
| 5 | none | revgate could not write its report. |
| 6 | `not_found` | `trace` found no span of the trace. |
| 7 | `cluster_failed` | `--cluster` could not read the Kubernetes API, `compare --cluster` or `gate` found no rollout in progress, or `gate` could not write the Deployment. |
| 8 | `incomplete` | `send` did not get a response to every request. |

Continue a rollout on 0, roll it back on 1, and treat every other code as no answer.

## Commands

| Command | What it does |
| --- | --- |
| [`send`](docs/usage.md#send-the-test-requests) | Sends test requests with a run ID and counts the responses of each revision. |
| [`revisions`](docs/usage.md#list-the-revisions) | Lists the revisions that served a run, oldest first. |
| [`gate`](docs/usage.md#gate-the-rollout-in-progress) | Sends the test requests to a paused rollout, judges it, and resumes it on a pass or undoes it on a regression. Needs the `kubernetes` feature. |
| [`compare`](docs/usage.md#compare-two-revisions) | Judges the candidate against the baseline, on up to 32 routes, by the 5xx rate and optionally by [the p95 latency](docs/usage.md#judge-the-p95-latency). |
| [`trace`](docs/usage.md#read-a-failed-trace) | Prints the spans and exceptions of one trace, such as a trace ID from `evidence`. |
| [`doctor`](docs/usage.md#check-what-your-app-records) | Checks that the spans of a Deployment record what `compare` needs. |
| [`mcp`](docs/usage.md#serve-the-tools-over-mcp) | Serves `compare`, `revisions`, `doctor`, and `trace` as MCP tools. Needs the `mcp` feature. |
| `schema` | Prints the JSON Schema of the output of a command. The schemas are also in [`schema/`](schema). |
| [`completions`](docs/usage.md#tab-completion) | Prints the tab completion script of bash, zsh, or fish. |

Every command that reads traces takes `--store clickhouse` to [read them from ClickHouse](docs/usage.md#read-the-spans-from-clickhouse). stdout carries one report, JSON in a pipe and text at a terminal, and progress goes to stderr. A command never prompts and ends within `--timeout`.

## Limits

- It compares HTTP 5xx responses, and the p95 latency with `--max-p95-increase-pct`. 4xx responses and gRPC status codes are not part of the verdict.
- One command judges at most 32 routes.
- It reads traces from IMBH, from the table of the ClickHouse exporter, or from Tempo, over `http://` or `https://`. It sends a user and a password to ClickHouse only, and no other credential, so a proxy that asks for a token or a client certificate rejects it.
- It counts every span that it finds, so the app must keep every trace of a test run.
- `send` sends test requests, not load, to one URL. Only `gate`, in a build with the `kubernetes` feature, changes a rollout: it resumes or undoes a Deployment, and never pauses one.
- It is not a statistical test. The verdict compares the counts, and `warnings` only reports when chance can decide it. With 100 requests per revision, one failed request moves the rate by one percentage point. Choose `--expected-per-revision` from [How many requests](docs/usage.md#how-many-requests).

## Documentation

- [Use revgate](docs/usage.md): each command, its output, and its exit codes, and how many requests a run needs.
- [Gate a rollout](docs/rollouts.md): the whole check with a Deployment and with Argo Rollouts, and its traps.
- [Collect the attributes](docs/collector.md): a Collector setup for an app without a change.
- [The design](docs/design.md), [the architecture](docs/architecture.md), and [the tests](docs/testing.md). The commands pass their tests against a fake `imbhd`, against a real `imbhd` 0.9.0 and a real ClickHouse behind a real Collector, and on kind clusters with Kubernetes 1.37.0 and 1.35.8, where a sample app on a real Deployment records the spans during rolling updates.
- [CHANGELOG.md](CHANGELOG.md).

## Contribute

Read [CONTRIBUTING.md](CONTRIBUTING.md). Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
