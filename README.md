# revgate

[![ci](https://github.com/chrysaor/revgate/actions/workflows/ci.yml/badge.svg)](https://github.com/chrysaor/revgate/actions/workflows/ci.yml)

`revgate` tells an agent or a CI job whether a new revision of a Kubernetes Deployment returns more HTTP 5xx responses than the revision before it.

You send the same test requests to both revisions. `revgate` reads the OpenTelemetry traces of those requests from [IMBH](https://github.com/moriyoshi/imbh) or from the ClickHouse table of the OpenTelemetry Collector `clickhouse` exporter, compares the 5xx rates, and prints one JSON object with a verdict and the trace IDs of failed requests. At a terminal it prints the same report as text.

The tool stays small by default: it reads traces and needs no cluster access. What costs more, such as a Kubernetes mode or an MCP server for agents, is opt-in. See [the direction](docs/design.md#direction).

The project is at an early stage. `compare`, `revisions`, `doctor`, `trace`, and `send` pass their tests against a fake `imbhd`, against a real `imbhd` 0.9.0 and a real ClickHouse behind a real Collector with spans that a script sends, and on kind clusters with Kubernetes 1.37.0 and 1.35.8, where a sample app on a real Deployment records the spans during rolling updates. See [the design](docs/design.md), [the architecture](docs/architecture.md), and [the tests](docs/testing.md).

`revgate` does not pause or resume a rollout. [Gate a rollout](docs/rollouts.md) shows the whole check, from `kubectl rollout pause` to the verdict and `kubectl rollout resume` or `kubectl rollout undo`, with [scripts](examples/rollout) for a Deployment and for an Argo Rollouts analysis step that the kind test runs as they are written, and a note on Argo CD.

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

The first line is progress on stderr. A pipe, a file, or an agent gets the same report as one JSON object, and `--output json` or `--output text` chooses one. The status word and the word `warning` are colored on a terminal, unless `NO_COLOR` is set.

The warning says that 100 requests per revision are too few to tell a rise of 5 points from chance. It does not change the verdict or the exit code. [How many requests](#how-many-requests) shows how many are enough.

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

## How many requests

The verdict compares the counts as they are. It does not ask whether chance alone could explain them, so with too few requests a flaky test request decides it. `compare` reports two numbers that show how much the counts can tell, and warns when they cannot tell the allowance apart:

- `resolution_pp` is the change of `delta_pp` that one more failed candidate request makes, `100 / observed`. When `--max-delta-pp` is below it, one failed request is a regression, and `warnings` holds `allowance_below_resolution`.
- `interval_pp` is the 95% Agresti-Caffo confidence interval of the difference of the two 5xx rates. When it holds a difference that passes and one that does not, chance alone can decide the verdict, and `warnings` holds `allowance_within_chance`.

A warning never changes the status or the exit code. A script that acts on the exit code acts as before, and a script that wants enough requests can fail on a non-empty `warnings`.

With 100 requests per revision and no failure, the interval is -2.7 to +2.7 points and `--max-delta-pp 0.5` gets both warnings. With 10000 requests it is -0.028 to +0.028 points and gets none. This table gives the fewest requests per revision at which a candidate with the same 5xx rate as the baseline gets no warning, and every larger count gets none either:

| Baseline 5xx rate | 0.1 pp | 0.5 pp | 1 pp | 2 pp | 5 pp |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0% | 2,770 | 552 | 275 | 137 | 53 |
| 0.1% | 8,310 | 552 | 275 | 137 | 53 |
| 1% | 76,130 | 3,118 | 826 | 237 | 53 |
| 5% | 364,964 | 14,607 | 3,663 | 924 | 151 |

The columns are `--max-delta-pp`. A test in `src/verdict.rs` computes the table with the same code as `compare` and fails when this one differs. A candidate whose rate does rise needs more requests than the table gives, because its interval moves toward the allowance. [The design](docs/design.md#resolution-and-chance) explains the choice of the interval.

## Latency

`--max-p95-increase-pct 20` also judges the p95 latency of each route: the candidate p95 may be at most 20% above the baseline p95. The p95 is over the spans without a 5xx, by nearest rank, and the comparison is exact, so an increase of exactly 20% passes. The report adds `max_p95_increase_pct`, a `latency` object with both p95s in nanoseconds, and `regressions`, the checks that regressed: `http_5xx_rate`, `p95_latency`, or both. A route is a regression when either check is. A revision whose every span failed has no p95, and its route is `inconclusive` unless its 5xx rate regressed. With fewer than 72 spans without a 5xx on a revision, `warnings` holds `few_spans_for_p95`. Without the flag, revgate reads no duration and its output does not change. [The design](docs/design.md#p95-latency) explains the choices.

## Install

```sh
cargo install revgate --locked
```

[The releases](https://github.com/chrysaor/revgate/releases) have archives with a built binary for Linux on x86-64 and ARM64 and for macOS on Apple silicon. Each archive has a `.sha256` file.

The build needs Rust 1.95 or later.

### Tab completion

`revgate completions <shell>` prints the completion script of bash, zsh, or fish. It completes the commands, the flags of each command, and the values of `--store`, `--output`, `--method`, and the other flags with a fixed list. A script in a file offers the flags of the version that wrote it, so write it again after an upgrade.

bash, in `~/.bashrc`:

```sh
eval "$(revgate completions bash)"
```

zsh, into a directory of `fpath`, before `compinit` runs in `~/.zshrc`:

```sh
mkdir -p ~/.zfunc
revgate completions zsh >~/.zfunc/_revgate
```

```sh
fpath=(~/.zfunc $fpath)
autoload -U compinit && compinit
```

fish:

```sh
revgate completions fish >~/.config/fish/completions/revgate.fish
```

Each script names the command `revgate`. In fish, the values of `revgate schema` and `revgate completions` are not completed, because the generator completes only the values of flags.

## Send the test requests

`revgate send` sends the requests of a test run, so a script needs no other sender. Each request carries the run ID in `x-revgate-run-id` and a `traceparent` of its own, and each opens its own connection, so kube-proxy spreads the requests over the Pods of both revisions.

```sh
revgate send --url 'http://127.0.0.1:14330/checkout?i=5' --run-id smoke-42 --count 100 --concurrency 4 --timeout 60s
```

This is the output for the sample app on kind during a paused rollout, where the candidate fails every request with `i=5`:

```json
{
	"schema_version": 1,
	"status": "ok",
	"run_id": "smoke-42",
	"requested": 100,
	"sent": 100,
	"answered": 100,
	"truncated": false,
	"revisions": [
		{
			"revision": "5b75b7b4c",
			"answered": 36,
			"statuses": {"500": 36},
			"evidence": [
				{"trace_id": "0034dcf672e3ac6204687aeafa845224", "http_status": 500},
				{"trace_id": "074a76447716279febd4a33f3ca062bb", "http_status": 500},
				{"trace_id": "081c890376a7accc03503f106576d986", "http_status": 500}
			]
		},
		{"revision": "85c9496494", "answered": 64, "statuses": {"200": 64}, "evidence": []}
	]
}
```

- A revision is the `x-revgate-revision` response header, when the app sets it. Responses without it count under `"revision": null`. `answered` of a revision is the count of spans that `compare` will observe, so the smaller one is a good `--expected-per-revision`.
- `--method` (GET by default) and `--header name=value` shape the requests. No request has a body. A redirect is counted, not followed, so the run ID and your headers never reach another host. Header values never appear in the output.
- `--timeout` bounds the whole command. No request starts after it runs out.
- It is not a load generator: it has no rate and measures no latency.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `ok` | Every request got a response, whatever its status. A 5xx is for `compare` to judge. |
| 2 | none | An argument is missing or malformed, such as a header that revgate sets itself. |
| 5 | none | revgate could not encode or write its report. |
| 8 | `incomplete` | Some requests got no response, or the timeout ran out first. `error` says why. Sending again with the same run ID adds to the run. |

Print the JSON Schema of the output with `revgate schema send`. The same schema is in [`schema/send.v1.json`](schema/send.v1.json).

## List the revisions

A revision is the `pod-template-hash` of its ReplicaSet. `revgate revisions` reads the hashes from the same SERVER spans that `compare` counts, so it needs no access to the Kubernetes API. `kubectl get replicasets` shows the same hashes.

```sh
revgate revisions \
	--imbh-url http://127.0.0.1:4318 \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "ok",
	"revisions": [
		{"revision": "64b8d95f77", "observed": 100, "http_5xx": 0, "first_seen": "2026-11-29T02:54:07.224467000Z", "last_seen": "2026-11-29T02:54:09.731052000Z"},
		{"revision": "75bc9649b6", "observed": 100, "http_5xx": 10, "first_seen": "2026-11-29T02:55:12.008113000Z", "last_seen": "2026-11-29T02:55:14.940267000Z"}
	]
}
```

- The list is ordered by `first_seen`, the start of the earliest span of each revision, so the revision that served the run first comes first. During a paused rollout that is the baseline when the run started before the candidate served.
- `observed` and `http_5xx` count each span once, by the rules of `compare`. `first_seen` and `last_seen` are RFC 3339 in UTC with nine fraction digits.
- `--run-id` and `--route` are optional. Without them the command reads every SERVER span of the Deployment.
- The command sends one query and does not poll. It exits with 0 and an empty list when no span matches, with 4 and the `query_failed` object of `compare` when the query fails, and with 2 on an argument error.

Print the JSON Schema of the output with `revgate schema revisions`. The same schema is in [`schema/revisions.v1.json`](schema/revisions.v1.json).

### Add what the cluster knows

The Kubernetes mode is a cargo feature that is off by default. The release archives and a plain `cargo install` leave it out. Build it with:

```sh
cargo install revgate --locked --features kubernetes
```

`revisions --cluster`, or `REVGATE_CLUSTER=1`, then also reads the Deployment and its ReplicaSets from the Kubernetes API, with the current kubeconfig context or with the service account when revgate runs in a Pod. `--kube-context <name>` picks another context. Each revision gets the `deployment.kubernetes.io/revision` number of its ReplicaSet, its replicas, and its ready replicas, and `without_spans` lists the ReplicaSets of the Deployment that served no span of the run:

```json
{
	"schema_version": 1,
	"status": "ok",
	"revisions": [
		{"revision": "64b8d95f77", "observed": 100, "http_5xx": 0, "first_seen": "2026-11-29T02:54:07.224467000Z", "last_seen": "2026-11-29T02:54:09.731052000Z", "replica_set": {"revision": 4, "replicas": 2, "ready_replicas": 2}},
		{"revision": "75bc9649b6", "observed": 100, "http_5xx": 10, "first_seen": "2026-11-29T02:55:12.008113000Z", "last_seen": "2026-11-29T02:55:14.940267000Z", "replica_set": {"revision": 5, "replicas": 1, "ready_replicas": 1}}
	],
	"without_spans": [
		{"revision": "5d4f8c7b9a", "replica_set": {"revision": 3, "replicas": 0, "ready_replicas": 0}}
	]
}
```

- `replica_set` is `null` for a revision whose ReplicaSet the cluster no longer has.
- The mode sends two GET requests and writes nothing. It needs `get` on `deployments` and `list` on `replicasets` in the namespace.
- A Deployment that does not exist, a request that the API server refuses, and an API server that does not answer within `--timeout` give `"status":"cluster_failed"` and exit code 7. A failed IMBH query is still exit code 4, and revgate then does not contact the cluster.
- A build without the feature rejects `--cluster` and `REVGATE_CLUSTER` with exit code 2.
- Without `--cluster`, no command reads the kubeconfig or contacts the cluster, in either build.

## Compare two revisions

```sh
revgate compare \
	--imbh-url http://127.0.0.1:4318 \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 \
	--expected-per-revision 100 --max-delta-pp 5 \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "regression",
	"expected_per_revision": 100,
	"baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0},
	"candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 10},
	"delta_pp": 10,
	"max_delta_pp": 5,
	"resolution_pp": 1,
	"interval_pp": {"low": 3.4878562749526707, "high": 16.119986862302234},
	"warnings": ["allowance_within_chance"],
	"evidence": [
		{"trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "http_status": 500}
	]
}
```

The command writes the JSON object to stdout and progress logs to stderr. It never prompts, and it ends within `--timeout`.

`--imbh-url` accepts `http://` and `https://` addresses. You can set it with the `REVGATE_IMBH_URL` environment variable instead.

Over `https://`, `revgate` verifies the certificate of the server and its host name, and there is no option to turn the check off. By default it trusts the Mozilla root certificates built into the binary, not the trust store of the system. When a private CA signs the certificate of the proxy in front of `imbhd`, pass that CA as a PEM file of at most 1 MiB with `--imbh-ca-file` or `REVGATE_IMBH_CA_FILE`. The file replaces the built-in roots, as `curl --cacert` does:

```sh
revgate compare --imbh-url https://imbh.internal.example --imbh-ca-file ca.pem ...
```

A file that cannot be read or holds no PEM certificate is an argument error with exit code 2. A certificate that the roots do not trust, a certificate for another host name, and a failed handshake are `query_failed` with exit code 4, and `error` names the cause, such as `invalid peer certificate: UnknownIssuer`.

TLS is the default feature `tls`. `cargo install revgate --locked --no-default-features` builds a smaller binary without it, which rejects `https://` with exit code 2.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `pass` | The 5xx rate rose by no more than `--max-delta-pp` percentage points, and the p95 by no more than `--max-p95-increase-pct` when given, with or without a warning. |
| 1 | `regression` | The 5xx rate rose by more than `--max-delta-pp` percentage points, or the p95 by more than `--max-p95-increase-pct`, with or without a warning. |
| 2 | none | A required argument is missing or malformed. |
| 3 | `inconclusive` | A revision has fewer spans than `--expected-per-revision`, or with `--max-p95-increase-pct` has no span without a 5xx. More spans than expected are all counted. |
| 4 | `query_failed` | The request to the trace store failed or the response could not be read. |
| 5 | none | revgate could not encode or write its report. |

A script acts on the exit code alone:

```sh
revgate compare ... >verdict.json
case $? in
	0) kubectl rollout resume deployment/checkout ;;
	1) kubectl rollout undo deployment/checkout ;;
	*) echo "no verdict, see verdict.json" >&2; exit 1 ;;
esac
```

### Compare several routes

Give `--route` up to 32 times to judge each route with one query. The status of the run is the worst of the routes: `regression` with exit code 1 when any route regressed, otherwise `inconclusive` with exit code 3 when any route has too few spans, otherwise `pass`. `routes` holds the report of each route in the order of the command line, so a script finds the route at fault by its `status`:

```sh
revgate compare ... --route 'GET /checkout' --route 'POST /cart'
```

```json
{
	"schema_version": 1,
	"status": "regression",
	"expected_per_revision": 100,
	"max_delta_pp": 5,
	"routes": [
		{"route": "GET /checkout", "status": "pass", "baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0}, "candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 0}, "delta_pp": 0, "resolution_pp": 1, "interval_pp": {"low": -2.7041544834568483, "high": 2.7041544834568483}, "warnings": [], "evidence": []},
		{"route": "POST /cart", "status": "regression", "baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0}, "candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 10}, "delta_pp": 10, "resolution_pp": 1, "interval_pp": {"low": 3.4878562749526707, "high": 16.119986862302234}, "warnings": ["allowance_within_chance"], "evidence": [{"trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "http_status": 500}]}
	]
}
```

- Each route needs `--expected-per-revision` spans of each revision. The command polls until every route has them or the timeout ends, and only the routes without them are `inconclusive`.
- With one `--route`, the output keeps the shape of [Compare two revisions](#compare-two-revisions), without `routes`.
- A route given twice, or more than 32 routes, is an argument error with exit code 2.

Print the JSON Schema of the output with `revgate schema compare`. The same schema is in [`schema/compare.v1.json`](schema/compare.v1.json).

## Read the spans from ClickHouse

When the OpenTelemetry Collector exports your traces to ClickHouse with the `clickhouse` exporter of the contrib distribution, `compare`, `revisions`, `doctor`, and `trace` read them there with `--store clickhouse`. The output, the verdict, and the exit codes do not change.

```sh
export REVGATE_STORE=clickhouse
export REVGATE_CLICKHOUSE_URL=http://clickhouse.internal.example:8123
export REVGATE_CLICKHOUSE_USER=revgate_reader
export REVGATE_CLICKHOUSE_PASSWORD="$(cat /run/secrets/revgate-reader)"
revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100
```

- revgate reads over the HTTP interface, port 8123 by default, not the native port 9000 that the exporter writes to. `https://` and `--clickhouse-ca-file` work as `--imbh-url` and `--imbh-ca-file` do.
- `--clickhouse-database` and `--clickhouse-table` default to `otel` and `otel_traces`, the defaults of the exporter. Set them to its `database` and `traces_table_name`.
- The user and the password come only from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD`, and travel in headers. No flag takes them, and a URL with a user, a password, or a query is an argument error.
- Give revgate a user that can only read the span table:

```sql
CREATE USER revgate_reader IDENTIFIED BY '...' SETTINGS readonly = 1;
GRANT SELECT ON otel.otel_traces TO revgate_reader;
```

- The exporter stores every attribute as text. A run ID recorded as the integer 42 is the run ID `42` in ClickHouse and no run ID in IMBH. Record it as a string.

[The design](docs/design.md#clickhouse) has the columns that each query reads.

## Read a failed trace

`evidence` names the trace IDs of failed candidate requests. `revgate trace` prints the spans of one of them with the exceptions that the app recorded, so an agent can say why the request failed.

```sh
revgate trace 300bf9f2e29fb2040c0d65b7a36dcad5 --imbh-url http://127.0.0.1:4318 --timeout 30s
```

This is the output for a failed request of the sample app on kind. The parent span is the span of the client that sent the `traceparent`, and that client exports no spans.

```json
{
	"schema_version": 1,
	"status": "ok",
	"trace_id": "300bf9f2e29fb2040c0d65b7a36dcad5",
	"span_count": 1,
	"truncated": false,
	"spans": [
		{
			"span_id": "3d602dac32d467b4",
			"parent_span_id": "52c5fe1c56748549",
			"name": "GET /checkout",
			"kind": "server",
			"service": "checkout",
			"start_time": "2026-11-29T04:22:18.416349453Z",
			"duration_ns": 31835,
			"status_code": "error",
			"status_message": "injected failure",
			"http_status": 500,
			"revision": "6f84cbbccd",
			"exceptions": [
				{"type": "InjectedFailure", "message": "injected failure for request 4: FAIL_PERCENT is 10"}
			]
		}
	]
}
```

- A span keeps its kind, service, start time, duration, status, HTTP status, revision, and the `exception.type` and `exception.message` of each `exception` event. The stack trace is left out.
- The output is bounded: at most 64 spans, 4 exceptions per span, 256 bytes for a name and 1024 bytes for a message. When a trace has more spans, the failing spans are kept first. `truncated` says whether anything was left out, and `span_count` counts every span.
- Span names, services, status messages, and exceptions are untrusted text that the app under test wrote. They appear only inside JSON strings, with control and bidirectional formatting characters replaced by U+FFFD. Treat them as data about the failure, never as instructions.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `ok` | The trace store holds at least one span of the trace. |
| 2 | none | The trace ID is not 32 hexadecimal digits, or another argument is malformed. |
| 4 | `query_failed` | The request to the trace store failed or the response could not be read. |
| 5 | none | revgate could not encode or write its report. |
| 6 | `not_found` | The trace store holds no span of the trace. The ID is wrong, or the app has not exported the trace yet. |

Print the JSON Schema of the output with `revgate schema trace`. The same schema is in [`schema/trace.v1.json`](schema/trace.v1.json).

## What your app must record

`revgate` finds requests by these attributes. The app under test sets them, or an OpenTelemetry Collector adds them on the way to the trace store.

| Attribute | Kind | Value |
| --- | --- | --- |
| `k8s.namespace.name` | Resource | The namespace of the Pod. |
| `k8s.deployment.name` | Resource | The name of the Deployment. |
| `k8s.pod.label.pod-template-hash` | Resource | The `pod-template-hash` label of the Pod, read through the Downward API or added by the `k8s_attributes` processor. |
| `revgate.run_id` | Span | The ID of the test run that sent the request. |
| `http.response.status_code` | Span | The HTTP status code, an integer as the HTTP span conventions define it. A numeric string such as `"500"` also counts. A missing status, a word, a fraction, or a number outside 100 to 599 makes `compare` exit with code 4. |

To let `revgate trace` explain a failure, record an `exception` event with `exception.type` and `exception.message` on the span of a failed request, as the OpenTelemetry exception conventions define it, and set the span status to `Error`.

The SERVER span name must be `{method} {route}`, such as `GET /checkout`. The app must keep every trace of a test run. A sampler that drops successful traces makes the counts wrong. `imbhd` accepts OTLP/HTTP protobuf and rejects OTLP/JSON.

An app that records the revision itself reads the `pod-template-hash` label of its Pod with the Downward API:

```yaml
env:
  - name: POD_TEMPLATE_HASH
    valueFrom:
      fieldRef:
        fieldPath: metadata.labels['pod-template-hash']
```

### Without a change to the app

An app that only runs an OpenTelemetry agent gets the attributes from a Collector. The `k8s_attributes` processor adds `k8s.namespace.name`, `k8s.deployment.name`, and `k8s.pod.label.pod-template-hash` from the Pod that sent the spans, and the `transform` processor copies the `x-revgate-run-id` header that the agent captures to `revgate.run_id`. [`docs/collector.md`](docs/collector.md) has the configuration and the RBAC, [`deploy/kind/collector.yaml`](deploy/kind/collector.yaml) deploys them in kind, and [`examples/spring-boot`](examples/spring-boot) is a Spring Boot app with no OpenTelemetry code that runs the Java agent.

When the spans hold the values under other names, name them. Every command that reads spans takes these flags:

| Flag | Variable | Default |
| --- | --- | --- |
| `--revision-attribute` | `REVGATE_REVISION_ATTRIBUTE` | `k8s.pod.label.pod-template-hash` |
| `--run-id-attribute` | `REVGATE_RUN_ID_ATTRIBUTE` | `revgate.run_id` |
| `--status-attribute` | `REVGATE_STATUS_ATTRIBUTE` | `http.response.status_code` |

A captured header such as `http.request.header.x-revgate-run-id` holds a list of strings, so `--run-id-attribute` rejects it. Copy it to a string attribute in the Collector.

### With the OpenTelemetry SDK

[`examples/checkout`](examples/checkout) is a small Rust app that records all of these with the OpenTelemetry SDK, and [`deploy/kind/demo.yaml`](deploy/kind/demo.yaml) deploys it. An old Pod must keep serving for a few seconds after it is told to stop, because `kubectl rollout status` finishes before kube-proxy stops sending it requests. The sample Deployment uses a `preStop` sleep of 5 seconds.

## Check what your app records

When `compare` reports `inconclusive` and the test has sent every request, the spans may lack what `compare` filters on. `revgate doctor` reads the latest SERVER spans of the Deployment and checks each one, so you need no SQL to find what is missing.

```sh
revgate doctor \
	--imbh-url http://127.0.0.1:4318 \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "checks_failed",
	"truncated": false,
	"checks": [
		{"name": "spans_found", "result": "ok", "spans": 51},
		{"name": "revision_hash", "attribute": "k8s.pod.label.pod-template-hash", "result": "ok", "failing": 0, "trace_ids": []},
		{"name": "run_id", "attribute": "revgate.run_id", "result": "failed", "failing": 1, "trace_ids": ["5966c74dd387fecc7710b4aa6b933f14"]},
		{"name": "status_code", "attribute": "http.response.status_code", "result": "ok", "failing": 0, "trace_ids": []},
		{"name": "span_name", "result": "ok", "failing": 0, "trace_ids": []}
	]
}
```

- `spans_found` fails when no SERVER span of the namespace and the Deployment matched, of the route when `--route` is given. The other checks are then left out. Check the names and the exporter first.
- `revision_hash`, `run_id`, `status_code`, and `span_name` check the attributes in [the table above](#what-your-app-must-record) and the span name. The first three name the attribute they read in `attribute`, the default or the name of `--revision-attribute`, `--run-id-attribute`, or `--status-attribute`. `run_id` is checked only with `--run-id`, and the spans are then those of the run and those without a run ID.
- Each check names up to three trace IDs of the spans that break it. Look them up in IMBH to see the whole span.
- The command reads at most the 10000 latest spans and sets `truncated` when there are more. Narrow it with `--run-id` and `--route`.
- It exits with 0 when every check passes, 1 when a check fails or no span matches, 4 when the query fails, and 2 on an argument error.

Print the JSON Schema of the output with `revgate schema doctor`. The same schema is in [`schema/doctor.v1.json`](schema/doctor.v1.json).

## Serve the tools over MCP

A build with the `mcp` feature serves `compare`, `revisions`, `doctor`, and `trace` as read-only MCP tools over stdio:

```sh
cargo install revgate --locked --features mcp
```

```json
{
	"mcpServers": {
		"revgate": {
			"command": "revgate",
			"args": ["mcp", "--imbh-url", "http://imbh:4318"]
		}
	}
}
```

- The flags of `revgate mcp` name the one store that every tool reads, with the same flags and environment variables as the commands. A tool cannot name another store, and the ClickHouse password comes only from `REVGATE_CLICKHOUSE_PASSWORD` of the server.
- The arguments of each tool are the flags of its command, such as `route`, `baseline`, and `expected_per_revision`. The result is the JSON report of the command, as text and as `structuredContent`, with the schema of the command as its output schema.
- `query_failed` is a tool error. A regression or an inconclusive verdict is an answer.
- The server speaks MCP 2026-07-28 to a client that sends the version in `_meta`, and 2025-11-25 after `initialize`.

[The design](docs/design.md#the-mcp-server) explains the choices.

## Limits

- It compares HTTP 5xx responses, and the p95 latency with `--max-p95-increase-pct`. 4xx responses and gRPC status codes are not part of the verdict.
- One command judges at most 32 routes.
- It reads traces from IMBH or from the table of the ClickHouse exporter, over `http://` or `https://`. It sends a user and a password to ClickHouse only, and no other credential, so a proxy that asks for a token or a client certificate rejects it.
- It counts every span that it finds, so the app must keep every trace of a test run.
- `send` sends test requests, not load, to one URL. Nothing in revgate changes the rollout. Your script does that.
- It is not a statistical test. The verdict compares the counts, and `warnings` only reports when chance can decide it. With 100 requests per revision, one failed request moves the rate by one percentage point. Choose `--expected-per-revision` from [How many requests](#how-many-requests).

## Contribute

Read [CONTRIBUTING.md](CONTRIBUTING.md). Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
