# Count the requests from metrics

`revgate compare --rate-from metrics` with `imbhd` counts the requests and the 5xx of each revision from the cumulative histogram `http.server.request.duration` in the window of the spans of the run. The spans still give the evidence and the p95. The report adds `"rate_from": "metrics"`.

## Sub-features

- `compare-sampled-spans-inconclusive` exits 3 on a run whose sampler kept one in ten successful spans: 10 baseline spans and 19 candidate spans, 10 of them 5xx.
- `compare-sampled-metrics-regression` exits 1 on the same run with `--rate-from metrics`, with 100 requests and 10 5xx for the candidate and `"delta_pp":10.0`. A `GET /health` series and a series that started after the window do not count.
- `compare-sampled-metrics-mark` shows `"rate_from":"metrics"` in the report.

## How to get to it (user POV)

- Run `revgate compare` with `--rate-from metrics` or `REVGATE_RATE_FROM=metrics`, on `imbhd` only.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **All scripted cases.** Run `scripts/verify journeys`. The lines `PASS  compare-sampled-spans-inconclusive`, `PASS  compare-sampled-metrics-regression`, and `PASS  compare-sampled-metrics-mark` appear.
- **A sampled run by hand.** Run `scripts/verify send --deployment sampled case-m1 aaaaaaaaaa:100:0:sampled-10 bbbbbbbbbb:100:0:sampled-10`, then `scripts/verify compare -- --namespace demo --deployment sampled --run-id case-m1 --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --max-delta-pp 5 --rate-from metrics --timeout 3s`. The exit code is 0, and `stdout.json` has `"observed":100` for both revisions.

## Gotchas

- The mode `sampled-<n>` of `scripts/send-spans.py` sends every 5xx span and one in `n` of the successful spans, and posts the histogram to `/v1/metrics` of `imbhd` only, as OTLP protobuf. `imbhd` refuses JSON there.
- Each `sampled-` run adds its counts to the same series of the Deployment `sampled`, so give the Deployment to no other journey.
- ClickHouse and Tempo hold no metrics that revgate reads, so these journeys have no twin, and `--rate-from metrics` with another store exits 2.
