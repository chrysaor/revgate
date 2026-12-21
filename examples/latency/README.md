# Compare p95 and p99 with a selected baseline

Run this Rust example from a checkout. It reads local distributions for one route. It never changes a cluster. It does not change the flags or output of the released CLI.

```sh
cargo build --locked --example latency
export REVGATE_POLICY=examples/latency/policy.json
export REVGATE_BASELINE_FILE=examples/latency/blue.json
export REVGATE_CANDIDATE_FILE=examples/latency/green.json
target/debug/examples/latency
```

The [fixture policy](policy.json) produces a regression with exit 1.

| Required | Check | Baseline | Candidate | Limit | Result |
| --- | --- | ---: | ---: | ---: | --- |
| Yes | p95 increase | 100 ms | 110 ms | 10% | Pass |
| Yes | p99 increase | 300 ms | 450 ms | 20% | Regression |
| No | p99 duration | 300 ms | 450 ms | 500 ms | Pass |

## Options

- Pin the current run, window in Unix seconds, route, source, workload profile, revisions and expected counts in an independent trusted policy. Choose the minimum per revision and the relative 5xx margin in percentage points. Require unique run IDs and verify the policy belongs to the intended deployment. The fixture timestamps are synthetic.
- Use between one and four checks. For each choose `p` of 95 or 99, a `limit` of `increase_pct` or `ms`, a nonnegative decimal string `value` and a `mode` of `required` or `report`. Omit unused checks. A report-only result never vetoes a deployment. With only report checks, 5xx and request completeness still govern. Each percentile and limit pair can occur once.
- Default to a concurrent baseline. Both populations must cover the same run and window. For historical mode add `"history":{"run":"known-good-7","max_age_s":86400,"load_tolerance_pct":5}` to the policy. Supply the corresponding baseline file. Its window must end by the candidate start and have the same length. The count difference must be within the selected integer percentage of prior load. Age is measured from the prior window end to the evaluation clock. Require matching source, workload profile, route and format. A stale or missing control holds. There is no automatic fallback. Select profiles independently to capture region, traffic mix, resource limits and instrumentation.
- Supply only trusted CI artifacts. Verify artifact origin and digest externally. Counts alone cannot establish integrity, prove equal workload characteristics or detect biased sampling. Neither mode discovers an earlier release automatically. No direct database query occurs.

## Data and verdict

The snapshot contains `errors` (HTTP 5xx) and ordered `bins` of [integer microseconds, number of non-5xx responses]. Use exact durations with `exact_us`. For `buckets_us`, each pair gives the inclusive upper bound and the count **in that bucket**. Convert cumulative counts to disjoint counts, retain zero buckets and sum request counts across Pods with identical boundaries. Only provide finite bounds covering every eligible response. Refuse an unbounded tail. Do not supply per-Pod quantiles or sampled access logs. Both files are limited to 16 MiB.

The example uses nearest rank and inclusive limits. It checks the worst possible increase for a pass and the best possible increase for a regression. Overlap is inconclusive. A zero baseline permits only zero candidate duration under a relative policy. The displayed percentage is null for a zero baseline or uncertain bounds. It never determines the verdict.

Each required percentile needs the configured floor of eligible non-5xx responses on each side and at least 72 for p95 or 368 for p99. These minima bound the chance of missing the entire upper tail under independent sampling (`p^n ≤ 0.025`). They do not establish a confidence interval for the increase. Use a larger preselected sample for high-risk rollouts.

The JSON report uses microsecond intervals and separate check outcomes. Exit 0 requires all mandatory checks to pass. Exit 1 reports an observed regression, 2 invalid configuration, 3 missing or inconclusive evidence, and 5 output failure. Only trust complete output from the current invocation. Test with `cargo test --locked --example latency`.
