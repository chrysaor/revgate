# Judge live traffic

`revgate compare --live <duration>` with `imbhd` judges the live traffic of both revisions over a window that ends at `--until` or when the command starts, without a run ID. The requests come from the cumulative histogram `http.server.request.duration` and the evidence from the failed candidate spans that started in the window. The report adds `"rate_from": "metrics"` and `live` with `start` and `end`.

## Sub-features

- `compare-live-regression` exits 1 with 1002 requests and 2 5xx for the baseline and 1000 requests and 30 5xx for the candidate at `--max-delta-pp 1`. A series that ended before the window, one that started after it, and a `GET /health` series do not count.
- `compare-live-settles` checks that the regression did not wait: every series has a point after the window.
- `compare-live-window` reads the same window from an `--until` in `+09:00` and shows it in UTC.
- `compare-live-evidence` holds the three failed candidate spans of the window and not the one before it.
- `compare-live-pass` exits 0 at `--max-delta-pp 5`, and `compare-live-inconclusive` exits 3 at `--expected-per-revision 1001`.
- `compare-live-restarted-pod` adds the two series of a candidate Pod that restarted in the window to the same counts, and `compare-live-restarted-pod-waits` checks that it waited until the timeout for the old series.

## How to get to it (user POV)

- Run `revgate compare` with `--live` and no `--run-id`, on `imbhd` only, and `--until` to judge a window that has passed.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **All scripted cases.** Run `scripts/verify journeys`. The lines from `PASS  compare-live-regression` to `PASS  compare-live-restarted-pod-waits` appear.
- **A window by hand.** Pick an end two minutes ago, whole seconds since the epoch, such as `end=$(( $(date +%s) - 120 ))`. Run `scripts/verify send --live case-l1 "${end}000000000"`, then `scripts/verify compare -- --namespace demo --deployment case-l1 --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 500 --max-delta-pp 1 --live 10m --until "$(date -u -r "$end" +%Y-%m-%dT%H:%M:%SZ)" --timeout 3s` on macOS, or `date -u -d "@$end"` on Linux. The exit code is 1.

## Gotchas

- `scripts/send-spans.py --live <deployment> <end in ns> [restart]` sends fixed counts around the window that ends at that time, so give each run its own Deployment: a second send to the same one adds points to the same series.
- The spans of `--live` go to `imbhd` only, because Tempo does not count spans that started minutes ago, and the check that the stores hold the same spans leaves out the Deployments `live` and `live-restart`.
- `--until` must not be in the future, so the end of the sent window must be in the past when `compare` starts.
- ClickHouse and Tempo hold no metrics that revgate reads, so these journeys have no twin, and `--live` with another store exits 2.
