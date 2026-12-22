# Evidence reader study

[Scope](https://github.com/chrysaor/revgate/issues/135) · [Finite producer contract](usage.md#evaluate-a-finite-pipeline-run)

No native reader is accepted. On 2026-12-22, searching open and closed repository issues by each product name in titles and bodies found only the study and [a ClickHouse issue](https://github.com/chrysaor/revgate/issues/39) that excluded Jaeger. This narrow demand signal is a tie. Revisit when a user supplies a reproducible deployment, independent coverage data and a gap in the producer contract.

| Rank | Source | Coverage boundary | Operations and maintenance | Decision |
| --- | --- | --- | --- | --- |
| 1 | [PostgreSQL](https://www.postgresql.org/docs/current/sql-set-transaction.html) | One repeatable-read snapshot can preserve a consistent view. It cannot prove all expected events arrived. | One scoped view and bounded ordered query. A native driver adds TLS, pooling and schema support. | Defer driver. Use a producer with an independent request manifest and completion record. |
| 2 | [Jaeger](https://www.jaegertracing.io/docs/2.23/architecture/apis/) | Compare known IDs with [Tempo](https://grafana.com/docs/tempo/latest/api_docs/). Either lookup can miss unsampled traces. Successful lookups alone cannot establish a denominator. | One call per known ID, plus v3 OTLP handling and deadlines. | Defer. Keep sampled traces diagnostic. |
| 3 | [Loki](https://grafana.com/docs/loki/latest/reference/loki-http-api/) | A full page can hide additional lines at the last timestamp. Advancing by time can skip ties. Dropped events may leave a short page. | Low setup, expensive reconciliation across streams. | Defer. Use logs for diagnosis. |
| 4 | [Elasticsearch](https://www.elastic.co/docs/reference/elasticsearch/rest-apis/paginate-search-results) | Require all shards, a live point in time and strict progress by timestamp and unique tie-breaker. Even a consistent index can omit events. | Maintain PIT lifecycle, mappings, pagination, shard checks and resource caps. | Defer. Use logs for diagnosis. |

Only a trusted independent inventory of expected requests, revision attribution, full interval and finalization can justify producing complete evidence. Reject duplicates, gaps, late data, partial responses and limit hits. Never combine pages from different snapshots. No output of this study authorizes promotion.

## Reproduce

Run `python3 -I scripts/check-readers.py` for fault fixtures. Add `--measure` for the CPU study and disposable PostgreSQL 18.7 container. Docker uses a temporary data directory, no network and no host database credentials. The database administrator creates a synthetic table and view. A separate role receives SELECT on the view. The harness uses an isolated trust-authenticated server solely for this experiment.

On macOS arm64 with CPython 3.12.8, the median of eleven 10,000-replay batches gave these per-replay costs. They cover compact JSON decoding and checking three synthetic identities. They exclude network, indexing and backend query time. The log and trace fixtures model failure semantics and use normalized fields. They do not certify wire compatibility or relative backend performance.

| Fixture | Operations modeled | Bytes | Microseconds |
| --- | --- | ---: | ---: |
| Loki | 1 range query | 31 | 1.52 |
| Elasticsearch | 2 pages | 127 | 2.56 |
| Jaeger | 3 lookups | 262 | 2.07 |
| Tempo | 3 lookups | 262 | 2.09 |

The separate PostgreSQL trial took 43.2 ms including docker exec, psql and the concurrent writer. A parameterized query read 300 rows, a quote-containing revision matched zero, and a limit of 101 detected overflow for a cap of 100. A second session inserted row 301. The same snapshot returned 300, then a new snapshot returned 301. Direct table reads and view deletes were denied. Use a fixed view over purpose-built telemetry, bound parameters, read-only transactions, a deadline and a limit of capacity plus one. Never query business tables.
