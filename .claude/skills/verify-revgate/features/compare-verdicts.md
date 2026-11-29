# Compare verdicts

`revgate compare` reads the SERVER spans of two revisions for one test run and prints `pass`, `regression`, or `inconclusive` with the tallies of both revisions and the trace IDs of failed candidate requests.

## Sub-features

- `compare-pass` exits 0 when the 5xx rate rises by no more than `--max-delta-pp`.
- `compare-tolerated-failures` exits 0 with candidate failures inside the allowance and still fills `evidence`.
- `compare-regression` exits 1 when the rise is larger than `--max-delta-pp`.
- `compare-inconclusive` exits 3 when a revision has fewer spans than `--expected-per-revision`.
- `compare-more-than-expected` judges a revision that reports more spans than `--expected-per-revision` on every span it reports.
- `compare-boundary` passes a rise that equals `--max-delta-pp` exactly.
- `compare-status-as-text` counts a status that the app recorded as a numeric string, such as `"500"`.
- `compare-hundred-requests-warn` exits 0 with both warnings when 100 requests per revision meet `--max-delta-pp 0.5`.
- `compare-ten-thousand-requests-resolve` and `compare-ten-thousand-requests-no-warning` exit 0 with `resolution_pp` 0.01 and no warning when 10000 requests per revision meet `--max-delta-pp 0.5`.
- `compare-chance-regression` exits 1 with `allowance_within_chance`: a warning does not change a regression.

## How to get to it (user POV)

- Run `revgate compare` with `--imbh-url` or with `REVGATE_IMBH_URL` set.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **All scripted verdicts.** Run `scripts/verify journeys`. The lines `PASS  compare-pass`, `PASS  compare-tolerated-failures`, `PASS  compare-regression`, and `PASS  compare-inconclusive` appear.
- **Resolution warnings.** Run `scripts/verify journeys`. The lines `PASS  compare-hundred-requests-warn`, `PASS  compare-ten-thousand-requests-no-warning`, `PASS  compare-chance-regression`, and `PASS  text-compare-warning` appear. The first has `"warnings":["allowance_below_resolution","allowance_within_chance"]` with exit code 0, and the text of `text-compare-warning` has two lines that start with `  warning  `.
- **Status as text.** Run `scripts/verify journeys`. The line `PASS  compare-status-as-text` appears. `send` with the mode `text` records every status as a string, and the candidate tally reads `"observed":100,"http_5xx":6` with exit code 1.
- **Regression by hand.** Run `scripts/verify send case-1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:10`, then `scripts/verify compare -- --namespace demo --deployment checkout --run-id case-1 --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --max-delta-pp 5 --timeout 3s`. The exit code is 1. `stdout.json` has `"status":"regression"`, `"http_5xx":10`, `"delta_pp":10.0`, and three `evidence` items with status 500.
- **Boundary.** Run `scripts/verify send case-2 aaaaaaaaaa:30:7 bbbbbbbbbb:30:10`, then the same `compare` with `--run-id case-2 --expected-per-revision 30 --max-delta-pp 10`. The exit code is 0 and `delta_pp` is `10.0`.
- **Inconclusive ends in time.** Run `scripts/verify send case-3 aaaaaaaaaa:100:0 bbbbbbbbbb:80:0`, then the same `compare` with `--run-id case-3`. The command ends within the 3 seconds of `--timeout`. The exit code is 3, `reason` is `insufficient_spans`, the candidate tally has `"observed":80`, and the object has no `delta_pp`.

## Gotchas

- The 10000 spans of each revision of `journey-many` go to the Deployment `many`, so the counts of `checkout` that other journeys read stay the same.

- `evidence` lists candidate failures for every status. An empty `evidence` means that the candidate had no 5xx span.
- `send` gives the first spans of a revision the status 500. The failed trace IDs that `send` prints are the ones that `evidence` must show.
- With `--timeout 3s` an inconclusive run takes nearly 3 seconds. `compare` polls until the timeout minus a closing reserve of a tenth of the timeout, at most 250 ms.
- A run ID that you used before still has its spans. A new span count for an old run ID adds to it.
