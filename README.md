# revgate

[![ci](https://github.com/chrysaor/revgate/actions/workflows/ci.yml/badge.svg)](https://github.com/chrysaor/revgate/actions/workflows/ci.yml)

`revgate` tells an agent or a CI job whether a new revision of a Kubernetes Deployment returns more HTTP 5xx responses than the revision before it.

You send the same test requests to both revisions. `revgate` reads the OpenTelemetry traces of those requests from [IMBH](https://github.com/moriyoshi/imbh), compares the 5xx rates, and prints one JSON object with a verdict and the trace IDs of failed requests.

The project is at an early stage. `compare` passes its tests against a fake `imbhd`, against a real `imbhd` 0.9.0 with spans that a script sends, and on kind clusters with Kubernetes 1.37.0 and 1.35.8, where a sample app on a real Deployment records the spans during rolling updates. See [the design](docs/design.md), [the architecture](docs/architecture.md), and [the tests](docs/testing.md).

## Install

```sh
cargo install --git https://github.com/chrysaor/revgate
```

The build needs Rust 1.85 or later.

## Compare two revisions

A revision is the `pod-template-hash` of its ReplicaSet. Read the two hashes with `kubectl get replicasets`.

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
	"evidence": [
		{"trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "http_status": 500}
	]
}
```

The command writes the JSON object to stdout and progress logs to stderr. It never prompts, and it ends within `--timeout`.

`--imbh-url` accepts only `http://` addresses in this version. You can set it with the `REVGATE_IMBH_URL` environment variable instead.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `pass` | The 5xx rate rose by no more than `--max-delta-pp` percentage points. |
| 1 | `regression` | The 5xx rate rose by more than `--max-delta-pp` percentage points. |
| 2 | none | A required argument is missing or malformed. |
| 3 | `inconclusive` | A revision has fewer spans than `--expected-per-revision`. More spans than that are all counted. |
| 4 | `query_failed` | The IMBH request failed or the response could not be read. |
| 5 | none | revgate could not encode or write its report. |

Print the JSON Schema of the output with `revgate schema compare`. The same schema is in [`schema/compare.v1.json`](schema/compare.v1.json).

## What your app must record

`revgate` finds requests by these attributes. Set them in the app under test.

| Attribute | Kind | Value |
| --- | --- | --- |
| `k8s.namespace.name` | Resource | The namespace of the Pod. |
| `k8s.deployment.name` | Resource | The name of the Deployment. |
| `k8s.pod.label.pod-template-hash` | Resource | The `pod-template-hash` label of the Pod, read through the Downward API. |
| `revgate.run_id` | Span | The ID of the test run that sent the request. |
| `http.response.status_code` | Span | The HTTP status code, as the HTTP span conventions define it. |

The SERVER span name must be `{method} {route}`, such as `GET /checkout`. The app must keep every trace of a test run. A sampler that drops successful traces makes the counts wrong. `imbhd` accepts OTLP/HTTP protobuf and rejects OTLP/JSON.

The Pod reads its `pod-template-hash` label with the Downward API:

```yaml
env:
  - name: POD_TEMPLATE_HASH
    valueFrom:
      fieldRef:
        fieldPath: metadata.labels['pod-template-hash']
```

[`examples/checkout`](examples/checkout) is a small Rust app that records all of these with the OpenTelemetry SDK, and [`deploy/kind/demo.yaml`](deploy/kind/demo.yaml) deploys it. An old Pod must keep serving for a few seconds after it is told to stop, because `kubectl rollout status` finishes before kube-proxy stops sending it requests. The sample Deployment uses a `preStop` sleep of 5 seconds.

## Contribute

Read [CONTRIBUTING.md](CONTRIBUTING.md). Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
