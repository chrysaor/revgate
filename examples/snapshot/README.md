# Save a baseline for a later latency comparison

Use this Rust example with a finite run from a trusted test sender. It writes a new distribution file for **one revision and one route**. It never chooses a release, queries a database or grants permission to promote.

```sh
cargo build --locked --example snapshot
export REVGATE_CAPTURE_PLAN=examples/snapshot/plan.json
export REVGATE_EVENTS=examples/snapshot/events.ndjson
export REVGATE_SNAPSHOT=run-7-blue.json
target/debug/examples/snapshot
```

Use a fresh file name in a private, trusted directory. Require a successful exit before recording the new artifact. The [plan](plan.json) and [events](events.ndjson) demonstrate the input contract. The three-response example tests collection only. It is too small to authorize a percentile check.

1. Freeze the run, revision, normalized route, instrument, workload profile, UTC window and request count independently of the observations. Use a fresh run ID. Choose comparable workload profiles, including concurrency and request mix. Never put credentials, customer IDs or query strings in labels.
2. Feed an ordered sender export with one final response per request, then a final completion record. Use request numbers assigned before dispatch, starting at 1. `at` is the completion time in Unix seconds in the half-open interval [start, end). `duration_us` is an integer duration in microseconds. Require a newline after each record. A missing response must leave a gap. The files are bounded to 128 KiB for the plan and 16 MiB for observations with at most 4 KiB per line. This is a sender export, distinct from a multi-producer log stream.
3. The output adds the error count, format `exact_us` and sorted [duration, frequency] pairs for non-5xx responses to the plan. No response bodies, per-request IDs or individual timestamps are retained. Rare durations can still be identifiable. Use restricted artifact access and a short retention period.
4. Require a closed window and independently review the known-good release before pinning the artifact. Save the origin and digest in trusted CI metadata. Verify them before reading the artifact back. Use a write-protected artifact store if immutability is required. Local exclusive creation prevents accidental replacement by this tool. Other processes with write access can change a file.
5. For concurrent comparisons, export both revisions over the same window. For the historical comparison in #118, select the prior run explicitly, cap its age and load difference, and pin candidate times and each expected count. A missing artifact is a hold. Never fall back to an arbitrary previous green build.

The output uses a temporary file in the destination directory followed by an exclusive hard link. The filesystem must support hard links. Exit 0 means saved, 2 missing destination, 3 incomplete or invalid capture and 5 publication failure, including an existing destination. Run `cargo test --locked --example snapshot` for synthetic tests.
