# Compare several routes

`revgate compare` with `--route` given two or more times reads the spans of every route with one query, judges each route alone, and prints the worst status of the routes with a `routes` array. With one `--route` the report is the one of [Compare verdicts](./compare-verdicts.md).

## Sub-features

- `compare-routes-one-regressed` and `compare-routes-names-the-regressed-route` exit 1 when one route of two regressed, and the object of that route has `"status":"regression"`.
- `compare-routes-short` exits 3 when one route has no spans and the other passes.
- `compare-routes-regression-over-inconclusive` exits 1 when one route regressed and the other has no spans.
- `compare-routes-quoted` exits 0 for a route with a quote and backslashes next to a plain route.
- `compare-routes-one-route-alone` exits 1 with the report of one route, without `routes`.
- `text-compare-routes` shows three routes worst first, and `scripts/check-text.py` checks the block of each route as the text of one.

## How to get to it (user POV)

- Run `revgate compare` with `--route` given two to 32 times, on `imbhd` or with `--store clickhouse`.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **All scripted cases.** Run `scripts/verify journeys`. The lines `PASS  compare-routes-one-regressed`, `PASS  compare-routes-names-the-regressed-route`, `PASS  compare-routes-short`, `PASS  compare-routes-regression-over-inconclusive`, `PASS  compare-routes-quoted`, `PASS  compare-routes-one-route-alone`, `PASS  text-compare-routes`, and each of them with the `clickhouse-` prefix appear.
- **One regressed route by hand.** Run `scripts/verify send --deployment routes case-r1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:0` and `scripts/verify send --deployment routes --route 'POST /cart' case-r1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:10`, then `scripts/verify compare -- --namespace demo --deployment routes --run-id case-r1 --route 'GET /checkout' --route 'POST /cart' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --max-delta-pp 5 --timeout 3s`. The exit code is 1. `stdout.json` has `"status":"regression"` at the top, and in `routes` the object of `GET /checkout` has `"status":"pass"` and the object of `POST /cart` has `"status":"regression"` and `"http_5xx":10`.

## Gotchas

- `send` puts the spans of a `--route` other than `GET /checkout` under span IDs of their own, so two sends of one run with two routes do not conflict.
- The routes journeys use the Deployment `routes`, so the counts of `checkout` that other journeys read stay the same.
- A route given twice, or 33 routes, is an argument error with exit code 2 and no query.
