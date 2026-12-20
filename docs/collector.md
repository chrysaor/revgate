# Attach revgate without a change to the app

`revgate` reads five attributes of each SERVER span. The sample app in `examples/checkout` records all of them with the OpenTelemetry SDK. An app that only runs an OpenTelemetry agent records none of the three that revgate filters on. An OpenTelemetry Collector between the app and the trace store can add them, so the app keeps its code, its build, and its Deployment.

| Attribute | Kind | Who sets it without a change to the app |
| --- | --- | --- |
| `k8s.namespace.name` | Resource | The `k8s_attributes` processor. |
| `k8s.deployment.name` | Resource | The `k8s_attributes` processor. |
| `k8s.pod.label.pod-template-hash` | Resource | The `k8s_attributes` processor, from the `pod-template-hash` label of the Pod. |
| `revgate.run_id` | Span | The `transform` processor, from the request header that the agent captures. |
| `http.response.status_code` | Span | The agent. |

[`deploy/kind/collector.yaml`](../deploy/kind/collector.yaml) is a complete setup: a Collector with both processors, its RBAC, and the Spring Boot app of [`examples/spring-boot`](../examples/spring-boot) with no OpenTelemetry code and no `pod-template-hash` in its environment. The separate journey `kind-collector` of `scripts/verify-kind collector` rolls that app from one revision to another, sends 100 requests to each with `revgate send`, and checks that `compare` reports the regression, that `doctor` passes every check, and that `revisions` lists the `pod-template-hash` labels of both ReplicaSets.

## The resource attributes: `k8s_attributes`

The processor finds the Pod that sent each batch of spans and copies its metadata into the resource of the spans.

```yaml
processors:
  k8s_attributes:
    auth_type: serviceAccount
    pod_association:
      - sources:
          - from: connection
    extract:
      metadata:
        - k8s.namespace.name
        - k8s.deployment.name
        - k8s.pod.name
      labels:
        - tag_name: k8s.pod.label.pod-template-hash
          key: pod-template-hash
          from: pod
```

- `from: connection` finds the Pod by the source address of the OTLP connection. In the kind setup the app sends straight to the Collector Service, so the address is the Pod IP. A setup in which spans reach this Collector through another Collector was not checked.
- Collector 0.165.0 logs that `k8sattributes` is a deprecated alias of `k8s_attributes`.
- `tag_name` names the attribute. Set it to `k8s.pod.label.pod-template-hash`, the name that revgate reads, or pass the name you chose to `--revision-attribute`.

The processor reads Pods, Namespaces, and ReplicaSets from the Kubernetes API. In the kind setup its service account has this ClusterRole, and the Collector logged no error or warning:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: revgate-otel-collector
rules:
  - apiGroups: [""]
    resources: [pods, namespaces]
    verbs: [get, list, watch]
  - apiGroups: [apps]
    resources: [replicasets]
    verbs: [get, list, watch]
```

## The run ID: capture the header, then `transform`

`revgate send` puts the run ID in the `x-revgate-run-id` header of each request. The OpenTelemetry Java agent 2.34.0 records a request header when `OTEL_INSTRUMENTATION_HTTP_SERVER_CAPTURE_REQUEST_HEADERS=x-revgate-run-id` is set. It records the header as the attribute `http.request.header.x-revgate-run-id`, and its value is a list of strings: `["smoke-42"]`, `["a","b"]` for two headers, and `[""]` for an empty one. A request without the header has no such attribute.

A list never equals `--run-id`. `imbhd` stores the list as a JSON array, and its `json_get_str` returns null for it. The `clickhouse` exporter stores it as the text `["smoke-42"]`. For this reason `--run-id-attribute` rejects a name that starts with `http.request.header.`.

The `transform` processor copies the first element to the string attribute `revgate.run_id`:

```yaml
processors:
  transform:
    error_mode: ignore
    trace_statements:
      - set(span.attributes["revgate.run_id"], span.attributes["http.request.header.x-revgate-run-id"][0]) where span.kind == SPAN_KIND_SERVER and IsList(span.attributes["http.request.header.x-revgate-run-id"])
```

These facts come from Collector contrib 0.165.0:

- The statement changes only SERVER spans whose header attribute is a list. A span without the header gets no `revgate.run_id`.
- Each path starts with `span.`, which tells the Collector the context of the statement. Without the prefix, `otelcol-contrib validate` fails with `unable to infer context from statements`.
- An empty list makes `[0]` fail. With `error_mode: ignore` the Collector logs a warning and exports the span without `revgate.run_id`. With `error_mode: propagate` it answers the OTLP request with 503 and stores none of its spans.
- The header attribute stays on the span. revgate does not read it.
- The exporter is `otlp_http`. Collector 0.165.0 logs that `otlphttp` is a deprecated alias.

The same statement works in front of the `clickhouse` exporter.

The Python instrumentation of Flask 0.66b2 records the header with underscores, as `http.request.header.x_revgate_run_id`, and joins two headers into one element. Add a second statement with that key for a Python service.

### Baggage, an alternative

The Java agent copies a baggage entry into every span it starts when `OTEL_JAVA_EXPERIMENTAL_SPAN_ATTRIBUTES_COPY_FROM_BAGGAGE_INCLUDE=revgate.run_id` is set. A request with `baggage: revgate.run_id=smoke-42` then gets the string attribute `revgate.run_id` with no Collector processor. Send the header with `revgate send --header 'baggage=revgate.run_id=smoke-42'`. The setting is experimental, and baggage travels on to every service that the app calls.

## Spring Boot tracing without the agent

Spring Boot 4.2.0 traces with Micrometer Tracing when the app depends on `spring-boot-starter-opentelemetry`. That is a change to the build, and the default names of its spans do not match revgate:

| | `management.observations.conventions=micrometer`, the default | `management.observations.conventions=open-telemetry` |
| --- | --- | --- |
| Span name | `http get /checkout` | `GET /checkout` |
| Status | `status`, the string `"500"` | `http.response.status_code`, the string `"500"` |

revgate selects spans by the name `{method} {route}`, so it finds no span with the default conventions. Set `management.observations.conventions=open-telemetry`. revgate reads the status string `"500"` as the number 500.

Spring Boot has no property that records a request header the way the agent does. `management.tracing.baggage.remote-fields=revgate.run_id` with `management.tracing.baggage.tag-fields=revgate.run_id` reads `baggage: revgate.run_id=<id>` and records the string attribute `revgate.run_id`. `management.tracing.sampling.probability` defaults to 0.1. A request with a sampled `traceparent`, such as each request of `revgate send`, is kept, and other requests are sampled.

## Other attribute names

When the spans hold the values under other names, name them with flags. Each flag has an environment variable, and each command takes all three.

| Flag | Variable | Default |
| --- | --- | --- |
| `--revision-attribute` | `REVGATE_REVISION_ATTRIBUTE` | `k8s.pod.label.pod-template-hash` |
| `--run-id-attribute` | `REVGATE_RUN_ID_ATTRIBUTE` | `revgate.run_id` |
| `--status-attribute` | `REVGATE_STATUS_ATTRIBUTE` | `http.response.status_code` |

```sh
revgate compare --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100 \
	--status-attribute http.status_code
```

- A name is 1 to 255 ASCII letters, digits, `.`, `_`, `-`, and `/`.
- The Python instrumentation records the status as `http.status_code` unless `OTEL_SEMCONV_STABILITY_OPT_IN=http` is set.
- `revgate doctor` names the attribute of each check in its JSON, as `attribute`, and in its text, in what to fix.
