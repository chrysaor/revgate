# Collect a finite run from mounted container logs

The Rust example reads a trusted local directory from a sidecar or a CI job. Mount only the structured run files read-only. Do not mount the host log directory or pass Kubernetes credentials. Each producer pre-creates an empty `<source>.ndjson` file and appends one JSON record per line. Use one directory per run. Bind the source to the Pod UID, container and restart count in the trusted manifest. Never splice output across restarts.

```sh
cargo build --locked --example log_poll
export REVGATE_PLAN=/run/manifest.json REVGATE_LOG_DIR=/run/observations
REVGATE_POLL_MS=1000 REVGATE_TIMEOUT_MS=20000 target/debug/examples/log_poll > collected.ndjson
```

An inventory looks like this. Set expected counts independently of the observed records. A full pipeline plan may carry additional policy fields ignored by the collector.

```json
{"v":1,"run":"ci-42","route":"GET /checkout","streams":[{"source":"uid1.web.0","revision":"blue","expected":1}]}
```

The matching `uid1.web.0.ndjson` contains the following two lines, each with a trailing newline.

```json
{"v":1,"run":"ci-42","route":"GET /checkout","source":"uid1.web.0","revision":"blue","seq":1,"status":200}
{"v":1,"run":"ci-42","route":"GET /checkout","source":"uid1.web.0","revision":"blue","seq":2,"end":true}
```

The producer assigns contiguous sequence numbers before sending. End the stream only after the run has closed. Every poll verifies the entire previous prefix and parses only newly completed lines. This favors integrity over bandwidth for small runs. The reader requires regular files, at most 512 sources, 4 KiB per line, 128 KiB for the inventory and 16 MiB total for a poll. The interval is 100 to 60,000 ms and the observation budget is 100 to 300,000 ms. An external job deadline also protects against blocked filesystem calls. Use a trusted local volume with append-only files.

Exit 0 means collection completed. It never authorizes deployment. Validate the result against both revisions with the pipeline example from #114 using the same trusted plan. Save the file first for collection periods longer than the downstream reader timeout. Exit 3 means invalid evidence or timeout and 5 means output failure. Discard any output on failure. Never synthesize missing records, end markers or request counts from a log tail.

| Interface | Useful when | Completeness risk |
| --- | --- | --- |
| Mounted files | An application or sidecar can export a dedicated finite stream. | Truncation, edits and gaps must hold the run. |
| [Kubernetes container logs](https://kubernetes.io/docs/concepts/cluster-administration/logging/) through kubectl or the API | Investigating Pod output with read-only access. | Rotation hides older files. A successful read cannot prove coverage. |
| Collector export | Many Pods already use centralized telemetry. | Retry overlap, sampling and ingestion delays require independent source counts. |
| CI file or pipe | The sender already knows the request inventory. | Require successful upstream exit, exact run identity and completion markers. |

Only mounted files are polled here. No API requests or deployment writes occur. Test with `cargo test --locked --example log_poll`.
