# Compare a finite pipeline run

This Rust example judges HTTP 5xx deltas and optional p95 and p99 changes without a store or a cluster. It consumes a trusted test plan and newline-delimited response records. Run from the checkout root with Rust installed.

```sh
cargo build --locked --example pipeline
export REVGATE_PLAN=examples/pipeline/plan.json
target/debug/examples/pipeline < examples/pipeline/events.ndjson
REVGATE_INPUT=examples/pipeline/events.ndjson target/debug/examples/pipeline
```

To exercise a regression, change the second green response from 200 to 503. For a hold, drop the final line. Check both the process status and the output. An upstream failure in a pipe must block promotion even when the downstream command succeeds. Use Bash with `set -o pipefail` and check the whole pipeline.

## Contract

- Choose a fresh run ID, route, revision pair, minimum per revision and maximum increase in percentage points before sending requests. Name every expected producer and its exact request count independently of the observed data. The sample floor of two is only a fixture. For a split with unknown counts, use an independent sender manifest and the original minimum. If you cannot establish the population, do not approve a rollout from the logs.
- Use a distinct `source` for each producer, such as Pod UID, container and restart number joined with dots. A plan has at most 512 streams. Each belongs to exactly one revision. Keep the trusted plan outside the producer's control.
- Send one JSON object per line with v=1, run, route, revision, source, seq and a final HTTP status from 200 to 599. Sequence numbers start at 1 per source and must correspond to preassigned requests. Interleaving between sources is allowed. Never renumber records after filtering. A timeout or absent reply must remain a gap. End each source with the next sequence number and `"end":true` in place of status. Finish with a newline and EOF. See [events](events.ndjson) and [plan](plan.json).
- The example accepts a local file in REVGATE_INPUT or standard input when unset. Input is bounded to 16 MiB, each line to 4 KiB, the plan to 128 KiB and reading plus evaluation to 30 seconds. Do not pass tokens or raw request bodies. No data is uploaded.
- The example emits its own versioned JSON summary. Exit 0 means a complete pass for this run, 1 a regression, 2 a configuration error, 3 insufficient or invalid evidence and 5 an output failure. Replaying the same run produces the same verdict. Only use it for the matching deployment and run. This interface cannot authenticate the producer, establish freshness independently or infer missing traffic from arbitrary access logs.

Run `cargo test --locked --example pipeline` for the synthetic checks.

## Check the setup

Run `time sh scripts/quickstart.sh` from a fresh checkout. The target is under five minutes to reproduce all four outcomes, including the first build. CI checks the JSON and individual exit codes on Linux and macOS. The tiny sample exercises control flow only.

After two weeks of use, you can [share feedback](https://github.com/chrysaor/revgate/issues/112) about time to first verdict, whether you used the tool for another rollout, and any setup friction. Omit credentials and production details. The example sends no telemetry.

## Select latency checks

Add either or both of these fields to the trusted plan object.

```json
{
  "p95": {"mode": "required", "max_increase_pct": "10"},
  "p99": {"mode": "report", "max_increase_pct": "20"}
}
```

For each selected percentile, choose `required` to enforce the limit or `report` to display it. Omit both for the original status-only input and output. Each stream keeps its own exact planned request count. The two revisions can have different totals.

When a check is selected, include an integer `duration_ns` from 0 through 9223372036854775807 on every non-5xx response. A 5xx response still counts toward the error rate and its optional duration is excluded from latency. End records never carry a duration. For example, a 100 ms response looks like this.

```json
{"v":1,"run":"ci-42","route":"GET /checkout","source":"uid1.web.0","revision":"blue","seq":1,"status":200,"duration_ns":100000000}
```

Use at least 72 eligible responses for p95 and 368 for p99 on each side. A required check below its floor holds the run unless another required check regressed. The two-response quick start cannot establish either percentile. Invalid or incomplete records hold the run even if the selected limits are advisory.

The optional `percentiles` array uses the [tagged comparison](../../docs/usage.md#select-tagged-percentiles) definitions. It reports nearest-rank durations in nanoseconds, counts, the signed change, exact-limit verdict and reason. A zero baseline admits only zero and leaves the percentage undefined. Compare runs only under equivalent load and timed at the same boundary.
