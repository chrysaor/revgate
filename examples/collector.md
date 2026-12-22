# Preflight a bounded Collector export

Build with `cargo build --locked --example collector`. The example reads one object on stdin, writes one JSON result and opens no listener. It uses existing dependencies. The example, fixture test and Docker runner are excluded from the default crate. Run `python3 -I scripts/check-collector-export.py` to post synthetic OTLP metrics to a digest-pinned Collector 0.165.0 on loopback and validate its file export.

## Prepare the stream

1. Use the Kubernetes attributes processor with Pod association by UID. Extract `k8s.namespace.name`, `k8s.deployment.name` and `k8s.pod.uid`. Copy the Pod label `pod-template-hash` to the resource attribute `revgate.revision`. Drop exports with unresolved identity.
2. Keep one server instrument and one instrumentation scope per resource. Map the route template to `http.route`, the method to `http.request.method` and the status code to `http.response.status_code`. Rename legacy `http.method` and `http.status_code` explicitly. Use the route template registered by the service. Raw request paths can contain secrets.
3. Use explicit cumulative histogram points at exact UTC minute boundaries, including both ends. The controlled fixture has one stable HTTP status in 100–499 and one in 500–599 per Pod. Both streams must exist even if the counter stays zero. Extra point dimensions, changing codes within a class, missing minutes, resets and conflicting retries all hold the run. A normal service with several codes per class needs a separately validated upstream aggregation. Never drop counts to fit the contract.
4. Keep the processor output to the fields in [the fixture](../scripts/check-collector-export.py). Supply one OTLP JSON export object. An HTTP success or an OTLP acknowledgement cannot prove all points arrived.

| Plan source | Metric | Unit | Constraints |
| --- | --- | --- | --- |
| `otel` | `http.server.request.duration` | `s` | [Server duration](https://opentelemetry.io/docs/specs/semconv/http/http-metrics/) only |
| `legacy` | `http.server.duration` | `ms` | Normalize the legacy attribute names first |
| `istio` | `istio_request_duration_milliseconds` | `ms` | Filter [Istio reports](https://istio.io/latest/docs/reference/config/metrics/) to `reporter=destination`. Map the response code and enrich the method, template and Pod identity before export. A source reporter in the input fails validation. |

## Supply a separate plan

Save the following as `plan.json`. The inventory and the expected **per-revision** count must come from the rollout and the independent sender. Use a closed window of at most one day. Freshness and run provenance must be verified by the caller.

```json
{"source":"otel","namespace":"demo","deployment":"app","method":"GET","route":"/pay","baseline":"blue","candidate":"green","baseline_pods":["a"],"candidate_pods":["b"],"start":1767225600,"end":1767225780,"expected":300}
```

```sh
{ printf '{"plan":'; cat plan.json; printf ',"export":'; cat metrics.json; printf '}\n'; } |
  target/debug/examples/collector
```

The input cap is 8 MiB. Each point needs the same 1–64 strictly increasing millisecond-aligned finite bounds plus the overflow bucket. The sum of the [per-bucket counts](https://opentelemetry.io/docs/specs/otel/metrics/data-model/) must equal the point count. The example converts them into cumulative upper bounds including `+Inf`. An omitted proto3 count denotes zero only when the buckets sum to zero. The result is limited to 4,096 series. Native and exponential histograms, delta temporality, submillisecond bounds and numeric flags indicating missing values produce a hold.

Exit 0 and `validated` mean the series passed preflight. **Never promote on this status.** The `series` array feeds the aligned matrix format. Apply a separate rollout comparison with conservative latency bounds before promotion. Exit 3 means inconclusive and exit 5 means output failed. The `collector_` tests in `tests/prometheus.rs` compare both passing and regressing deadlines with Prometheus and ClickHouse fixtures.
