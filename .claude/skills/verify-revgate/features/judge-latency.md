# Judge the p95 latency

`revgate compare --max-p95-increase-pct <pct>` also judges the p95 latency of each route over its spans without a 5xx, by nearest rank. The candidate p95 may be at most `pct` percent above the baseline p95, and an increase equal to the limit passes. The report adds `max_p95_increase_pct`, `latency`, and `regressions`.

## Sub-features

- `compare-p95-at-the-limit` exits 0 when the candidate p95 is exactly 20% above the baseline p95, 114 ms against 95 ms.
- `compare-p95-above-the-limit` and `compare-p95-names-the-latency-check` exit 1 when every candidate duration is 1 ns per step longer, with a candidate p95 of 114000095 ns and `"regressions":["p95_latency"]`.
- `compare-p95-without-the-5xx-spans` reads a candidate p95 of 96 ms when its ten shortest spans are 5xx, the p95 of the other 90.
- `compare-p95-without-a-limit-judges-only-the-rate` exits 0 on the slow candidate without the flag, with no field about latency.

## How to get to it (user POV)

- Run `revgate compare` with `--max-p95-increase-pct`, on `imbhd` or with `--store clickhouse`.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **All scripted cases.** Run `scripts/verify journeys`. The lines `PASS  compare-p95-at-the-limit`, `PASS  compare-p95-above-the-limit`, `PASS  compare-p95-names-the-latency-check`, `PASS  compare-p95-without-the-5xx-spans`, `PASS  compare-p95-without-a-limit-judges-only-the-rate`, and each of them with the `clickhouse-` prefix appear.
- **A slow candidate by hand.** Run `scripts/verify send --deployment latency case-l1 aaaaaaaaaa:100:0:ramp-1000000 bbbbbbbbbb:100:0:ramp-1300000`, then `scripts/verify compare -- --namespace demo --deployment latency --run-id case-l1 --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --max-delta-pp 5 --max-p95-increase-pct 20 --timeout 3s`. The exit code is 1, and `stdout.json` has `"candidate_p95_ns":123500000` and `"regressions":["p95_latency"]`.

## Gotchas

- The mode `ramp-<ns>` of `scripts/send-spans.py` gives span `i` a duration of `(i + 1) * ns`. Every other mode sends spans of 1 ms.
- The latency journeys use the Deployment `latency`, so the counts of `checkout` that other journeys read stay the same.
- The text of `--output text` shows both p95s and the limit; `src/report/text.rs` tests hold its lines.
