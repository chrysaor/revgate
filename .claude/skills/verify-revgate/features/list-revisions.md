# List revisions

`revgate revisions` prints the `pod-template-hash` values that served SERVER spans of a Deployment, oldest first, with the span count, the 5xx count, and the start times of the first and the last span of each. A caller reads `--baseline` and `--candidate` for `compare` from it instead of from `kubectl get replicasets`.

## Sub-features

- `revisions-oldest-first` lists two revisions sent a second apart in the order they started, not in the order of their names, counts 20 resent spans once, and reports the same counts and start times that `imbhd` computes with `GROUP BY`, `count(DISTINCT ...)`, `min`, and `max`.
- `revisions-every-route` without `--route` also counts the `GET /health` span of the run.
- `revisions-every-run` without `--run-id` counts the spans of every run on one route.
- `revisions-none` prints `{"schema_version":1,"status":"ok","revisions":[]}` with exit code 0 for a run with no spans.
- `revisions-other-deployment` lists nothing for a Deployment that recorded no spans.
- `revisions-failure-any-bad-row` exits 4 without `--run-id` and `--route`, because the spans of every run include the conflicting rows and the status word that other journeys send.
- `revisions-reject-injected-run-id` exits 2 with empty stdout for a run ID with a quote.
- `schema-revisions` prints the bytes of `schema/revisions.v1.json`.
- `kind-revisions` on kind lists the two revisions of a paused rollout, the one that served first first, with the hashes and the order of the ReplicaSets that have ready Pods, and with the tallies that the sender saw.
- `kind-revisions-cluster` on kind runs the same query with `--cluster` and a build with the `kubernetes` feature. Each revision keeps the fields of `kind-revisions` and gains the `replica_set` that `kubectl` reads, both revisions of the rollout have ready replicas, and `without_spans` lists the ReplicaSets of the earlier journeys.
- `tests/cluster.rs` and `tests/revisions.rs` cover the mode against a fake API server: exit code 7, `REVGATE_CLUSTER`, `--kube-context`, the timeout, and that no command connects to the cluster without the mode. They run in `scripts/check.sh`, not in `scripts/verify`.

## How to get to it (user POV)

- Run `revgate revisions --namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout'`. `--run-id` and `--route` are optional.
- Run `revgate schema revisions`.
- With a build that has the `kubernetes` feature, add `--cluster`, and optionally `--kube-context <name>`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed `launch: imbhd (...) answers at ...`.

- **Every journey.** Run `scripts/verify journeys`. The lines `PASS  revisions-oldest-first` through `PASS  schema-revisions` appear. `check.txt` in `revisions-oldest-first` and `revisions-every-route` holds one `ok` line per comparison with `imbhd`.
- **By hand.** Run `scripts/verify send by-hand bbbbbbbbbb:10:0`, wait a second, run `scripts/verify send by-hand aaaaaaaaaa:10:2`, then `scripts/verify revisions -- --namespace demo --deployment checkout --run-id by-hand --route 'GET /checkout'`. `bbbbbbbbbb` comes first with `"observed":10`, and `aaaaaaaaaa` has `"http_5xx":2`.
- **On kind.** Run `scripts/verify-kind journeys`. The lines `PASS  kind-revisions` and `PASS  kind-revisions-cluster` appear. `check.txt` in `kind-revisions-cluster` holds one `ok` line per ReplicaSet comparison. `replicasets.txt` in `kind-revisions` lists every ReplicaSet with its hash, its `deployment.kubernetes.io/revision`, and its ready Pods at the moment of the query.

## Gotchas

- The order is by the start of the first span, so it is the order of the rollout only when the older revision served the run first. `kind-revisions` sends 20 requests before the rollout starts for that reason. During a paused rollout, a run that starts after both revisions serve can list them in either order.
- `first_seen` and `last_seen` always have nine fraction digits. `imbhd` prints `start_time` with 0, 3, 6, or 9 digits, such as `2026-11-29T02:54:07.224467Z`, so compare instants and not the text.
- One bad row among the selected spans fails the whole command, as in `compare`. Narrow the spans with `--run-id` and `--route`.
