---
name: verify-revgate
description: "Prove behavior of the revgate CLI by running the built binary against a real imbhd and a real ClickHouse behind the OpenTelemetry Collector, either in containers that holds spans a script sends or in a kind cluster where a real app on a real Deployment sends them. Use after changing the SQL, row parsing, verdict rules, arguments, the JSON output, the sample app, or the kind manifests, and before claiming that a change works."
---

# Verify revgate

`revgate` is a command-line tool. Its user is an agent or a CI job that runs `revgate send`, `revgate revisions`, `revgate compare`, `revgate doctor`, and `revgate trace` and reads one JSON object and an exit code. A person at a terminal gets the same report as text. This skill runs the built binary against a real `imbhd` and a real ClickHouse and keeps what it printed. Unit tests and the fakes in `tests/` do not prove that the SQL runs on IMBH or ClickHouse. A journey against the real server does.

There are two paths, each behind one helper:

```sh
scripts/verify <command>
scripts/verify-kind <command>
```

`scripts/verify` starts `imbhd` in a container and sends spans that a script encodes. It is fast and covers every argument and noise case. `scripts/verify-kind` creates a kind cluster, deploys `imbhd` and the sample app `examples/checkout` as Deployments, rolls out revisions that differ only in an environment variable, and sends HTTP requests to the app. Use it when a claim touches the Downward API, the OpenTelemetry SDK, the Pod template hash, or a rolling update.

## Launch

```sh
scripts/verify launch
```

Launch builds `target/debug/revgate` and starts `ghcr.io/moriyoshi/imbh:0.9.0` as the container `revgate-verify`, published at `http://127.0.0.1:14319`. Ready means that `imbhd` answered a query on the `spans` table, and the command prints `launch: imbhd (...) answers at ...`. The container starts with no spans. A second `launch` reuses the running container.

Launch also creates a CA and a server certificate for `localhost` with `openssl` in `.verify/revgate-verify-tls/`, and starts `nginx:1.31.10-alpine-slim` as the container `revgate-verify-tls`, which terminates TLS at `https://localhost:14320` and passes requests to `imbhd`. Both containers join the Docker network `revgate-verify-net`. Ready means that `curl --cacert` reached `/health` through the proxy, and the command prints `launch: nginx:... terminates TLS at ...`. The TLS port is the `imbhd` port plus one unless `REVGATE_VERIFY_TLS_PORT` sets it.

Launch also starts `clickhouse/clickhouse-server:26.10.12.13-alpine` as `revgate-verify-ch`, published at `http://127.0.0.1:14322`, and `otel/opentelemetry-collector-contrib:0.165.0` as `revgate-verify-otel`, which takes OTLP/HTTP at `http://127.0.0.1:14323` and exports to ClickHouse with the `clickhouse` exporter, `create_schema: true`, database `otel`, and table `otel_traces`. Ready means that the exporter created the table. Launch then creates the read-only user `revgate_reader` with `SELECT` on that table and a random password in `.verify/revgate-verify-ch/reader-password`, and prints `launch: ClickHouse (...) answers at ...` and `launch: the Collector (...) exports to it from ...`. The proxy also terminates TLS in front of ClickHouse at `https://localhost:14324`. The ports are the `imbhd` port plus three, four, and five unless `REVGATE_VERIFY_CLICKHOUSE_PORT`, `REVGATE_VERIFY_COLLECTOR_PORT`, and `REVGATE_VERIFY_CLICKHOUSE_TLS_PORT` set them. Launch starts `grafana/tempo:3.1.1` as `revgate-verify-tempo` first, at `http://127.0.0.1:14325`, the `imbhd` port plus six unless `REVGATE_VERIFY_TEMPO_PORT` sets it, with the limit of live traces raised, and the Collector exports every span to it as well. It prints `launch: Tempo (...) answers at ...`.

Requirements: `cargo`, a running Docker daemon, `curl`, `openssl`, and `python3`.

Two instances can run side by side. Give each its own name and port:

```sh
REVGATE_VERIFY_NAME=revgate-verify-2 REVGATE_VERIFY_PORT=14321 scripts/verify launch
```

Pass the same variables to every later command. `IMBH_IMAGE` selects another `imbhd` version, `REVGATE_VERIFY_CLICKHOUSE_IMAGE` and `REVGATE_VERIFY_COLLECTOR_IMAGE` other ClickHouse and Collector versions, and `REVGATE_VERIFY_TEMPO_IMAGE` another Tempo version.

### On kind

```sh
scripts/verify-kind launch
```

Launch builds `target/debug/revgate` and the image `revgate-checkout:0.1.0`, creates the kind cluster `revgate-kind` from the pinned node image of `REVGATE_KIND_K8S` (`1.37.0`, the default, or `1.35.8`), loads the image, and applies `deploy/kind/demo.yaml`. It confirms both Deployments with `kubectl rollout status`. Ready means that `imbhd` answers a query at `http://127.0.0.1:14329` and checkout answers `/healthz` at `http://127.0.0.1:14330`, and the command prints `launch: kind cluster revgate-kind (Kubernetes v1.37.0) serves ...`. The two ports reach NodePort Services through kind `extraPortMappings`, so no port-forward runs in the background. A second `launch` reuses the cluster.

Launch also builds the image `revgate-judge:local` from `examples/rollout/argo-rollouts/Dockerfile`, installs Argo Rollouts v1.10.2 from its release manifest after it checks the SHA-256, and applies `examples/rollout/argo-rollouts/analysis-template.yaml` and `deploy/kind/argo-rollouts.yaml`.

Requirements: `cargo`, a running Docker daemon, kind v0.33.0, `curl`, `python3`, `kubectl`, and `jq`. The helper runs its own checks with the `kubectl` inside the node container through `docker exec`, so that client always matches the server. The journeys `kind-example-*` run `examples/rollout/deployment.sh` with the host `kubectl` and `jq`, as a user would, against the kubeconfig that kind writes to a temporary file instead of `~/.kube/config`.

Two clusters can run side by side:

```sh
REVGATE_KIND_NAME=revgate-kind-2 REVGATE_KIND_IMBH_PORT=14339 REVGATE_KIND_APP_PORT=14340 REVGATE_KIND_K8S=1.35.8 scripts/verify-kind launch
```

## Doctor

```sh
scripts/verify doctor
```

Doctor is read-only. It checks that Docker answers, that both containers carry the label that `launch` sets, that `imbhd` is healthy and answers a query, that `imbhd` and ClickHouse answer through the TLS proxy, that the ClickHouse and Collector containers carry the label, that ClickHouse answers a query, and that the binary is built. It exits 0 only when every line reads `ok`. Run it first whenever a result looks wrong. A `FAIL` on the label line means that another process owns the container name. Do not drive that container.

`scripts/verify-kind doctor` checks Docker, kind v0.33.0, that the cluster exists and its node carries the label `revgate.verify=kind` that `launch` sets, that the node runs the requested Kubernetes version, that `imbhd` and checkout answer through the mapped ports, and that the binary is built. The checkout line names the revision that answered.

## Drive

Send spans for one test run. Each item is `<revision>:<span count>:<5xx count>`:

```sh
scripts/verify send smoke-1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:10
```

`send` writes SERVER spans named `GET /checkout` for namespace `demo` and Deployment `checkout`. It also sends a CLIENT span, a span on another route, and a span of another run, all with status 500, and it sends the first 20 spans a second time. A correct `compare` ignores all of them. An item may end in a mode. `:text` records every status as a string such as `"500"`. `:not-a-number` records the first status as the word `"five hundred"`. `:nan-status` records the first status as the string `"NaN"`. `:no-status` leaves out the first status, `:no-run-id` the run ID of the first span, and `:no-route` names the first span `GET`. `:no-hash` leaves out the `pod-template-hash` of every span of the item. `send --deployment <name> <run-id> ...` writes the spans for another Deployment, so the `doctor` journeys do not mix with the others. `:conflict`, as in `bbbbbbbbbb:100:0:conflict`, resends the first span of that revision with the other of the statuses 200 and 500, so `imbhd` holds two rows of one span that differ. Span IDs depend only on the run ID, the revision, and the index, so sending the same run again adds no new spans to the count. `send` posts every span to `imbhd` and to the Collector, which writes it to ClickHouse a few seconds later.

Run `compare` the way a user does. The helper adds `--imbh-url`:

```sh
scripts/verify compare -- --namespace demo --deployment checkout \
	--run-id smoke-1 --route 'GET /checkout' \
	--baseline aaaaaaaaaa --candidate bbbbbbbbbb \
	--expected-per-revision 100 --max-delta-pp 5 --timeout 3s
```

The helper prints the JSON object and exits with the exit code of `revgate`. `scripts/verify revisions --` runs `revgate revisions` the same way:

```sh
scripts/verify revisions -- --namespace demo --deployment checkout \
	--run-id smoke-1 --route 'GET /checkout'
```

Run every scripted journey:

```sh
scripts/verify journeys
```

It prints `PASS` or `FAIL` per journey and ends with `journeys: <n>, failed: 0, image: ...` with the three images. Each journey of `compare`, `revisions`, `doctor`, and `trace` runs on both stores, and its twins `clickhouse-<journey>` and `tempo-<journey>` pass when ClickHouse and Tempo give the same exit code and stdout as `imbhd`. Each `text-` journey runs one command with `--output json` and `--output text` and checks the text against the JSON, and each `terminal-` journey runs one on a pseudo-terminal. The journeys are the features in `features/`. `scripts/verify all` runs `launch`, `journeys`, and `cleanup` in one step, and CI runs it on every pull request.

### On kind

```sh
scripts/verify-kind journeys
```

The kind journeys drive the cluster the way a release does. Each step sets `FAIL_PERCENT`, `ROLLOUT`, and `DELAY_MS` on the checkout Deployment with `kubectl set env`, waits for `kubectl rollout status` and for the Pods of every other revision to be deleted, and reads the new revision from the `pod-template-hash` label of the ReplicaSet. `scripts/kind-traffic.py send` then sends `GET /checkout?i=<n>` with the run ID and a `traceparent`, and logs the real status, the `x-revgate-revision` response header, and the trace ID of every request. After `compare`, `scripts/kind-traffic.py check` compares the tallies, the status, the exit code, `delta_pp`, and every `evidence` trace ID with that log. `kind-latency` rolls a candidate with `DELAY_MS=50` and checks that `compare --max-p95-increase-pct 20` reports `regressions` `["p95_latency"]` with a candidate p95 of at least 50 ms. `kind-send` sends a run with `revgate send` alone, and `scripts/kind-traffic.py sent` compares its output with the spans that `imbhd` stores and with the report of `compare`. `kind-trace` runs `trace` on an `evidence` trace ID, and `scripts/kind-traffic.py trace` compares the report with the rows that `imbhd` stores and with the exception message that the sample app records for the logged request. `kind-collector` rolls `checkout-java`, the Spring Boot app of `examples/spring-boot` that runs only the Java agent, sends 100 requests to each revision with `revgate send`, and checks `compare`, `doctor`, and `revisions` against the ReplicaSets that `kubectl` lists. Its spans reach `imbhd` through the Collector of `deploy/kind/collector.yaml`, which adds the namespace, the Deployment, the `pod-template-hash`, and the run ID. A difference is a `FAIL`.

It ends with `journeys: 11, failed: 0, kubernetes: v1.37.0, node image: ...`. `scripts/verify-kind all` runs `launch`, `journeys`, and `cleanup`, and exits with the first failure. CI runs it for Kubernetes 1.37.0 and 1.35.8.

## Evidence

Each `compare` and each `journeys` run writes to `.verify/<UTC timestamp>-<command>/` in the repository root. Git ignores the directory.

| File | Content |
| --- | --- |
| `command.txt` | the `revgate` command line |
| `stdout.json` | the JSON object, or nothing for an argument error |
| `stderr.txt` | the progress log and error text |
| `exit-code.txt` | the exit code |
| `summary.txt` | one line per journey and the totals (`journeys` only) |

A `journeys` run has one directory per journey with the first four files, and `clickhouse/` and `tempo/` directories with the same four files from the runs against ClickHouse and Tempo.

A `scripts/verify-kind journeys` run writes to `.verify/<UTC timestamp>-kind-journeys/`. It holds `summary.txt`, `cluster.txt` with the node and its image, and `rollouts.txt` with the output of every `rollout status` and the ReplicaSets and Pods after each step. Each journey directory adds these files to the four above:

| File | Content |
| --- | --- |
| `baseline.jsonl`, `candidate.jsonl`, `requests.jsonl` | one line per request: index, status, serving revision, trace ID |
| `sender.txt` | the requests and 5xx responses per revision as the sender saw them |
| `elapsed-ms.txt` | the wall time of `compare` |
| `check.txt` | one `ok` or `FAIL` line per comparison with the sender |
| `stored.txt` | the span counts in `imbhd` before and after the resend (`kind-concurrent`), or of the run (`kind-revisions`) |
| `replicasets.txt` | the hash, the `deployment.kubernetes.io/revision`, and the ready Pods of every ReplicaSet (`kind-revisions` only) |
| `deployment.json`, `replicasets-before.json`, `replicasets-after.json` | the Deployment, and the ReplicaSets before and after `revisions --cluster`, as `kubectl` reads them (`kind-revisions-cluster` only) |
| `before.jsonl`, `during.jsonl` | the requests of `kind-revisions` before the rollout and during the pause |

Proof standards:

- Quote `summary.txt` or `stdout.json` and the evidence path. Do not paraphrase a result that you did not run.
- A claim about a verdict needs the status, both tallies, and the exit code. The status alone is not proof.
- A claim about the SQL or about row parsing needs a run against the real `imbhd`, and against the real ClickHouse when it touches that store. A passing `cargo test` proves the output contract only.
- A claim about which spans count needs a tally that excludes the noise that `send` adds.
- Drive the built binary. Do not call library functions to prove what the CLI does.
- The spans of `scripts/verify` come from `scripts/send-spans.py`, not from an app in a cluster. Those journeys prove nothing about the Downward API, the OpenTelemetry SDK, or a rolling update. A claim about those needs `scripts/verify-kind`.
- The kind journeys prove what the sample app and one kind node show: the Downward API value, the OpenTelemetry Rust SDK 0.33 exporter, a RollingUpdate, and kube-proxy. They do not prove another SDK, a collector between the app and `imbhd`, sampling, or a cluster with more nodes. The resent span of `kind-concurrent` is posted by `scripts/kind-traffic.py resend`, because the SDK does not resend on request.
- Quote the Kubernetes version from `summary.txt` with every kind result.

## Cleanup

```sh
scripts/verify cleanup
```

Cleanup removes the four containers and the network that `launch` started. It refuses to remove a container or a network without the launch label. It keeps `.verify/`. The image stays cached. Remove the images with `docker image rm` if you need the space.

`scripts/verify-kind cleanup` deletes the kind cluster only when its node carries the label `revgate.verify=kind`, and it leaves any other cluster alone. Confirm with `kind get clusters`. The images `revgate-checkout:0.1.0` and `kindest/node` stay cached.

## Helpers

- `scripts/verify` is the entry point of the container path. With no argument it prints its usage.
- `scripts/send-spans.py <url> <run-id> <rev:count:5xx>...` encodes the OTLP protobuf request by hand and posts it to `/v1/traces`. `scripts/verify send` calls it.
- `scripts/verify-kind` is the entry point of the kind path. With no argument it prints its usage.
- `scripts/kind-traffic.py` sends requests to the sample app (`send`), waits for spans in `imbhd` (`wait`), posts stored spans again with their IDs (`resend`, which reuses the encoder of `send-spans.py`), times a command (`timed`), and compares a report or the stored spans with the sender log (`check`, `attributes`). `cluster-revisions` compares a `revisions --cluster` report with the report of the same run without `--cluster` and with the ReplicaSets that `kubectl` read. `revisions` compares a `revisions` report with the counts and start times that `imbhd` computes itself, and optionally with a sender log and a ReplicaSet list. `doctor` compares a `doctor` report with the expected checks and attributes and asks `imbhd` whether each named trace holds a span that breaks the rule for the attribute that the check names. `app` is the stand-in app of the `send` journeys of `scripts/verify`, `sent` compares the output of `send` with the stored spans and with a `compare` report, and `expected` prints the smallest `answered` of the given revisions. `scripts/verify` uses it too.
- `scripts/check.sh` runs formatting, the comment check, clippy, and the tests. It needs no Docker.

## Rules that bound verification

- The IMBH documentation is not the source of truth. It does not list `json_get_num`, and `imbhd` 0.9.0 has it. Ask the server with `curl http://127.0.0.1:14319/api/query --data "<SQL>"`.
- The ClickHouse documentation is not the source of truth either. Ask the server with `curl` and the writer headers in `.verify/revgate-verify-ch/`.
- When a run confirms or refutes a fact about IMBH, ClickHouse, or Tempo, update the list in `docs/design.md` in the same change.
- The feature map in `features/` lists what a user can do. A proof that drives one convenient journey is incomplete when the map lists other entry points for the behavior that you changed.
