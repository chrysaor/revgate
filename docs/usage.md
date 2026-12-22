# Use revgate

This page shows each command of `revgate` with its flags, its output, and its exit codes. [The README](../README.md) shows the whole check in a few lines, and [Gate a rollout](rollouts.md) runs it with a script.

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

Print the JSON Schema of the output with `revgate schema send`. The same schema is in [`schema/send.v1.json`](../schema/send.v1.json).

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

Print the JSON Schema of the output with `revgate schema revisions`. The same schema is in [`schema/revisions.v1.json`](../schema/revisions.v1.json).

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

### Judge the rollout in progress

`compare --cluster` without `--baseline` and `--candidate` takes both from the Deployment. The candidate is the ReplicaSet of the revision of the Deployment, its `deployment.kubernetes.io/revision` annotation. The baseline is the ReplicaSet of the highest lower revision that still has replicas, such as the old ReplicaSet of a paused rollout:

```sh
revgate compare --cluster \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' --expected-per-revision 100
```

stderr names the choice, `revgate: the rollout of Deployment checkout is at revision 3: baseline 64b8d95f77, candidate 75bc9649b6`, and the report adds the ReplicaSet of each side:

```json
"cluster": {
	"chose_revisions": true,
	"baseline": {"revision": 2, "replicas": 2, "ready_replicas": 2},
	"candidate": {"revision": 3, "replicas": 1, "ready_replicas": 1}
}
```

- A rollout that has finished has no baseline with replicas. revgate then says `no rollout is in progress`, with `"status":"cluster_failed"` and exit code 7, and does not query the store.
- `--baseline` and `--candidate` given with `--cluster` win, and `chose_revisions` is `false`. A revision without a ReplicaSet has `null`.
- With an `inconclusive` verdict, `ready_replicas` of 0 says that the revision had no ready Pod.

## Gate the rollout in progress

`revgate gate`, in a build with the `kubernetes` feature, runs the whole check of a paused rollout and acts on the verdict. It reads the Deployment and picks both revisions as `compare --cluster` does, sends `--count` test requests with the run ID to the Service at `--url`, runs `compare`, and then:

| Verdict | What `gate` writes to the Deployment | Exit code |
| --- | --- | --- |
| `pass` | `spec.paused: false`, so the rollout goes on. | 0 |
| `regression` | The Pod template of the baseline ReplicaSet, without its `pod-template-hash` label, and `spec.paused: false`, as `kubectl rollout undo` does. | 1 |
| `inconclusive` | Nothing. The rollout stays as it is for a person. | 3 |
| `query_failed` | Nothing. | 4 |

```sh
revgate gate \
	--namespace demo --deployment checkout --route 'GET /checkout' \
	--url 'http://checkout.demo/checkout?i=5' --count 200 --concurrency 4 \
	--run-id smoke-42 --expected-per-revision 20 --max-delta-pp 5 --timeout 2m
```

The report is the report of `compare` with `cluster` and one more object:

```json
"gate": {
	"action": "undo",
	"dry_run": false,
	"applied": true,
	"requests": {"requested": 200, "sent": 200, "answered": 200}
}
```

- The Deployment changed only when `applied` is `true`. `--dry-run` judges the same way and names the action in `action` and on stderr, `revgate: dry run: would undo the rollout of Deployment checkout to revision 14 (544595747f)`, and writes nothing.
- The requests stop at half of `--timeout`, `compare` polls until nine tenths, and the write uses the rest.
- Before it writes, `gate` reads the Deployment again. When its `metadata.generation` changed since the first read, someone changed its spec while `gate` judged it, and `gate` writes nothing. The write is one `PUT` that carries the `resourceVersion` it read, so the API server refuses it when the Deployment changed in between. Both are `cluster_failed` with exit code 7, and the error names the verdict, such as `the verdict is pass, but revgate did not resume the rollout: Deployment checkout changed while revgate judged it, from generation 4 to 5`.
- A finished rollout, with no lower ReplicaSet that has replicas, is `cluster_failed` before any request is sent.
- `gate` does not pause a rollout or hold new Pods. Start the rollout so that it stops with both revisions serving, as [Gate a rollout](rollouts.md) shows, and run `gate` then.
- `gate` needs `get` and `update` on `deployments` and `list` on `replicasets` in the namespace, and nothing else. [`examples/rollout/gate-rbac.yaml`](../examples/rollout/gate-rbac.yaml) is that Role with a ServiceAccount and a RoleBinding. The MCP server does not offer `gate`.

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

Print the JSON Schema of the output with `revgate schema compare`. The same schema is in [`schema/compare.v1.json`](../schema/compare.v1.json).

## Select tagged percentiles

With revgate 0.8.0 or later, add one option per percentile to `compare --run-id`. Omit a percentile to skip it. Tagged comparisons use spans and reject `--rate-from metrics`. For `--live`, see [Compare live percentiles](#compare-live-percentiles).

| Percentile | Required | Report only | Minimum non-5xx spans per side and route |
| --- | --- | --- | --- |
| p95 | `--require-p95-increase-pct 10` | `--report-p95-increase-pct 10` | 72 |
| p99 | `--max-p99-increase-pct 20` | `--report-p99-increase-pct 20` | 368 |

For example, add `--require-p95-increase-pct 10 --report-p99-increase-pct 20` to enforce p95 and display p99. The 5xx check always applies. An advisory result cannot override it. A source or parsing error still fails the command.

Use the exact sent count per side and route for `--expected-per-revision`. A missing or extra span, incomplete duration population or low eligible count makes a required check inconclusive (exit 3) unless another required check regressed (exit 1). These counts cannot detect sampling that replaces a missing observation with an unrelated one. Use an isolated run ID and unsampled traces.

Read `policy.percentiles` on each route. Each entry shows the threshold, mode, eligible counts, nanoseconds, signed percentage change and reason. Equality passes. A zero baseline allows only zero and yields a null percentage change.

## Judge the p95 latency

When combined with a p99 option, the legacy p95 limit selects required p95 in the new policy. Use `--require-p95-increase-pct` for the same floor without p99 or alongside strict 5xx checks.

Used alone, `--max-p95-increase-pct 20` also judges the p95 latency of each route: the candidate p95 may be at most 20% above the baseline p95. The p95 is over the spans without a 5xx, by nearest rank, and the comparison is exact, so an increase of exactly 20% passes. The report adds `max_p95_increase_pct`, a `latency` object with both p95s in nanoseconds, and `regressions`, the checks that regressed: `http_5xx_rate`, `p95_latency`, or both. A route is a regression when either check is. A revision whose every span failed has no p95, and its route is `inconclusive` unless its 5xx rate regressed. With fewer than 72 spans without a 5xx on a revision, `warnings` holds `few_spans_for_p95`. With no latency flag, revgate reads no duration and its output does not change. [The design](design.md#p95-latency) explains the choices.

## Count the requests from metrics

A collector that samples traces drops most successful spans, so a run with enough requests can still be `inconclusive`. With `imbhd`, `--rate-from metrics` counts the requests and the 5xx of each revision from the histogram `http.server.request.duration` that an OpenTelemetry SDK records for each HTTP server, and keeps the spans for the evidence and the p95:

```sh
revgate compare --namespace shop --deployment checkout --run-id "$RUN_ID" \
  --route 'GET /checkout' --baseline 64b8d95f77 --candidate 75bc9649b6 \
  --expected-per-revision 100 --rate-from metrics
```

The metrics need the same resource attributes as the spans, the revision, `k8s.namespace.name`, and `k8s.deployment.name`, and the attributes `http.request.method`, `http.route`, and the status. The spans of the run still set the window, so the run needs at least one span of each revision. Set `OTEL_METRIC_EXPORT_INTERVAL` to a few seconds in the app, because `compare` waits for a metric export after the last request. Metrics count every request in the window, also those of another client. The report adds `"rate_from": "metrics"`. [The design](design.md#requests-from-metrics) explains the window.

## Judge live traffic

A canary that serves real users can be judged from its live traffic, with no test requests and no run ID. With `imbhd`, `--live` counts the requests and the 5xx of each revision from the same histogram over a window that ends at `--until`, or when the command starts:

```sh
revgate compare --namespace shop --deployment checkout \
  --route 'GET /checkout' --baseline 64b8d95f77 --candidate 75bc9649b6 \
  --live 10m --expected-per-revision 500 --max-delta-pp 1 --timeout 2m
```

- `--live` takes `1s` to `24h` and replaces `--run-id`. `--until` takes an RFC 3339 time with an offset, such as `2026-12-05T10:00:00+09:00`, and must not be in the future. A second run with the same `--until` judges the same window.
- `--expected-per-revision` is the fewest requests that each revision must have served in the window. A canary with fewer is `inconclusive`, and `compare` does not wait for more, because the window is fixed.
- `compare` waits until every series has a metric export after the end of the window. If an IMBH series never reaches the end of the window, `metrics_settled: false` blocks promotion at timeout. Give it at least two export intervals.
- The evidence is the failed candidate spans that started in the window, so a regression still names traces when the collector kept them.
- The report adds `"rate_from": "metrics"` and `live` with `start` and `end`, and the text adds the line `window`.
- `--live` rejects `--max-p95-increase-pct` and `--store tempo`. For other live sources, see [Prometheus snapshots](#aligned-prometheus-counters) and [ClickHouse snapshots](#aligned-clickhouse-counters). ClickHouse requires an explicit `--clickhouse-metrics-table`. `--cluster` picks the revisions of the rollout in progress, as without `--live`.

[The design](design.md#live-traffic) explains each choice.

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

The columns are `--max-delta-pp`. A test in `src/verdict.rs` computes the table with the same code as `compare` and fails when this one differs. A candidate whose rate does rise needs more requests than the table gives, because its interval moves toward the allowance. [The design](design.md#resolution-and-chance) explains the choice of the interval.

## Compare in GitHub Actions

The Action at tag `v0.9.0` defaults to the 0.8.0 binary. The Action at tag `v0.8.0` defaults to the 0.7.0 binary. The Action at `v0.7.0` defaults to 0.6.0. To use 0.9.0, pin a commit that includes the 0.9.0 hashes.

The current Action installs revgate 0.9.0, checks the SHA-256 of the archive against a hash that the action holds, runs `compare`, and sets the verdict as outputs. Pin it to a commit SHA, which also pins the hashes. The step fails on every status but `pass`, after it sets the outputs, so a later step can read them with `continue-on-error: true`:

```yaml
- id: revgate
  continue-on-error: true
  uses: chrysaor/revgate@<commit-sha>
  env:
    REVGATE_IMBH_URL: http://imbh.example.internal:4318
  with:
    namespace: demo
    deployment: checkout
    run-id: ${{ github.run_id }}-${{ github.run_attempt }}
    routes: GET /checkout
    baseline: 64b8d95f77
    candidate: 75bc9649b6
    expected-per-revision: 100
    max-delta-pp: 5
- if: steps.revgate.outputs.status == 'regression'
  run: kubectl rollout undo deployment/checkout --namespace demo
```

| Output | Value |
| --- | --- |
| `status` | `pass`, `regression`, `inconclusive`, or `query_failed`. Empty for an unrecognized failure report. |
| `exit-code` | The exit code of `compare`, or 3 for an invalid success report. |
| `delta-pp` | The largest `delta_pp` of the judged routes. Empty when no route was judged. |
| `report` | The path of the JSON report. |
| `binary` | The path of the revgate binary, for the next commands. |

- Set the store in the `env:` of the step with the variables of `compare`. For ClickHouse, set `REVGATE_STORE: clickhouse`, `REVGATE_CLICKHOUSE_URL`, `REVGATE_CLICKHOUSE_USER`, and `REVGATE_CLICKHOUSE_PASSWORD: ${{ secrets.<name> }}`. The action has no input for a password.
- The Action checks the compare v1 success report against the requested revision pair, sample floor, limits and route list. A single-route report omits the route name, so the trusted binary must bind it to the request. An empty, contradictory or unsupported success report makes the step fail with `inconclusive` and exit 3. Keep the raw report for diagnosis. Never promote from that file alone. The wrapper relies on the trusted binary for the actual statistical judgment.
- `routes` takes one route per line, up to 32.
- `version` installs another release. A version that the action does not pin needs `sha256`, the SHA-256 of the archive for the runner, and for a pinned version `sha256` must equal the pin.
- `binary` runs a revgate binary that an earlier step built, and nothing is downloaded.
- The runner must be Linux on x86-64 or ARM64 with glibc 2.34 or later, such as `ubuntu-22.04` and later, or macOS on Apple silicon. Any other runner fails with a message that names its platform.
- The log shows the command line and the report. Text from the app or the store in it cannot issue a workflow command. [The design](design.md#the-github-action) explains why.

## Write the report as Markdown

`--output markdown`, or `REVGATE_OUTPUT=markdown`, writes the status word in bold and then the text of the report in a code fence, for the summary of a CI job or a comment on a pull request. The exit code is the one of the JSON. Nothing that the app or the store wrote renders as Markdown, because it stays inside the fence.

```sh
revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100 \
	--output markdown >>"$GITHUB_STEP_SUMMARY"
```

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

- Trace queries require HTTP 200, no ClickHouse exception header or non-null exception value and an exact match between the reported row count and the data array length. Other successful HTTP codes, including 206, cannot authorize promotion on any trace store.
- revgate reads over the HTTP interface, port 8123 by default, not the native port 9000 that the exporter writes to. `https://` and `--clickhouse-ca-file` work as `--imbh-url` and `--imbh-ca-file` do.
- `--clickhouse-database` and `--clickhouse-table` default to `otel` and `otel_traces`, the defaults of the exporter. Set them to its `database` and `traces_table_name`.
- The user and the password come only from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD`, and travel in headers. No flag takes them, and a URL with a user, a password, or a query is an argument error.
- Give revgate a user that can only read the span table:

```sql
CREATE USER revgate_reader IDENTIFIED BY '...' SETTINGS readonly = 1;
GRANT SELECT ON otel.otel_traces TO revgate_reader;
```

- The exporter stores every attribute as text. A run ID recorded as the integer 42 is the run ID `42` in ClickHouse and no run ID in IMBH. Record it as a string.

[The design](design.md#clickhouse) has the columns that each query reads.

## Read the spans from Tempo

When the OpenTelemetry Collector or your app sends your traces to Grafana Tempo, `compare`, `revisions`, `doctor`, and `trace` read them there with `--store tempo`. The output, the verdict, and the exit codes do not change.

```sh
export REVGATE_STORE=tempo
export REVGATE_TEMPO_URL=http://tempo.internal.example:3200
revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100
```

- revgate reads the HTTP API, port 3200 by default. `https://` and `--tempo-ca-file` work as `--imbh-url` and `--imbh-ca-file` do. revgate sends no credential.
- Nonempty search results must include positive, equal `metrics.completedJobs` and `metrics.totalJobs` in the [Tempo response](https://github.com/grafana/tempo/blob/main/pkg/tempopb/tempo.proto). Missing or conflicting job counts give `query_failed` even with enough spans. Empty results without metrics still support diagnostics. Completed search jobs alone cannot prove all requests were ingested.
- Each search looks back `--tempo-window` from now, one hour by default and at most 168 hours.
- Record the status as an integer attribute. A search shows a status recorded as the string `"500"` as no value, so `compare` fails with `query_failed` and `doctor` names the spans.
- Tempo keeps at most 10000 live traces per tenant by default and drops the spans of more. For a run of more requests, raise `max_traces_per_user` in the overrides of Tempo.

[The design](design.md#tempo) has the TraceQL of each query.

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

Print the JSON Schema of the output with `revgate schema trace`. The same schema is in [`schema/trace.v1.json`](../schema/trace.v1.json).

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

An app that only runs an OpenTelemetry agent gets the attributes from a Collector. The `k8s_attributes` processor adds `k8s.namespace.name`, `k8s.deployment.name`, and `k8s.pod.label.pod-template-hash` from the Pod that sent the spans, and the `transform` processor copies the `x-revgate-run-id` header that the agent captures to `revgate.run_id`. [`docs/collector.md`](collector.md) has the configuration and the RBAC, [`deploy/kind/collector.yaml`](../deploy/kind/collector.yaml) deploys them in kind, and [`examples/spring-boot`](../examples/spring-boot) is a Spring Boot app with no OpenTelemetry code that runs the Java agent.

When the spans hold the values under other names, name them. Every command that reads spans takes these flags:

| Flag | Variable | Default |
| --- | --- | --- |
| `--revision-attribute` | `REVGATE_REVISION_ATTRIBUTE` | `k8s.pod.label.pod-template-hash` |
| `--run-id-attribute` | `REVGATE_RUN_ID_ATTRIBUTE` | `revgate.run_id` |
| `--status-attribute` | `REVGATE_STATUS_ATTRIBUTE` | `http.response.status_code` |

A captured header such as `http.request.header.x-revgate-run-id` holds a list of strings, so `--run-id-attribute` rejects it. Copy it to a string attribute in the Collector.

### With the OpenTelemetry SDK

[`examples/checkout`](../examples/checkout) is a small Rust app that records all of these with the OpenTelemetry SDK, and [`deploy/kind/demo.yaml`](../deploy/kind/demo.yaml) deploys it. An old Pod must keep serving for a few seconds after it is told to stop, because `kubectl rollout status` finishes before kube-proxy stops sending it requests. The sample Deployment uses a `preStop` sleep of 5 seconds.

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

Print the JSON Schema of the output with `revgate schema doctor`. The same schema is in [`schema/doctor.v1.json`](../schema/doctor.v1.json).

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

[The design](design.md#the-mcp-server) explains the choices.

## Tab completion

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

## Absolute HTTP 5xx ceiling

With an IMBH run named smoke, use

```sh
revgate compare --namespace demo --deployment checkout --route 'GET /checkout' --baseline blue --candidate green --expected-per-revision 10000 --run-id smoke --max-delta-pp 0.05 --max-5xx-pct 0.1 --ceiling-scope both
```

If IMBH has not exported the whole window at timeout, metrics_settled=false blocks promotion even without a ceiling. Use the same limits with --live 15m in place of --run-id smoke. At 10,000 per side, 5 and 10 failures pass. With 9 and 11, the delta passes and policy.candidate is above_ceiling. With 200 and 1, policy.baseline is unhealthy_baseline and promotion requires operator review. The default scope checks only the candidate. The Action forwards max-5xx-pct and ceiling-scope with a compatible binary. MCP rejects unknown tool arguments.

## Fixed-look confidence policy

For an independent tagged sample use

```sh
revgate compare --namespace demo --deployment checkout --route 'GET /checkout' --baseline blue --candidate green --expected-per-revision 10000 --run-id smoke --strict --max-delta-pp 2 --max-5xx-pct 0.1
```

At zero failures on both sides the bounds support these margins. Change the allowance to 0.05 pp and the relative bound is unresolved. The absolute check alone needs at least 2,995 zero-failure requests at 0.1%. Read policy.confidence separately from the existing warning interval. Gate accepts --strict for the difference alone. Gate requires one matching SERVER span per request across the selected routes. Missing replies, missing revision headers, duplicate trace IDs or a different revision or HTTP status hold both actions even without `--strict`. For separate commands, use the same new private `--probe-file` path with `send` and tagged span `compare`. Protect the file like the verdict and remove it after the run. The Action forwards strict=true to a compatible binary. MCP takes strict as a JSON boolean and the ceiling as the decimal string max_5xx_pct.

## Aligned Prometheus counters

For local file exports, see [Preflight a bounded Collector export](https://github.com/chrysaor/revgate/blob/main/examples/collector.md).

Allow read-only instant queries on `/api/v1/query` with GET and form POST. Large selectors use POST to avoid URL length limits. The selector restricts the workload, revisions, methods and paths. Each method matches only its requested paths. When methods have different path sets, the Prometheus backend must support [subqueries and negative offsets](https://prometheus.io/docs/prometheus/latest/querying/basics/) with millisecond precision. An unsupported query fails without a broader retry. Use the [aligned snapshot contract](design.md#aligned-prometheus-counters) and test the backend before enabling promotion. An unexpected Pod serving a requested pair still invalidates the snapshot.

With a local Prometheus serving the aligned contract, run

```sh
revgate compare --namespace demo --deployment checkout --route 'GET /checkout' --baseline blue --candidate green --expected-per-revision 10000 --live 15m --until 2026-01-01T00:00:00Z --prometheus-url http://127.0.0.1:9090 --baseline-pods a,b --candidate-pods c,d --max-delta-pp 0.02
```

Map each route template to two series per pod, for example

```text
http_requests_total{namespace="demo",deployment="checkout",revision="green",pod_uid="c",method="GET",route="/checkout",status="5xx"} 6
http_requests_total{namespace="demo",deployment="checkout",revision="green",pod_uid="c",method="GET",route="/checkout",status="other"} 8994
```

Replace the sample UIDs with the exact inventory. Optional job and instance labels cannot introduce another series for the same key. With 10,000 each, 5 versus 6 failures passes. Remove the 5xx series for d and coverage.reason becomes missing_series (exit 3). A partial query fails with exit 4. The v1 extension adds rate_from=prometheus and per-route coverage with traces=not_requested. No trace connection is made. Both ceiling and strict checks consume these counts. This source is available only in compare through the CLI. Gate, MCP and the tagged Action do not expose live counters.

### Prometheus read profiles v1

Set `REVGATE_PROMETHEUS_PROFILE` in the process that runs the aligned comparison above. Use an origin without a path. The default remains `prometheus`. Configure credentials through `REVGATE_PROMETHEUS_TOKEN` and a trusted HTTPS endpoint. HTTP is restricted to loopback. Keep these settings out of rollout policies.

| Profile | Local version | Contract tested |
| --- | --- | --- |
| `prometheus` | 3.5.0 | Four raw UTC minute points per counter. |
| `thanos` | Query and Sidecar 0.39.2 | Configure a replica label on Query. The [query parameters](https://thanos.io/tip/components/query.md/) require deduplication, zero downsampling resolution and no partial responses. Two replicas produced one count. Loss of both stores blocked promotion. |
| `victoriametrics` | Cluster 1.122.0 | Set `REVGATE_METRICS_TENANT` to a canonical unsigned 32-bit decimal account. The path is `/select/<account>/prometheus/api/v1/query`. The [cluster query](https://docs.victoriametrics.com/cluster-victoriametrics/) uses `deny_partial_response=1`. This version omits `isPartial` on success. An explicit partial result fails. An empty account, a one-second sample shift and loss of storage all blocked promotion. |
| `mimir` | 2.17.0 | Use an [authenticating proxy](https://grafana.com/docs/mimir/latest/manage/secure/authentication-and-authorization/) in front of `/prometheus/api/v1/query`. Set the token and one tenant using `REVGATE_METRICS_TENANT` with 1 to 150 ASCII letters, digits, underscores or hyphens. The proxy must derive the tenant from the authenticated principal, replace the request's `X-Scope-OrgID` and send exactly one matching response header. Reject federation. Bare Mimir lacks this acknowledgement and fails. |

The proxy must enforce isolation. Its acknowledgement cannot establish the provenance of mislabeled samples. Use a dedicated trusted origin for each profile. Read one matrix per comparison, at most 16 MiB and 4,096 series. The cost grows with routes, pod count, time points and histogram buckets. Warnings, infos and unsupported response fields block the query. The v1 report keeps `coverage.source=prometheus`.

The local matrix covers aligned cumulative counters. Native histograms, HA failover between divergent replicas and mixed-route subqueries on these three additional backends are outside this certification. Check the exact deployed backend and data contract before enabling promotion. Run `cargo build --locked` and `python3 -I scripts/check-profiles.py` from the checkout with Docker. The harness uses digest-pinned images, synthetic data and loopback ports. One macOS arm64 debug run with one route, two pods and a three-minute window took 12 ms for Thanos, 12 ms for VictoriaMetrics and 10 ms for proxied Mimir, including CLI startup after fixture ingestion. These single-run timings are observations only.

## Compare live percentiles

With revgate 0.8.0 or later, append these options to the [Prometheus](#aligned-prometheus-counters) or [ClickHouse](#aligned-clickhouse-counters) command to require p95 and monitor p99.

```sh
--require-p95-increase-pct 10 --report-p99-increase-pct 20
```

Use `--max-p99-increase-pct 20` to make p99 required or `--report-p95-increase-pct 10` to make p95 advisory. Omit either check to skip it. The legacy `--max-p95-increase-pct` remains specific to tagged spans. An optional [deadline](#live-deadline-buckets) shares the same read.

Supply the request counters and classic histogram series below with identical bucket boundaries across Pods, revisions and status groups for each route. Include at least one finite boundary and `+Inf`. Choose narrow buckets near expected latencies. The request floor applies per revision and route. Each percentile also needs at least 72 (p95) or 368 (p99) non-5xx responses on each side.

Read `policy.percentiles`. Bounds are conservative and expressed in milliseconds. With baseline bounds [100, 101] and a 10% limit, candidate bounds [109, 110] pass, [110, 111] hold and [112, 120] regress. The signed change range is `increase_bounds_pct`. An undefined endpoint is null. Exact durations and exact percentage change remain null. A rank in the infinite bucket, missing data or unresolved bounds cannot pass a required check. Malformed responses fail the query even for advisory checks.

## Live deadline buckets

With the aligned counter and histogram mapping, run

```sh
revgate compare --namespace demo --deployment checkout --route 'GET /checkout' --baseline blue --candidate green --expected-per-revision 1000 --live 15m --until 2026-01-01T00:00:00Z --prometheus-url http://127.0.0.1:9090 --baseline-pods a,b --candidate-pods c,d --max-delta-pp 0.02 --deadline-ms 2000 --min-within-pct 99
```

The same live window applies to both revisions. With zero errors and 900/900 plus 90/100 the candidate meets the limit. Change the second replica to 89/100 and the deadline field in the v1 response shows the regression (exit 1).

```json
{"deadline":{"milliseconds":2000,"min_within_pct":99,"baseline":{"within":1000,"total":1000,"reason":"meets_minimum"},"candidate":{"within":989,"total":1000,"reason":"below_minimum"},"status":"regression","rate_status":"pass"}}
```

Use --deadline-ms and --min-within-pct together in CLI compare. Gate, Action and MCP do not expose this measurement. Treat exit 3, exit 4, other failures and missing output as holds.

### Check p95 and p99 deadlines together

For a fixed set of requests, a nearest-rank p99 at or below two seconds means at least 99% finished within two seconds. You can check that fact without estimating the p99 in milliseconds. Use the live example above twice, replacing its final pair of options on each run. The [ClickHouse equivalent](#aligned-clickhouse-counters) takes the same pairs. Set the sample floor from your traffic and risk tolerance before collecting data.

| Example objective | Options for one invocation | Required bucket in seconds |
| --- | --- | --- |
| p95 ≤ 250 ms | `--deadline-ms 250 --min-within-pct 95` | 0.25 |
| p99 ≤ 2 s | `--deadline-ms 2000 --min-within-pct 99` | 2 |

Use one immutable, fully ingested snapshot with identical routes, Pod UIDs, revisions and window bounds. A fixed end time alone cannot prevent backfills. If you cannot guarantee the same population, hold promotion. Require two complete reports with exit 0 and a pass on every route. Keep any observed regression visible even if the other check has no verdict. Never use just the last command's exit code.

| Candidate requests out of 1,000 | Within 250 ms | Within 2 s | Decision with passing 5xx checks |
| --- | ---: | ---: | --- |
| Both limits met | 950 | 990 | Pass both observed limits |
| Slowest requests regressed | 950 | 989 | Block on p99 |
| More moderately slow requests | 949 | 990 | Block on p95 |
| Missing 250 ms bucket | Unknown | 990 | Hold |

These are examples, not confidence guarantees. The fixed deadline counts all responses, including 5xx. Relative percentile checks exclude 5xx. [Tagged p95](#judge-the-p95-latency) excludes 5xx. A fast failed request can improve the live latency distribution, so always evaluate errors too. See [how to choose rollout metrics](rollout-metrics.md).

## Aligned ClickHouse counters

Supply a table or view in the configured ClickHouse database (default otel) with this schema.

```sql
CREATE TABLE otel.snapshots
(
    ts Int64, namespace String, deployment String, revision String,
    pod_uid String, method String, route String, status String,
    metric String, le String, value UInt64
)
ENGINE = MergeTree
ORDER BY (namespace, deployment, revision, method, route, pod_uid, metric, status, le, ts)
```

Use Unix seconds for ts and cumulative integer values. Export http_requests_total with empty le and both status groups (5xx and other), including zeroes, on the same UTC minute grid as Prometheus. Map method and route separately, for example GET and /checkout. Use an isolated workload namespace, immutable revision labels, a complete Pod UID inventory and a finalized ingestion window. Never copy a stale value to fill a gap. This mapping needs a separate metrics feed or view. The default otel_traces table remains available for tagged runs.

Use a SELECT-only account via REVGATE_CLICKHOUSE_USER and REVGATE_CLICKHOUSE_PASSWORD. Use HTTPS with an optional --clickhouse-ca-file or local loopback HTTP. With populated snapshots, run

```sh
revgate compare --namespace demo --deployment checkout --route 'GET /checkout' --baseline blue --candidate green --expected-per-revision 10000 --live 15m --until 2026-01-01T00:00:00Z --store clickhouse --clickhouse-url http://127.0.0.1:8123 --clickhouse-metrics-table snapshots --baseline-pods a,b --candidate-pods c,d --max-delta-pp 0.02
```

Replace the Pod UIDs with the actual sets. A missing 5xx series for d yields missing_series and exit 3. Query errors exit 4. No trace fallback occurs. The absolute ceiling and strict comparison use the same validated counts.

For the same deadline check as Prometheus, include http_request_duration_seconds_count with empty le and http_request_duration_seconds_bucket with le in seconds, including +Inf. Match every request counter by revision, Pod UID, route, method, status and timestamp. Append `--deadline-ms 2000 --min-within-pct 99` to the ClickHouse example. With 10,000 candidate requests, 9,900 within two seconds meets the deadline and 9,899 regresses. A missing two-second bucket holds the deadline verdict. Strict mode and deadlines cannot be combined.

## Evaluate a finite pipeline run

Use a trusted producer plan independent of the received data. Inspect the [v2 producer schema](../schema/pipeline.v2.json) with `revgate schema pipeline`. Its three examples are a plan, a response and a completion. This local smoke test moves their historical timestamps to a closed UTC window and writes one response per side. Choose a representative sample floor for real traffic.

```sh
revgate schema pipeline > producer.json
python3 - <<'PY'
import json, time
plan, row, done = json.load(open("producer.json"))["examples"]
plan["end"] = int(time.time())
plan["start"] = plan["end"] - 60
row["at"] = plan["start"]
with open("plan.json", "x") as f:
    json.dump(plan, f)
with open("run.ndjson", "x") as f:
    for stream in plan["streams"]:
        with open(stream["source"] + ".ndjson", "x") as log:
            for event in (row, done):
                event.update(source=stream["source"], revision=stream["revision"])
                for out in (f, log):
                    print(json.dumps(event), file=out)
PY
revgate pipeline --plan plan.json < run.ndjson
revgate pipeline --plan plan.json --input run.ndjson
revgate pipeline --plan plan.json --log-dir . --poll-ms 100 --timeout-ms 5000
```

- Freeze the run, route, population profile, two distinct revisions, expected response counts per unique source and window `[start,end)` in Unix seconds. Both revisions need a source. The maximum age in seconds applies independently to each window's end. Use a new run ID for each attempt.
- Emit one UTF-8 JSON object per line with a final newline. Start each source's sequence at 1 and finish with exactly one `end: true` at expected + 1. Keep sequence IDs stable across retries. A gap, repeat, extra record, wrong identity or missing completion holds the run. Producers must close the run before marking completion. The reader cannot detect future writes after it returns.
- The required HTTP 5xx check uses `floor` per revision and `max_delta_pp` in percentage points. Optionally set `"p95":{"mode":"required","max_increase_pct":"10"}` or the same for p99 independently. Supply integer `duration_ns` on every non-5xx response when either is selected. The [tagged percentile rules](#select-tagged-percentiles) apply. Use `report` for advisory results.
- Mount existing regular files named `<source>.ndjson` read-only. Polling requires two identical complete reads and rejects observed rotation, truncation or changed prefixes. Keep files on a trusted mount. Use 10–60000 ms between reads (default 1000). On Linux and macOS, the command waits for readable stdin only until the deadline. Use a dedicated pipe per run. The input and evaluation deadline defaults to 30000 ms, maximum 300000. Limits are 128 KiB per plan, 512 sources, 16 MiB of current events, 4096 bytes per record and 16 MiB plus 4096 bytes per saved snapshot.
- Only a comparison returning exit 0 and `status=pass` authorizes promotion. Regression exits 1, invalid configuration 2 and inconclusive evidence 3. Preserve the JSON report and exit code together.

### Reuse a baseline

Run `revgate pipeline --plan plan.json --input s1.ndjson --capture blue.snapshot` with only the baseline sources. A complete baseline meeting the count floor returns `captured` and exit 0. This is a storage receipt. Never use capture as a promotion step. Publication uses a synced staging file and a hard link to a new name on the same filesystem. A write failure exits 5. Protect snapshots against modification and restrict access as for the original events.

For a later run, copy the original `run`, `start` and `end` into a nested `history` object in the new plan. Set a new run ID and an equally long, closed window starting at or after the old end. Keep the profile, route, baseline revision, baseline sources and their counts. Run `revgate pipeline --plan next.json --baseline-file blue.snapshot --input candidate.ndjson` with only the new candidate records. Replay verifies the saved header and events under the selected policy. A stale, incompatible or partial baseline holds promotion.

## Validate a rollout policy offline

Build with `cargo build --locked --features policy`. This feature is opt-in and leaves flag-only comparisons unchanged. Run `revgate schema policy` for the version 1 policy schema. Use `revgate policy <policy.json` for semantic validation before collecting evidence. Exit 0 with `status: valid` means the configuration is usable. Only an **evaluation** returning `pass` and exit 0 can authorize promotion.

```json
{"v":1,"run":"ci-42","baseline":"blue","candidate":"green","rules":{"floor":2,"max_age_s":120,"http_5xx":{"required":"0"},"p95":"disabled","p99":{"advisory":{"increase_pct":"10","max_ns":200000000}}},"routes":[{"route":"GET /checkout","expected":2}]}
```

Every route needs a distinct exact name and the planned count per revision. A route can replace the entire `rules` object. Each ruleset needs a required check. Use `"disabled"`, `{"required":limit}` or `{"advisory":limit}`. The 5xx limit is a decimal string in percentage points. A latency limit specifies a relative percentage string, an absolute integer in nanoseconds or both. Both bounds are inclusive. Each selected percentile needs all non-5xx durations and at least 72 eligible samples on each side for p95 or 368 for p99. An advisory result cannot turn a hold into a pass.

For a local fixture, save the single line above in `policy.json` and run the following from the directory containing the binary.

```sh
./revgate policy <policy.json
{
  cat policy.json
  printf '{"v":1,"run":"ci-42","baseline":"blue","candidate":"green","end":%s,"routes":[{"route":"GET /checkout","baseline":{"observed":2,"http_5xx":0,"durations_ns":[10,20]},"candidate":{"observed":2,"http_5xx":0,"durations_ns":[11,22]}}]}\n' "$(date +%s)"
} | ./revgate policy --evaluate
```

The example passes the required 5xx check and reports p99 as inconclusive. Use a trusted producer for real evidence. Set `end` to the original window end in Unix seconds. Future timestamps, expired evidence, missing routes, different identities, partial counts and invalid evidence hold the run. A regression exits 1, an invalid policy exits 2 and inconclusive evidence exits 3. Validation prints the resolved rules and a SHA-256 fingerprint over their compact JSON with routes sorted by name. Decimal spelling matters. The digest identifies the policy and does not authenticate evidence. Keep secrets out of all identifiers. There are no transport, interpolation or execution settings.

The CLI reads a single JSON policy line followed by a JSON evidence document to EOF. Limit policy and evidence to 64 KiB and 512 KiB respectively. The `policy-yaml` feature adds `--yaml` for the policy only. Separate a YAML policy from JSON evidence by a line containing `---`. The YAML subset rejects `&`, `*` and `!`.

With `policy,mcp`, start `revgate mcp --policy-tool` to expose the offline `policy` tool. Pass `policy` and `evidence` as JSON strings. The optional composite Action in `action/policy` takes the same inputs plus a trusted `binary` path. Use compact JSON that fits runner environment limits. The policy Action uses Python 3 to check a successful evaluation for a fingerprint, the exact route set and a pass on each required rule. Advisory outcomes can hold or regress without blocking a pass. Both entry points require evidence and use the same evaluator. Neither reads a store or changes the cluster.
