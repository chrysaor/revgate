# Check the spans

`revgate doctor` reads the latest SERVER spans of a Deployment and checks that each records what `compare` needs: a valid `pod-template-hash`, a run ID when `--run-id` is given, a status code from 100 to 599, and a name of the form `{method} {route}`. Each check says `ok` or `failed`, how many spans break it, and up to three of their trace IDs. A user runs it after `compare` reports `inconclusive` and the test has sent every request.

## Sub-features

- `doctor-every-check-ok` passes every check with exit code 0 on 100 spans of each of two revisions, with `--run-id`. The span of the run on `GET /health` of each revision counts too.
- `doctor-route` with `--route 'GET /checkout'` reads only the 200 spans of that route.
- `doctor-every-run` without `--run-id` also reads the span of another run of each revision and lists no `run_id` check.
- `doctor-no-hash` fails only `revision_hash`, for the 50 spans of the revision sent without a `pod-template-hash` and its span on `GET /health`.
- `doctor-no-run-id` fails only `run_id`, for the one span sent without a run ID. `doctor-no-run-id-unnamed` passes the same spans without `--run-id`.
- `doctor-no-status` fails only `status_code`, for a missing status, the word `"five hundred"`, and the string `"NaN"`.
- `doctor-no-route` fails only `span_name`, for the one span named `GET`.
- `doctor-no-spans` prints `{"schema_version":1,"status":"checks_failed","truncated":false,"checks":[{"name":"spans_found","result":"failed","spans":0}]}` with exit code 1 for a Deployment without spans. `doctor-other-run` prints the same for a run without spans.
- `doctor-truncated` reads 10000 of 10100 spans and sets `truncated`.
- `doctor-reject-injected-run-id` exits 2 with empty stdout for a run ID with a quote.
- `schema-doctor` prints the bytes of `schema/doctor.v1.json`.
- `kind-doctor` on kind passes every check on the spans that the sample app recorded for one run.

## How to get to it (user POV)

- Run `revgate doctor --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout'`. `--run-id` and `--route` are optional.
- Run `revgate schema doctor`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed `launch: imbhd (...) answers at ...`.

- **Every journey.** Run `scripts/verify journeys`. The lines `PASS  doctor-every-check-ok` through `PASS  schema-doctor` appear. `check.txt` in each journey holds one `ok` line per check and one per named trace ID that `imbhd` confirms breaks the rule.
- **By hand.** Run `scripts/verify send --deployment by-hand by-hand aaaaaaaaaa:10:0:no-status`, then `target/debug/revgate doctor --imbh-url http://127.0.0.1:14319 --namespace demo --deployment by-hand --run-id by-hand`. `status_code` reads `"failing":1`, and the command exits 1.
- **On kind.** Run `scripts/verify-kind journeys`. The line `PASS  kind-doctor` appears.

## Gotchas

- `scripts/verify doctor` checks the environment of the helper and does not run `revgate doctor`. Run the binary with `--imbh-url` by hand.
- On kind, run `doctor` with `--route 'GET /checkout'` as well as `--run-id`, as `kind-doctor` does. The readiness probe requests `/healthz` without `x-revgate-run-id`, so the app records those SERVER spans without a run ID, and `run_id` would count them.
- `send` resends the first 20 spans of each item and adds one span on `GET /health` and one of another run for each item. Count them in an expected total.
- The `doctor` journeys use their own Deployments, such as `doctor-no-hash`, so the noise and the conflicting rows of other journeys do not reach them.
