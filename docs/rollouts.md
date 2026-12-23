# Gate a rollout

`revgate compare` judges two revisions and changes nothing. `revgate gate`, in a build with the `kubernetes` feature, also resumes or undoes a paused rollout, as [Gate the rollout in progress](usage.md#gate-the-rollout-in-progress) shows, but never pauses one. This page shows the whole check, from the pause of a rollout to the verdict and the action on it, and the traps on the way. The scripts in [`examples/rollout`](../examples/rollout) do each step, and `scripts/verify-kind all` runs them as they are written on a kind cluster.

| File | What it does |
| --- | --- |
| [`examples/rollout/deployment.sh`](../examples/rollout/deployment.sh) | Holds two revisions of a Deployment behind its Service, runs `judge.sh`, and then runs `kubectl rollout resume` on a pass, `kubectl rollout undo` on a regression, and leaves the rollout paused on any other result. |
| [`examples/rollout/judge.sh`](../examples/rollout/judge.sh) | Probes the Service until both revisions answer, sends the test requests with `revgate send`, and judges them with `revgate compare`. It changes nothing in the cluster. |
| [`examples/rollout/argo-rollouts/analysis-template.yaml`](../examples/rollout/argo-rollouts/analysis-template.yaml) | An Argo Rollouts `AnalysisTemplate` that runs `judge.sh` as a Job. |
| [`examples/rollout/argo-rollouts/Dockerfile`](../examples/rollout/argo-rollouts/Dockerfile) | The image of that Job: `revgate`, `jq`, and `judge.sh`, built from this repository. |
| [`deploy/kind/argo-rollouts.yaml`](../deploy/kind/argo-rollouts.yaml) | The sample app as an Argo Rollouts `Rollout` with a canary step and the analysis step. |
| [`action.yml`](../action.yml) | A GitHub Action that installs a pinned release, runs `compare`, and sets the verdict as step outputs. |

## The sequence

1. Wait until the rollout before has finished, so that one revision serves. That revision is the baseline.
2. Hold new Pods unavailable, change the Pod template, wait until a Pod of the new revision is ready, and pause the rollout. The new revision is the candidate, and both revisions now serve behind the Service.
3. Send probes through the Service until both revisions have answered one.
4. Send the test requests with a run ID that no other run uses.
5. Give `send` and `compare` the same fresh `--probe-file` path in a private directory. The Job uses `replies.json`. Each reply needs a unique trace ID propagated to one selected SERVER span with the same revision and HTTP status. Missing spans keep polling even after both floors are reached. Mismatched, extra or missing evidence holds both actions. Use a new report directory for each run. Set `EXPECTED_PER_REVISION` before sending traffic. The same floor applies to replies and matched spans on each side.
6. Before accepting a pass, require that both revisions account for every reply and each observed count equals its own reply count. With strict mode disabled, for a provisional pass with missing spans, the script reads the same run up to three more times, one second apart, with the configured timeout per command. It sends no additional requests. A remaining mismatch holds the rollout and the script saves an unverified comparison as `unverified.json`.
7. Act on the result: resume on a pass, undo on a regression, and continue on nothing else.

For unattended promotion set `STRICT=true` (AnalysisTemplate argument `strict: "true"`). It defaults to false for compatibility. Fix the request budget, minimum counts and margin before sending. The CLI polls for complete evidence, then judges one fixed sample. The Job requires `supported` to pass and `observed_breach` for regression. An unresolved bound holds even with no errors. Never rerun the test until it passes.

The one-sided 95% bound assumes independent requests. At zero errors, 100 requests per side cannot support a 5 percentage point margin. With balanced traffic, allow at least 1,200 per side for that example and extra traffic for an uneven split. Correlated failures need separate investigation. The kind fixture uses a 20 point margin only to exercise both branches with a small sample. A Deployment stays paused on exit 3. The Argo Job provider treats any nonzero exit as failure, so inspect the report before attributing an abort to regression.


## A Deployment

```sh
NAMESPACE=demo DEPLOYMENT=checkout ROUTE='GET /checkout' \
APP_URL='http://127.0.0.1:8080/checkout?i=5' REVGATE_IMBH_URL=http://127.0.0.1:4318 \
	examples/rollout/deployment.sh set image deployment/checkout checkout=registry.example/checkout:1.2.0
```

The arguments are a `kubectl` command that changes the Pod template, run with `--namespace "$NAMESPACE"`, so `apply --filename checkout.yaml` works as well as `set image` or `set env`. `APP_URL` is a URL that reaches the Service of the Deployment, from where the script runs. `revgate` reads the trace store from its own variables, so `REVGATE_STORE=clickhouse` and `REVGATE_CLICKHOUSE_PASSWORD` reach it without a flag. `REQUESTS` (500), `EXPECTED_PER_REVISION` (100), `MAX_DELTA_PP` (5), `TIMEOUT` (`2m`), `RUN_ID`, and `REPORT_DIR` change the defaults. The script needs `kubectl`, `jq`, and `revgate` on `PATH`, and the RBAC to read ReplicaSets and to patch the Deployment. The app must answer with the `x-revgate-revision` header, as the sample app does, because the probe and the count of each revision read it.

The script prints the report of `compare` on stdout, writes every report of `revgate` to `REPORT_DIR`, and says what it does on stderr.

| Exit code | What happened | State of the Deployment |
| --- | --- | --- |
| 0 | `compare` reported `pass`. The script resumed the rollout, and it finished. | The candidate serves. |
| 1 | `compare` reported `regression`. The script undid the rollout to the baseline, and it finished. | The baseline serves. |
| 2 | A variable or the change is missing. | Not touched. |
| 3 | No verdict. | Paused with both revisions, for a person, unless the failure came before the change. |

Exit code 3 covers every other result, and stderr names it: `compare` exited 3 (`inconclusive`), 4 (`query_failed`), or another code, `send` exited 8 (`incomplete`), no Pod of the candidate became ready, the probes never reached both revisions, or a revision answered none of the requests. The script does not continue the rollout on any of them, and it does not undo it either, because no verdict says that the candidate is bad. It prints the two commands that a person runs to continue or to undo. The fields are back at their values by then, so between that resume and that undo the controller can start one more candidate Pod, which the undo then removes.

The script resumes or undoes only when the exit code of `judge.sh` and the `status` of the report of `compare` agree. An exit code alone is not enough: on macOS, `/bin/sh` is bash 3.2, and with `set -e` a command that cannot be run, such as `judge.sh` without its execute bit, gave the status 1 and not 126. Before that check, such a failure undid a rollout as if it were a regression.

### How the script holds two revisions

A rollout with `maxSurge` above 0 starts new Pods and removes old Pods as soon as the new ones are available. To stop it at a moment when both revisions serve, the script raises `minReadySeconds` to 3600 and `progressDeadlineSeconds` to 3700 before the change. A new Pod is ready but not available for an hour, so the controller starts the first new Pods and keeps the old ones. The script waits until a candidate Pod is ready and runs `kubectl rollout pause`. It sets both fields back to their values before the change on every path: before `kubectl rollout resume`, after `kubectl rollout undo`, and when it leaves the rollout paused.

To undo, the script resumes the rollout while `minReadySeconds` is still 3600, runs `kubectl rollout undo --to-revision` with the revision number of the baseline, and only then sets the fields back. The candidate cannot advance between the resume and the undo, because its Pods are not available.

### What `scripts/verify-kind` runs

The journeys run `examples/rollout/deployment.sh` with the `kubectl` and the `jq` of the host and the kubeconfig that kind writes, against the sample app with two replicas and `maxSurge: 1`, `maxUnavailable: 0`. Each run changes one environment variable of the template.

| Journey | Change | Expected |
| --- | --- | --- |
| `kind-example-continued` | `ROLLOUT=5` | Exit code 0, `pass`, the Deployment not paused and running the candidate on 2 of 2 Pods, the fields back to 0 and 600. |
| `kind-example-undone` | `FAIL_PERCENT=10 ROLLOUT=6`, which fails every `GET /checkout?i=5` | Exit code 1, `regression`, the Deployment not paused and running the baseline on 2 of 2 Pods, the candidate on none. |
| `kind-example-held` | `ROLLOUT=7`, with `REVGATE_IMBH_URL` at a closed port | Exit code 3, `query_failed`, the Deployment paused with the baseline on 2 Pods next to a ready candidate Pod. |

Each journey also checks that the baseline of the report is the revision that served before the change, and that the candidate is a ReplicaSet of the Deployment with the change in its template.

## Read the revision hashes

The script reads both hashes with `kubectl` before it sends a request, because it needs the candidate to probe for it. The Deployment carries its current revision number in the annotation `deployment.kubernetes.io/revision`. The ReplicaSet that the Deployment owns, by its `ownerReferences`, with the same annotation is the revision that serves, and its `pod-template-hash` label is the hash. The script runs this before the change for the baseline, and after the change until it finds a new hash for the candidate.

`revgate revisions` reads the same hashes from the spans of a run, and `revgate revisions --cluster` adds the ReplicaSet of each. They need spans first, so they answer after the requests, not before. `revgate compare --cluster` needs no hash at all: it judges the ReplicaSet of the revision of the Deployment against the highest lower one that still has replicas. The journeys `kind-revisions` and `kind-revisions-cluster` of `scripts/verify-kind` check that both list the hashes that `kubectl` shows.

## Traps

- **A pause before the change holds nothing.** The controller creates no new ReplicaSet for a paused Deployment, so there is no candidate to judge. Pause after a candidate Pod is ready.
- **A rollout does not wait for you.** With the default `minReadySeconds` of 0, a ready new Pod is available at once, and the controller moves on before a test can send a request. [The reproduction test](design.md#reproduction-test) records the `minReadySeconds` hold, and that a Deployment rejects a `minReadySeconds` that is not smaller than `progressDeadlineSeconds`.
- **The Service routes to a new Pod late.** kube-proxy routes to a new endpoint some time after the EndpointSlice lists it. On Kubernetes 1.35.8, 200 requests sent right after the EndpointSlice listed the new Pod as ready all reached the old Pods. `judge.sh` therefore probes with its own run ID until both revisions answer, and sends the test requests after that.
- **`kubectl rollout status` finishes before the old Pods stop serving.** kube-proxy still routes to them for a moment, and an app that exits on SIGTERM leaves those requests without an answer. The sample app has a `preStop` sleep of 5 seconds. See [what a rollout needs from the app](design.md#what-a-rollout-needs-from-the-app).
- **`kubectl rollout undo` refuses a paused Deployment.** It exits 1 with `you cannot rollback a paused deployment; resume it first`. Resume first, while the candidate cannot advance.
- **`kubectl rollout pause` and `resume` are not idempotent.** A second pause exits 1 with `is already paused`, and a resume of a running Deployment exits 1 with `is not paused`. The script refuses a Deployment that is paused already.
- **Plan for uneven traffic.** Set a positive floor before the run. At a 5% canary weight, 2,000 requests yield 100 candidate replies on average. Budget extra traffic for random variation. The Job holds below the floor even with complete traces. For Argo set `expected-per-revision` and `requests`. The defaults are examples, not a statistical guarantee.
- **One run ID per run.** `compare` judges every span of a run ID. The probes use the run ID with `-probe` appended, so they never count.
- **A hash belongs to one cluster.** The hash of one template differs between Kubernetes versions. Read it from the cluster under test.
- **A held rollout lowers the available replicas.** A Pod that has been ready for less than `minReadySeconds` does not count as available, and that includes the Pods of the baseline that started less than an hour before. On kind, with a baseline a few minutes old, the held Deployment reported 3 ready and 0 available replicas and the condition `Available=False` with the reason `MinimumReplicasUnavailable`. An alert on available replicas or on that condition can fire during a check.

## GitHub Actions

[The action](usage.md#compare-in-github-actions) does step 5 in a workflow and nothing else. It installs a pinned release, runs `compare`, and sets `status`, `exit-code`, `delta-pp`, and `report` as outputs. The workflow does the other steps, as `deployment.sh` does them around `judge.sh`: it holds the two revisions, sends the test requests, and resumes, undoes, or leaves the rollout paused by the `status` output.

- Run the step with `continue-on-error: true`, because it fails on every status but `pass`, and branch on `steps.<id>.outputs.status`, not on the outcome alone. A step that the action never reached, such as one that a missing input stopped, has an empty `status`, which must lead to no resume and no undo, as exit code 3 of `deployment.sh` does.
- Give `expected-per-revision` a fixed positive floor before sending traffic. Verify complete reply coverage separately.
- The action does not run `send`, because the requests must reach the cluster before `compare` reads their spans. Run `send` or another sender in an earlier step.
- `scripts/verify-kind action-runs` and the `action` job of CI use the action on the sample app of the kind reproduction for a pass, a regression, and an inconclusive run. They do not hold a rollout with `kubectl rollout pause`; each revision serves alone while it gets its requests.

## Argo Rollouts

An Argo Rollouts `Rollout` runs the steps that the Deployment script does by hand: a `setWeight` step starts the canary next to the stable revision, and an `analysis` step runs `judge.sh` as a Job.

```yaml
strategy:
  canary:
    maxSurge: 1
    maxUnavailable: 0
    steps:
      - setWeight: 50
      - analysis:
          templates:
            - templateName: revgate
          args:
            - name: baseline
              valueFrom:
                podTemplateHashValue: Stable
            - name: candidate
              valueFrom:
                podTemplateHashValue: Latest
```

[`deploy/kind/argo-rollouts.yaml`](../deploy/kind/argo-rollouts.yaml) has the whole Rollout with the other arguments: the namespace, the name, the route, the URL of the Service, and the URL of `imbhd`. [`analysis-template.yaml`](../examples/rollout/argo-rollouts/analysis-template.yaml) passes them to `judge.sh` as its variables.

- **The hash label is `rollouts-pod-template-hash`.** A Pod of a Rollout has no `pod-template-hash` label. The sample app reads `metadata.labels['rollouts-pod-template-hash']` through the Downward API. With the `k8s_attributes` processor of [the Collector setup](collector.md), extract that label and pass its attribute name to `--revision-attribute`. The Collector path was not run with a Rollout.
- **A Job has two outcomes.** Argo Rollouts counts a Job that succeeds as `Successful` and any other as `Failed`, so exit code 3 of `judge.sh` aborts the Rollout like a regression. With `failureLimit: 0`, one failed Job aborts it.
- **An abort is not an undo.** The aborted Rollout scales the canary to 0 and the stable revision back to all replicas, and reports `Degraded`. Its spec keeps the new template, so the next change of the template starts a new canary, and the template that failed stays in the spec until someone changes it.
- **The Job needs an image.** No image of revgate is published. [The Dockerfile](../examples/rollout/argo-rollouts/Dockerfile) builds one from this repository with `docker build --file examples/rollout/argo-rollouts/Dockerfile .`. Push it to a registry that the cluster can pull from and set its name in the template.
- **The install manifest needs a server-side apply.** `kubectl apply --filename install.yaml` of Argo Rollouts v1.10.2 fails for the CRDs `rollouts.argoproj.io` and `analysisruns.argoproj.io` with `metadata.annotations: Too long: may not be more than 262144 bytes`. `kubectl apply --server-side` installs them.

`scripts/verify-kind all` installs Argo Rollouts v1.10.2 from the release manifest with a pinned SHA-256, builds the image, and runs three journeys on the Rollout `checkout-canary` with two replicas.

| Journey | Change | Expected |
| --- | --- | --- |
| `kind-argo-rollouts-promoted` | A new `ROLLOUT` value | The AnalysisRun is `Successful`, the Job printed `pass`, and the canary became stable on 2 Pods. |
| `kind-argo-rollouts-aborted` | `FAIL_PERCENT=10` and a new `ROLLOUT` value | The AnalysisRun is `Failed`, the Job printed `regression`, and the Rollout aborted and kept the stable revision on 2 Pods. |
| `kind-argo-rollouts-no-verdict` | A new `ROLLOUT` value, with the `imbh-url` argument at a closed port of the Job Pod | The AnalysisRun is `Failed`, the Job printed `query_failed`, and the Rollout aborted and kept the stable revision on 2 Pods. |

Not run: a canary with traffic routing through a service mesh or an ingress, where `setWeight` moves traffic and not Pods; the blue-green strategy; `inconclusiveLimit`, which no Job of these journeys reached, because each ended `Successful` or `Failed`; a Rollout that more than one canary step judges; and an image pulled from a registry.

## Argo CD

Argo CD was not installed or run for this page. Nothing in this section is confirmed by a test of this repository. The facts about Argo CD come from its documentation.

- **The Deployment script works against a sync.** Argo CD compares the live Deployment with Git. The script changes `minReadySeconds`, `progressDeadlineSeconds`, and `spec.paused` while it holds, and `kubectl rollout undo` writes the template of the baseline into the live object. With self-heal on, Argo CD syncs the object back to Git and undoes what the script did. With automated sync on, the template that failed comes back from Git after an undo. Use the script with Argo CD only for an Application without automated sync, and revert the change in Git after an undo.
- **A Rollout fits.** Argo CD applies the Rollout from Git, and Argo Rollouts runs the canary step and the analysis Job inside the cluster, so the check needs nothing from Argo CD. Argo CD shows the health of a Rollout. After an abort the Rollout stays `Degraded` with the template of Git, until a commit changes it.
- **A `PostSync` hook comes too late for this check.** Argo CD runs it after the resources are synced and healthy, which for a Deployment means that the rollout has finished and only the candidate serves. It is the place for a smoke test of the candidate alone, not for a comparison of two revisions.

## Confirm a rollout with an authenticated result

Run `scripts/verify-results` with Docker, kind, kubectl, Python 3.10+, curl and shasum. It creates and removes an isolated Kubernetes 1.36.4 cluster, installs pinned controllers and checks stable revision and HTTP responses through Services. The [fixture](../scripts/check-controller-results.py) supplies synthetic decisions. The existing Job still has two outcomes.

| Evidence | [Argo Rollouts 1.10.2](../examples/rollout/results/analysis-template.yaml) | [Flagger 1.45.0](../examples/rollout/results/flagger.yaml) |
| --- | --- | --- |
| Verified pass | Successful, new stable revision | Both confirmations succeed, primary updated |
| Regression | Failed, abort | Confirmation withheld |
| Insufficient evidence or query failure | Inconclusive, paused | Confirmation withheld |
| Timeout | One retry after a two-second deadline. Two errors abort | Non-success leaves approval pending |

Argo uses a canary analysis step or a blue-green pre-promotion analysis. Supply the stable and latest Pod template hashes, workload, namespace, fresh attempt ID and policy digest. See [Argo analysis](https://argo-rollouts.readthedocs.io/en/stable/features/analysis/). A [Flagger confirmation](https://docs.flagger.app/usage/webhooks) cannot request rollback. The Kubernetes provider checks twice, at iterations 1 and 2 for this one-iteration example. The [loopback sidecar](../examples/rollout/results/loopback.py) reads only the fixed checkout Canary with the controller service account. It forwards the iteration and bearer credential to a fixed destination. Both confirmations require identical unexpired evidence, in order, once each.

### Trust boundary

The [reader](../examples/rollout/results/server.py) has no Kubernetes credentials or query interface. A trusted publisher must verify revgate exit status, schema, evidence completeness, revisions and required policy outcomes before atomically replacing `/result/claim.json`. Issue a pass only for a verified pass. Bind all fields independently to the current rollout. Never derive authorization from a webhook. The harness captures the checksum of a blocked test request solely to simulate the publisher. Replace the static example attempt and policy for each rollout.

```json
{"controller":"flagger","namespace":"default","name":"checkout","checksum":"568f58c79c","metadata":{"attempt":"smoke-1","baseline":"blue","candidate":"green","policy":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"expires":1700000000,"status":"inconclusive"}
```

Expiry is exclusive Unix time in seconds. Argo uses the candidate hash for checksum. Flagger uses the controller checksum. Other publisher statuses are `pass`, `regression` and `query_failed`. Unknown statuses hold. A lost acknowledgement can consume a receipt. Re-evaluate under a new attempt if that happens.

This local demonstration shares a test secret and uses HTTP and ephemeral receipts. Before any deployment, isolate callers, use authenticated TLS, separate controller secrets, protect rollout edits and mount claims read-only. Use a durable shared receipt store with atomic exclusive creation and retain receipts beyond the replay horizon. Restrict the sidecar to its controller Pod. Never deploy the fixture server or expose it to untrusted networks.
