# Which spans count

`revgate compare` counts a request once, and only when a SERVER span of the given run, route, namespace, and Deployment recorded it for one of the two revisions.

## Sub-features

- `spans-resent` counts a span that the exporter sent twice as one request.
- `spans-other-run` ignores spans of another run ID.
- `spans-other-route` ignores spans with another span name.
- `spans-client` ignores CLIENT spans.
- `spans-quoted-route` keeps a single quote in `--route` inside the SQL text.
- `spans-backslash-route` keeps a backslash at the end of `--route` inside the SQL text.

## How to get to it (user POV)

- Run `revgate compare`. The flags `--run-id`, `--route`, `--namespace`, `--deployment`, `--baseline`, and `--candidate` select the spans.

## Driving it with scripts/verify

Preconditions:

- The baseline preconditions in the README hold.

- **Noise and resent spans.** Run `scripts/verify send case-4 aaaaaaaaaa:100:0 bbbbbbbbbb:100:0`, then `scripts/verify compare -- --namespace demo --deployment checkout --run-id case-4 --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --timeout 3s`. Both tallies read `"observed":100,"http_5xx":0`. `send` stored 20 resent spans and three spans with status 500 per revision, so a tally of 120 or a nonzero `http_5xx` is a failure.
- **What the server holds.** Run `curl -s http://127.0.0.1:14319/api/query --data "SELECT kind, name, count(*) AS n FROM spans GROUP BY kind, name"`. The answer shows more than 100 rows per revision, which proves that the CLI and not `imbhd` removed the repeats.
- **Other run.** Run `scripts/verify journeys`. The line `PASS  spans-other-run` appears.
- **Quote in the route.** Run `scripts/verify journeys`. The line `PASS  spans-quoted-route` appears. The exit code of that journey is 3 with `"observed":0`. Exit code 4 would mean that the quote broke the SQL.
- **Backslash in the route.** Run `scripts/verify journeys`. The line `PASS  spans-backslash-route` appears with exit code 3 and `"observed":0`. Exit code 4 would mean that `imbhd` read the backslash as an escape and the literal did not end.

## Gotchas

- `imbhd` stores a resent span as a second row. A count taken in SQL without the span ID counts it twice.
- `json_get_str` returns null for a number. A filter on a numeric attribute needs `json_get_num`.
- The spans of `send` all use the name `GET /checkout`, namespace `demo`, and Deployment `checkout`. A `compare` with other values observes 0 spans.
