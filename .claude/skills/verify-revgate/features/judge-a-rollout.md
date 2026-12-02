# Judge a rollout on a real cluster

`revgate compare` judges two revisions of a real `apps/v1` Deployment from the spans that a real app records with the OpenTelemetry SDK. The revisions are the `pod-template-hash` labels of their ReplicaSets, and the tallies match what the client of the app saw.

## Sub-features

- `kind-pass` exits 0 for two revisions that differ only in an environment variable and answer 100 requests each without a 5xx.
- `kind-span-attributes` finds every request of a run in `imbhd` as one SERVER span with the resource and span attributes that `compare` reads, with the trace ID of the incoming `traceparent` and the `pod-template-hash` of the Pod that served it.
- `kind-regression` exits 1 with `delta_pp` 10 when the candidate answers 10 of 100 requests with 500, and `evidence` names three of those requests.
- `kind-inconclusive` exits 3 within `--timeout` when the candidate served only 80 requests, with expected 100 and observed 80.
- `kind-concurrent` counts the requests of a paused rollout per serving revision while both revisions are endpoints of one Service, and counts 20 spans that were posted a second time once.
- `kind-latency` exits 1 with `regressions` `["p95_latency"]` and `delta_pp` 0 when the candidate waits 50 ms on each request and `--max-p95-increase-pct` is 20. See [Judge the p95 latency](./judge-latency.md).
- `kind-doctor` runs `revgate doctor` on the spans of `kind-pass` with `--run-id` and `--route 'GET /checkout'`, and every check passes. See [Check the spans](./check-the-spans.md).
- `kind-revisions` lists the two revisions of the paused rollout with `revgate revisions`. See [List revisions](./list-revisions.md).
- `kind-trace` reads the first `evidence` trace of `kind-regression`. See [Read a trace](./read-a-trace.md).
- `kind-send` sends the requests of a run on the paused rollout with `revgate send` alone, and `compare` reports `regression` with the counts and the evidence of `send`. See [Send the test requests](./send-requests.md).
- `kind-example-continued` runs `examples/rollout/deployment.sh` as it is written on a change of `ROLLOUT`. It exits 0 with `pass`, and the Deployment runs the candidate on 2 of 2 Pods, not paused, with `minReadySeconds` 0 and `progressDeadlineSeconds` 600.
- `kind-example-undone` runs the script on a change that fails every request of the route. It exits 1 with `regression`, and the Deployment runs the baseline on 2 of 2 Pods.
- `kind-example-held` runs the script with `REVGATE_IMBH_URL` at a closed port. It exits 3 with `query_failed`, and the Deployment stays paused with the baseline and a ready candidate Pod.
- `kind-gate-rbac` applies `examples/rollout/gate-rbac.yaml`, and the ServiceAccount can only `get` and `update` Deployments and `list` ReplicaSets. `kind-gate-dry-run`, `kind-gate-undo`, and `kind-gate-resume` run `revgate gate` with its token on a held rollout: the dry run exits 1 and changes nothing, the undo exits 1 and the baseline runs 2 of 2 Pods, and the resume exits 0 and the candidate runs 2 of 2 Pods.
- `kind-argo-rollouts-promoted`, `kind-argo-rollouts-aborted`, and `kind-argo-rollouts-no-verdict` run `examples/rollout/argo-rollouts/analysis-template.yaml` as the analysis step of the Rollout `checkout-canary`. The AnalysisRun is `Successful` with `pass` and the canary becomes stable, or it is `Failed` with `regression` or `query_failed` and the Rollout aborts and keeps the stable revision. See [Gate a rollout](../../../../docs/rollouts.md).

## How to get to it (user POV)

- Deploy an app that records the attributes in the table of `docs/usage.md`, roll out a revision, send test requests with a run ID, read the two hashes with `revgate revisions` or `kubectl get replicasets`, and run `revgate compare`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify-kind launch` printed `launch: kind cluster revgate-kind (Kubernetes v1.37.0) serves ...`.
- `scripts/verify-kind doctor` exits 0.

- **Every kind journey.** Run `scripts/verify-kind journeys`. The lines `PASS  kind-pass`, `PASS  kind-span-attributes`, `PASS  kind-doctor`, `PASS  kind-regression`, `PASS  kind-trace`, `PASS  kind-latency`, `PASS  kind-inconclusive`, `PASS  kind-concurrent`, `PASS  kind-revisions`, `PASS  kind-revisions-cluster`, `PASS  kind-send`, `PASS  kind-compare-cluster`, `PASS  kind-compare-cluster-finished`, `PASS  kind-example-continued`, `PASS  kind-example-undone`, `PASS  kind-example-held`, `PASS  kind-gate-rbac`, `PASS  kind-gate-dry-run`, `PASS  kind-gate-undo`, `PASS  kind-gate-resume`, `PASS  kind-collector`, `PASS  kind-argo-rollouts-promoted`, `PASS  kind-argo-rollouts-aborted`, and `PASS  kind-argo-rollouts-no-verdict` appear, in that order, and the last line reads `journeys: 24, failed: 0, kubernetes: v1.37.0, ...`.
- **Both Kubernetes versions from scratch.** Run `REVGATE_KIND_K8S=1.37.0 scripts/verify-kind all; echo $?`, then the same with `1.35.8`. Each prints exit code 0, and `kind get clusters` lists no `revgate-kind` afterwards.
- **One request by hand.** Run `curl -si 'http://127.0.0.1:14330/checkout?i=3' -H 'x-revgate-run-id: by-hand'`. The response has status 200 and an `x-revgate-revision` header. After about 5 seconds, `curl -s http://127.0.0.1:14329/api/query --data "SELECT resource, attributes FROM spans WHERE json_get_str(attributes, 'revgate.run_id') = 'by-hand'"` returns one row with that revision.
- **The revision behind the hash.** Read `rollouts.txt` in the evidence directory. Each step lists the ReplicaSets with their hash, image, and the first two environment variables. Two hashes of one image differ only in `FAIL_PERCENT` or `ROLLOUT`.

## Gotchas

- `kind-concurrent` sends 200 requests through the Service, so the split between the revisions changes from run to run. The check compares the split that the sender saw with the tallies of `compare`, and needs at least one request per revision.
- `kind-concurrent` probes `/healthz` through the Service until both revisions have answered before it sends the run. On Kubernetes 1.35.8, kube-proxy routed to the new Pod only some time after the EndpointSlice listed it as ready, and all 200 requests of one run reached the old Pods.
- The rollout of `kind-concurrent` is held by `minReadySeconds: 3600` and `kubectl rollout pause`. A Deployment rejects a `minReadySeconds` that is not smaller than `progressDeadlineSeconds`, so the journey raises both and restores both afterwards.
- `launch` on an existing cluster loads a rebuilt image, but running Pods keep the old one. Run `scripts/verify-kind cleanup` first after a change to `examples/checkout`.
- Each `journeys` run uses run IDs with a timestamp, so a second run on the same cluster does not count the spans of the first.
- `journeys` on a cluster where it ran before fails `kind-collector`, because `checkout-java` already has `FAIL_PERCENT=100` and the change creates no new revision. Run `scripts/verify-kind cleanup` and `launch` first.
- Do not edit `examples/rollout/deployment.sh` while a journey runs it. `sh` reads a script as it runs, so an edit in the middle runs a mix of the two versions.
- The batch span processor of the sample app exports every 5 seconds. `compare` polls until the spans arrive, so `kind-pass` takes about 4 seconds.
