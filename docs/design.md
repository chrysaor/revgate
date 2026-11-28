# Design

Design 0.1, 2026-11-28.

This document covers what the CLI does. [The architecture](architecture.md) covers how the code is organized.

`revgate` answers one question for an agent or a CI job. Did the candidate revision of a Deployment return more HTTP 5xx responses than the baseline revision for the same test requests?

A test sends the same requests to both revisions. The sample app records an OpenTelemetry trace for every request and sends it to one `imbhd` instance, the reference server of [IMBH](https://github.com/moriyoshi/imbh). The CLI reads those traces, compares the HTTP 5xx rates, and prints a verdict with the trace IDs of failed requests. The agent reads the verdict and the trace IDs to explain the result.

## Commands

| Command | Purpose | State |
| --- | --- | --- |
| `compare` | Compare two revisions for one test run and one HTTP route. | Implemented. Checked against `imbhd` 0.9.0. |
| `schema compare` | Print the JSON Schema of the `compare` output. | Implemented. |
| `revisions` | List the revisions of a Deployment and the number of requests observed for each. | Planned. |

```sh
revgate compare \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 \
	--expected-per-revision 100 --max-delta-pp 5 \
	--timeout 30s --output json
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
	"evidence": [
		{"trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "http_status": 500}
	]
}
```

## Output contract

- The command writes one JSON object to stdout and progress logs to stderr.
- `schema/compare.v1.json` is the versioned JSON Schema of that object. `schema_version` changes when a field or a status value changes meaning.
- The command never prompts. It ends within `--timeout`.
- `evidence` holds at most three traces, all from failed candidate requests. It is filled for every status, so a `pass` with a few failures still names them.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `pass` | The 5xx rate rose by no more than `--max-delta-pp` percentage points. |
| 1 | `regression` | The 5xx rate rose by more than `--max-delta-pp` percentage points. |
| 2 | none | A required argument is missing or malformed. stdout is empty. |
| 3 | `inconclusive` | A revision has fewer spans than `--expected-per-revision`. `reason` is `insufficient_spans`, and the object reports expected and observed counts. |
| 4 | `query_failed` | The IMBH request failed or the response could not be read. |
| 5 | none | revgate could not encode or write its report. |

## The verdict

The 5xx rate of a revision is `http_5xx / observed * 100`. `delta_pp` is the candidate rate minus the baseline rate. A `delta_pp` equal to `--max-delta-pp` passes. The CLI computes `delta_pp` from the integer counts with one division, so an increase of exactly 10 points is `10.0` and not `10.000000000000004`.

The CLI polls until both revisions reach `--expected-per-revision` spans or the timeout expires. It never judges a revision on a partial sample, because a missing span could be a missing failure.

## Kubernetes

The CLI works with a standard `apps/v1` Deployment. During a RollingUpdate, Pods of both revisions can receive requests at the same time, so a span must say which revision served it.

The sample app reads its `pod-template-hash` label through the Downward API and records the value in the OpenTelemetry resource attribute `k8s.pod.label.pod-template-hash`. The hash changes when only a Pod environment variable changes, so it separates two rollouts of one app version. `service.version` is the app version shown in reports.

The sample app also records the namespace, the Deployment name, and the test run ID. It sends traces over OTLP to one `imbhd` instance.

## The query

The CLI sends SQL to `POST /api/query` and reads SERVER spans for one run and one route. It counts each `(trace_id, span_id)` pair once, because an exporter can send the same span again.

| Filter | Where the value lives |
| --- | --- |
| `--route` | The span name. The HTTP span conventions name a SERVER span `{method} {http.route}`. |
| `--namespace` | Resource attribute `k8s.namespace.name`. |
| `--deployment` | Resource attribute `k8s.deployment.name`. |
| `--baseline`, `--candidate` | Resource attribute `k8s.pod.label.pod-template-hash`. |
| `--run-id` | Span attribute `revgate.run_id`. |

### Difference from design 0.1

Design 0.1 counted 5xx responses in SQL with `json_get_num(attributes, 'http.response.status_code')`. The CLI filters on string attributes in SQL, selects the `attributes` JSON text, and reads the status code in Rust.

`json_get_num` exists in `imbhd` 0.9.0, although the IMBH documentation does not list it. Counting in SQL is therefore possible. The CLI keeps the row-level query because it needs each `(trace_id, span_id)` pair to count a resent span once, and `imbhd` stores a resent span as a second row.

### What `scripts/verify all` confirms against a real `imbhd`

The script starts `ghcr.io/moriyoshi/imbh:0.9.0`, sends spans over OTLP/HTTP, and runs the built CLI. It confirmed these facts on 2026-11-29:

- `/api/query` answers with a JSON array of row objects.
- `kind` holds the text `SERVER`.
- `json_get_str` treats a key with dots, such as `k8s.namespace.name`, as one key. It returns null for a number.
- `hex(trace_id)` returns 32 lowercase hexadecimal digits with no prefix.
- `attributes` is a flat JSON object, and an integer attribute stays a JSON number.
- `imbhd` stores a resent span again. The CLI counts it once.
- A query error answers with status 400 and `{"error": "..."}`.

## Reproduction test

The test runs on kind. It confirms each rollout with `kubectl rollout status`, then sends the same 100 requests to each revision. The sample app samples every trace. The sender records the real HTTP status of each request, and the test compares those counts with the counts from the CLI.

| Situation | Expected result |
| --- | --- |
| 100 requests each, zero 5xx on both | `pass`, exit code 0 |
| 100 requests each, 5xx rises from 0 to 10 | `regression`, +10 percentage points, candidate failure trace IDs, exit code 1 |
| Only 80 candidate traces arrive before the timeout | `inconclusive`, expected 100 and observed 80, exit code 3 |
| Both revisions serve requests at once and a span is sent twice | Counts are per serving revision. The repeated span counts once. |

`tests/` runs these four rows against a fake `imbhd`, and `scripts/verify all` runs the first three against a real `imbhd` with spans that a script sends. The kind test, with a real Deployment and a real app, is the next milestone.

On 2026-11-28 the Kubernetes project maintained versions 1.35 to 1.37. The kind test targets the kind v0.33.0 node images for 1.37.0 and 1.35.8.

## Production sampling

A production collector often keeps error traces and drops most successful ones. A span count is then not a request count. In that setup, compute the 5xx rate from HTTP request metrics and use traces only as evidence of failure. This version assumes every trace is kept.

## References

- Deployment and compatibility: [Deployment](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/), [Downward API](https://kubernetes.io/docs/concepts/workloads/pods/downward-api/), [Kubernetes releases](https://kubernetes.io/releases/), [kind v0.33.0](https://github.com/kubernetes-sigs/kind/releases/tag/v0.33.0)
- Collection and query: [OpenTelemetry Rust examples](https://github.com/open-telemetry/opentelemetry-rust/blob/main/examples/README.md), [HTTP span conventions](https://opentelemetry.io/docs/specs/semconv/http/http-spans/), [IMBH server](https://docs.rs/crate/imbh-server/0.9.0)
- Tests and agent use: [trace-diff](https://github.com/ahmed-hashim-pro/trace-diff) compares OTLP files and has pass and regression CI examples. The [Google Workspace CLI agent guide](https://github.com/googleworkspace/cli/blob/main/CONTEXT.md) is the model for call examples, schema lookup, and output limits.
