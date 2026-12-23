# Changelog

This file lists the notable changes in each release. The format follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the version numbers follow [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Changed

- The post-release GitHub Action defaults to 0.11.2 and retains earlier pins.

## 0.11.2 - 2026-12-23

Update the [rollout scripts](examples/rollout) and rebuild the judge image from this tag to pick up the safety checks. Upgrading only the CLI leaves copied scripts unchanged.

### Added

- Enable fixed-look confidence checks in rollout Jobs with `STRICT=true` or the Argo template argument `strict`.

### Fixed

- Require a fixed per-revision floor in the rollout examples. The new defaults request 500 probes and require 100 replies and matching spans per revision.

### Changed

- The post-release GitHub Action defaults to 0.11.1 and retains earlier pins.

## 0.11.1 - 2026-12-23

### Fixed

- Reject overflowing metric totals for either revision in tagged and live comparisons before judging a rollout. An invalid total now returns `query_failed` (exit 4) instead of wrapping to a possible pass in optimized builds.

### Changed

- Group borrowed spans by route to avoid scanning the full input for every route. Preserve route order, latency samples and failure evidence.

- The post-release GitHub Action defaults to 0.11.0 and retains earlier pins.

## 0.11.0 - 2026-12-23

### Added

- Replay late incidents, ingestion delays and incomplete collection in the fixed-window example. This release includes the work planned for 0.10.0.

### Fixed

- Confirm the paused Deployment and both ReplicaSets before updating. Never retry a lost update response automatically.

- Match every gate and rollout Job probe to its trace, revision and HTTP status. Hold both actions when coverage is incomplete. Standalone send and compare can share a new `--probe-file`.

- Withhold late verdicts after response decoding and evaluation. Check the remaining write budget again immediately before updating a Deployment.

- Reject partial trace-store responses, mismatched ClickHouse row counts, reported ClickHouse exceptions and unconfirmed Tempo search results before judging the sample.

- The compare and policy Actions now withhold approval when a zero exit code accompanies a missing, incompatible or incomplete verdict.

### Changed

- The GitHub Action defaults to revgate 0.9.0 and retains earlier release checksums.

## 0.9.0 - 2026-12-22

### Added

- [Replay fixed SLO windows](docs/rollout-metrics.md#replay-fixed-slo-windows) with optional per-route burn and traffic rules.

- [Confirm rollouts](docs/rollouts.md#confirm-a-rollout-with-an-authenticated-result) with optional Argo and Flagger examples that preserve holds.

- Preflight [bounded Collector and Istio exports](examples/collector.md) with a standalone Rust example.

- Select a [Prometheus read profile](docs/usage.md#prometheus-read-profiles-v1) for Thanos, VictoriaMetrics cluster or tenant-bound Mimir.

- [Validate and evaluate a versioned rollout policy offline](docs/usage.md#validate-a-rollout-policy-offline) with optional JSON and YAML support, route overrides, fingerprints and matching CLI, Action and MCP results.

### Changed

- [Check release integrity](docs/compatibility.md) with cross-version replay, a draft release, locked dependency inventory and archive attestations.

- The GitHub Action installs revgate 0.8.0 by default and keeps the checksums for earlier releases.

## 0.8.0 - 2026-12-21

### Added

- Compare [finite pipeline runs](docs/usage.md#evaluate-a-finite-pipeline-run) from stdin, files or mounted logs and reuse a complete baseline snapshot.
- Evaluate [optional p95 and p99 checks](examples/pipeline/README.md#select-latency-checks) from integer nanosecond durations in the Rust pipeline example. Each revision keeps its own planned request count.
- Compare [live p95 and p99 ranges](docs/usage.md#compare-live-percentiles) on Prometheus and ClickHouse. Required checks hold when the histogram cannot resolve the limit.
- Select [required or report-only p95 and p99 comparisons](docs/usage.md#select-tagged-percentiles) on tagged runs. Required checks hold on incomplete populations or insufficient non-5xx durations.
- Try four deterministic pipeline outcomes with `sh scripts/quickstart.sh` from a source checkout.
- Export [offline HTML and JSON](docs/rollout-metrics.md#export-an-offline-html-report) from the same Rust rollout report as Markdown.
- Compare [p95 and p99 against a selected baseline](examples/latency/README.md) with independent relative and absolute limits in the Rust example.
- Feed a finite CI run to the [Rust pipeline example](examples/pipeline/README.md) through a file or standard input and check both revisions without a store.
- Save a [baseline distribution](examples/snapshot/README.md) from a complete sender run without overwriting an earlier artifact.
- Select required or advisory p95 and p99 deadlines in the Rust rollout report example. One Prometheus or ClickHouse snapshot supplies the Markdown report.
- Collect complete, bounded runs from [mounted container logs](examples/log-poll.md) at a configurable interval with a Rust example.
- Export saved CLI verdicts with the optional [offline reporter](https://github.com/chrysaor/revgate/tree/main/report). The default crate omits the example renderer and assets.

### Changed

- Query exact method and path pairs in one aligned Prometheus read. Mixed routes now require subqueries and negative offsets when their path sets differ.
- Limit Prometheus reads to the selected revisions, methods and paths. Long selectors use form POST on the instant query endpoint.
- The GitHub Action now installs revgate 0.7.0 by default and keeps the checksums for earlier versions.

### Fixed

- Reject empty route results, identical revisions and impossible HTTP counts in Rust comparisons. Preserve a required legacy p95 when adding p99 and reject competing p95 settings.
- Hold the rollout example when a passing comparison omits replies from either revision or includes more spans than replies.
- Bound mounted log polling by the pipeline deadline. On Linux and macOS a timed-out stdin reader can no longer consume the next run.

## 0.7.0 - 2026-12-21

### Added

- Compare the candidate or both revisions against an inclusive absolute 5xx ceiling with `--max-5xx-pct` and `--ceiling-scope`. An unhealthy baseline cannot authorize promotion in both-revision mode.
- Use `--strict` for a fixed-sample confidence check in compare and gate. An unresolved bound holds the rollout. The Action and MCP expose the supported policy options with a compatible binary.
- Compare a fixed live window with Prometheus or a dedicated ClickHouse metrics table. Supply both Pod UID inventories and UTC minute snapshots. Missing observations, resets and partial results cannot pass. The existing tagged ClickHouse trace mode remains available.
- Check the exact fraction of candidate requests within a deadline with `--deadline-ms` and `--min-within-pct` on either aligned metrics source. The check requires complete classic histograms and cannot be combined with strict mode. See [usage](docs/usage.md#aligned-clickhouse-counters).

### Fixed

- Hold promotion on unsettled IMBH request counts and unanswered gate probes. Known regressions remain visible. These safety checks also apply without new flags. Compare JSON keeps schema version 1 with optional reporting fields.

### Changed

- Run Rust rollout checks by default on kind. Run the Java and Collector integration separately with `scripts/verify-kind collector`.
- Update ureq to 3.6, kube to 5.3 and rustls to 0.23.49. The TLS clients use AWS-LC locally. The build without default features remains available. Update the test dependencies and Rust checkout builder.

- `action.yml` installs revgate 0.6.0 by default. `action/install.sh` pins the SHA-256 of each 0.6.0 archive, and the pins of 0.3.0, 0.4.0, and 0.5.0 stay. The `action` job of CI runs the pinned 0.6.0 release.

## 0.6.0 - 2026-12-06

### Added

- `compare --live <duration>`, with `--store imbh`, judges the live traffic of both revisions over a window of `1s` to `24h` that ends at `--until`, an RFC 3339 time with an offset, or when the command starts, in place of a test run and without `--run-id`. The requests and the 5xx come from the cumulative histogram `http.server.request.duration`, as with `--rate-from metrics`, and the evidence from the failed candidate spans that started in the window. A revision with fewer requests than `--expected-per-revision` is `inconclusive` with `insufficient_spans`, and `compare` waits only for the metric export after the end of the window. The report adds `"rate_from": "metrics"` and `live` with `start` and `end`, the text adds `window`, and `schema_version` stays 1. `--run-id` with `--live`, `--until` without it, an `--until` in the future, `--max-p95-increase-pct`, and another store are argument errors. `scripts/verify all` proves it on `imbhd` with a restarted Pod and series outside the window. [`docs/usage.md`](docs/usage.md#judge-live-traffic) shows a use.

### Changed

- `action.yml` installs revgate 0.5.0 by default. `action/install.sh` pins the SHA-256 of each 0.5.0 archive, and the pins of 0.3.0 and 0.4.0 stay. The `action` job of CI runs the pinned 0.5.0 release.

### Fixed

- `docs/testing.md` again holds the test review before a release, which `CONTRIBUTING.md` links to, the excluded mutants, and the known limits, which a change of 0.5.0 removed by mistake.

## 0.5.0 - 2026-12-04

### Added

- `--store tempo` reads the spans of `compare`, `revisions`, `doctor`, and `trace` from Grafana Tempo at `--tempo-url`, with `--tempo-ca-file` for an `https://` Tempo and `--tempo-window`, one hour by default and at most 168 hours, as the time range of each search. The first three commands send one TraceQL search with `select` to `/api/search`, every value a quoted string, and `trace` reads `/api/v2/traces/<id>`. The output, the schemas, the verdicts, and the exit codes do not change. An answer that Tempo may have cut, with 100000 traces or a trace with more matching spans than it shows, fails with `query_failed`, and `doctor` marks it `truncated`. A `--tempo-url` with a user, a password, a query, or a fragment is an argument error that does not repeat the URL. A status recorded as a string has no value in a Tempo search, so record it as an integer. The feature adds no crate.
- `scripts/verify all` starts Tempo 3.1.1 behind the Collector and runs every journey of `compare`, `revisions`, `doctor`, `trace`, and the MCP server against it as a `tempo-` twin of the `imbhd` journey.
- `--output markdown`, or `REVGATE_OUTPUT=markdown`, writes the report of `compare`, `revisions`, `doctor`, `trace`, and `send` as the status word in bold and the text without color in a code fence, for the summary of a CI job or a pull request comment. The fence is longer than every run of backticks in the text, so text from a span or a store renders as nothing but code. The exit code is the one of the JSON. [`docs/usage.md`](docs/usage.md#write-the-report-as-markdown) shows a use.
- `compare --cluster`, in the build with the `kubernetes` feature, reads the Deployment and its ReplicaSets before it asks the store. Without `--baseline` and `--candidate`, it judges the rollout in progress: the ReplicaSet of the `deployment.kubernetes.io/revision` of the Deployment against the ReplicaSet of the highest lower revision that still has replicas. A finished rollout is `cluster_failed` with exit code 7 and no query. The report adds `cluster` with `chose_revisions` and the `replica_set` of each side, and the text adds the lines `cluster` and `replica sets`. `schema/compare.v1.json` describes both, and `schema_version` stays 1.
- `revgate gate`, in the build with the `kubernetes` feature, judges the rollout in progress and acts on it. It picks both revisions as `compare --cluster` does, sends `--count` test requests with the run ID to `--url`, runs `compare`, and then resumes the rollout on `pass`, puts the Pod template of the baseline back on `regression`, as `kubectl rollout undo` does, and writes nothing on any other status. It writes with one `PUT` that carries the `resourceVersion` it read, after a second read that refuses to write when `metadata.generation` changed. `--dry-run` writes nothing. The report is the report of `compare` with `gate`: `action`, `dry_run`, `applied`, and the counts of the requests, and `schema_version` stays 1. A failed write is `cluster_failed` with exit code 7. The build without the feature rejects `gate` with exit code 2, and the MCP server does not offer it.
- `examples/rollout/gate-rbac.yaml` is the narrowest Role that `gate` needs: `get` and `update` on `deployments` and `list` on `replicasets`. `SECURITY.md` has a section on what `gate` changes.
- `scripts/verify-kind` adds `kind-gate-rbac`, `kind-gate-dry-run`, `kind-gate-undo`, and `kind-gate-resume`, which run `gate` with the token of that Role on a held rollout of the sample app.
- `compare --rate-from metrics`, or `REVGATE_RATE_FROM=metrics`, with `--store imbh`, counts the requests and the 5xx of each revision from the cumulative histogram `http.server.request.duration` in the window of the spans of the run, so a collector that samples traces no longer makes the run `inconclusive`. The spans still give the evidence and the p95. The report adds `"rate_from": "metrics"`, the text adds `rate from`, and `schema_version` stays 1. Another store is an argument error. `scripts/verify all` proves it on `imbhd` with a run that kept one in ten successful spans.
- `compare --max-p95-increase-pct <pct>` also judges the p95 latency of each route over its spans without a 5xx, by nearest rank and with exact integer arithmetic, so an increase equal to the limit passes. The report adds `max_p95_increase_pct`, a `latency` object with `status`, both p95s in nanoseconds, and `increase_pct`, and `regressions`, which names `http_5xx_rate`, `p95_latency`, or both. A route is a `regression` when either check regressed, otherwise `inconclusive` when a revision has no span without a 5xx, with the reason `no_spans_without_5xx`. The warning `few_spans_for_p95` marks a revision with fewer than 72 spans without a 5xx. The text adds both p95s, the limit, and a `p95` column for several routes. Without the flag, the SQL reads no duration and the JSON, the text, and the exit code do not change, which a golden test holds against the previous binary. `schema/compare.v1.json` describes the fields, and `schema_version` stays 1.
- `scripts/verify all` proves the p95 on `imbhd` and ClickHouse: an increase of exactly 20% passes `--max-p95-increase-pct 20`, one more nanosecond per step is a regression, and the spans with a 5xx do not count.
- `revgate mcp`, in a build with the new cargo feature `mcp`, serves `compare`, `revisions`, `doctor`, and `trace` as read-only MCP tools over stdio, for MCP revision 2026-07-28 by the `_meta` of each request and for 2025-11-25 after `initialize`. The flags of `mcp` fix the store of every call. The arguments of a tool are the flags of its command, read from the clap definition, and its result is the JSON report of the command, byte for byte, as text and as `structuredContent`, with the schema of the command as its output schema. `query_failed` is a tool error. The feature adds no crate. A build without it rejects `revgate mcp` with exit code 2.
- `action.yml` is a composite GitHub Action that installs revgate, runs `compare`, and sets `status`, `exit-code`, `delta-pp`, `report`, and `binary` as step outputs. It installs 0.4.0 by default and checks the SHA-256 of the archive against a table in the action, so a caller who pins the action to a commit SHA also pins the hashes; a version outside the table needs the `sha256` input, and the `binary` input runs a binary that the workflow built. The step fails on every status but `pass`, after it writes the outputs. With several routes, `delta-pp` is the largest `delta_pp` of the judged routes. It runs on Linux x86-64 and ARM64 with glibc 2.34 or later and on macOS on Apple silicon, and fails with a message on any other runner. The inputs reach its scripts as environment variables, and the log of the report runs between `::stop-commands::` and a random token, so text from a span or a store cannot issue a workflow command. [`docs/usage.md`](docs/usage.md#compare-in-github-actions) shows a use.
- `scripts/check-action.py`, which `scripts/check.sh` runs, tests both steps of the action against a fake `imbhd` and fake release archives. The `action` job of CI uses the action on the kind reproduction with the pinned 0.4.0 release for a pass, a regression, an inconclusive run, and two routes, and for a wrong SHA-256, and a store that answers with workflow commands, and the `ci` job needs it. `scripts/verify-kind action-runs` makes its runs, and `scripts/ci-install.sh kind` installs kind for both kind jobs.

### Changed

- `--baseline` and `--candidate` of `compare` go together: one without the other is an argument error. Without `--cluster`, both stay required. The MCP tool `compare` still requires both and never uses the Kubernetes mode.
- The README is a short overview with a quick start, the exit codes, and the commands. [`docs/usage.md`](docs/usage.md) holds each command with its output and exit codes, and the table of request counts.

### Fixed

- `Cargo.lock` takes `pin-project-lite` 0.2.19, because 0.2.18 was yanked.

## 0.4.0 - 2026-12-02

### Added

- `revgate completions bash|zsh|fish` prints the tab completion script of the shell, generated by `clap_complete` from the same clap definition that parses the arguments. It completes the commands, the flags of each command, and the values of flags and arguments with a fixed list, such as `--store`, `--output`, and `--method`. The command is in the default build: it adds the one crate `clap_complete`, licensed `MIT OR Apache-2.0`, and 134 KB to the stripped binary. It takes no `--output`, ignores `REVGATE_OUTPUT` and the terminal, as `schema` does, and exits with 2 for an unknown shell. The README shows how to install the script in each shell. The release archives carry no scripts: the binary prints them.

- `compare` reports what the counts of a run can tell apart. A `pass` or a `regression` carries `resolution_pp`, the change of `delta_pp` that one failed candidate request makes, `interval_pp`, the 95% Agresti-Caffo confidence interval of the difference of the 5xx rates, and `warnings`. `allowance_below_resolution` means that `--max-delta-pp` is below `resolution_pp`, so one failed request decides the verdict, and `allowance_within_chance` means that the interval holds a difference that passes and one that does not. The warnings are exact integer arithmetic, and they never change the status or the exit code. The text shows the resolution, the interval, and one line per warning that starts with the word `warning`. `schema/compare.v1.json` describes the fields, and `schema_version` stays 1. The README has a table of the requests per revision that resolve each allowance at each baseline rate, which a test computes.
- `scripts/verify all` proves on `imbhd` and ClickHouse that 100 requests per revision with `--max-delta-pp 0.5` get both warnings and exit 0, and that 10000 requests get none.
- [`docs/rollouts.md`](docs/rollouts.md) shows the whole check of a rollout and its traps. [`examples/rollout/deployment.sh`](examples/rollout/deployment.sh) holds two revisions of a Deployment behind its Service with `minReadySeconds` and `kubectl rollout pause`, runs [`examples/rollout/judge.sh`](examples/rollout/judge.sh), which probes the Service, sends the test requests with `send`, and judges them with `compare`, and then runs `kubectl rollout resume` on a pass, `kubectl rollout undo` on a regression, and leaves the rollout paused with exit code 3 on any other result. [`examples/rollout/argo-rollouts`](examples/rollout/argo-rollouts) has an Argo Rollouts `AnalysisTemplate` that runs `judge.sh` as a Job, and the Dockerfile of its image. The page has a note on where the check fits when Argo CD syncs the workload, which no test runs.
- `scripts/verify-kind all` runs `examples/rollout/deployment.sh` as it is written for a rollout that continues, one that it undoes, and one that it holds, installs Argo Rollouts v1.10.2, and runs the analysis step for a canary that is promoted, one that is aborted on a regression, and one that is aborted without a verdict.
- `compare` takes `--route` up to 32 times and judges each route with one query. With two or more routes the report has `status`, `expected_per_revision`, `max_delta_pp`, and `routes`, the report of each route alone in the order of the command line, and the status is the worst of the routes: `regression` with exit code 1 when any route regressed, otherwise `inconclusive` with exit code 3 when any route has fewer spans than expected, otherwise `pass`. Polling waits until every route has the expected spans of each revision. With one `--route`, the JSON, the text, and the exit code do not change. A route given twice, or more than 32 routes, is an argument error with exit code 2. The text puts the worst route first in a table and then shows each route as it would show alone. `schema/compare.v1.json` describes the new form, and `schema_version` stays 1. `revisions` and `doctor` keep one `--route`.
- The SQL of `compare` names the routes with `name IN (...)` on `imbhd` and with one `{routes:Array(String)}` parameter on ClickHouse, and every row carries its route. `scripts/verify all` judges two and three routes of one run on both stores, one of them with a quote and backslashes.

### Fixed

- The error body of a store and the message of the Kubernetes API server reach stderr and the `error` field with their hidden characters replaced. A body with a line break could start a line of its own on stderr before, which a CI runner reads as a workflow command.

## 0.3.0 - 2026-11-30

### Added

- The cargo feature `kubernetes`, off by default, adds a Kubernetes mode to `revisions`. `--cluster` or `REVGATE_CLUSTER` reads the Deployment and its ReplicaSets from the Kubernetes API with the `kube` crate, with the current kubeconfig context, the context of `--kube-context`, or the service account of the Pod. Each revision gets a `replica_set` object with the `deployment.kubernetes.io/revision` number, the replicas, and the ready replicas of its ReplicaSet, or `null` when the ReplicaSet is gone, and `without_spans` lists the ReplicaSets that served no span. The mode sends two GET requests and writes nothing to the cluster. A failure to read the cluster is the new status `cluster_failed` with exit code 7. `schema/revisions.v1.json` describes both outputs.
- A build without the `kubernetes` feature rejects `--cluster` and `REVGATE_CLUSTER` with exit code 2. Without the mode, no command reads a kubeconfig or connects to an API server, and a contract test proves it in both builds.
- `scripts/check.sh` lints and tests the build with the `kubernetes` feature, cargo-mutants tests that build, and the journey `kind-revisions-cluster` of `scripts/verify-kind` compares `revisions --cluster` with the ReplicaSets that `kubectl` reads.
- `send --url <url> --run-id <id> --count <n>` sends requests to the app under test, each with the `x-revgate-run-id` header and a `traceparent` of its own, and prints the responses of each revision of the `x-revgate-revision` response header: the count of each status code and up to three 5xx trace IDs, the `evidence` that `compare` reports. `--method`, `--header name=value`, and `--concurrency` (1 to 64) shape the requests. Every request opens its own connection, a redirect is counted and not followed, and no header value reaches the output. A request that gets no response, or a timeout that leaves requests unsent, is the new status `incomplete` with exit code 8. `schema send` prints the JSON Schema of its output, `schema/send.v1.json`.
- `scripts/verify all` runs `send` against a stand-in app that posts its spans to a real `imbhd` 0.9.0, and `scripts/verify-kind all` runs `send` and then `compare` on a paused rollout of the sample app, with no other sender, and checks the counts of `send` against the spans that the app stored.
- `--store clickhouse` or `REVGATE_STORE=clickhouse` makes `compare`, `revisions`, `doctor`, and `trace` read the spans from the table that the `clickhouse` exporter of the OpenTelemetry Collector contrib distribution writes, over the HTTP interface of ClickHouse, with the same output and exit codes. `--clickhouse-url`, `--clickhouse-ca-file`, `--clickhouse-database`, and `--clickhouse-table` have `REVGATE_CLICKHOUSE_*` variables, and the database and the table default to `otel` and `otel_traces`. The SQL is constant text and every value is a query parameter. The user and the password come only from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD` and travel in headers, and a `--clickhouse-url` with a user, a password, or a query is an argument error that does not repeat the URL. `--store imbh` stays the default, and `--imbh-url` works as before.
- `scripts/verify all` starts ClickHouse 26.10.12.13 and the Collector contrib 0.165.0 with the `clickhouse` exporter next to `imbhd`, sends every span to both, and checks that each journey of `compare`, `revisions`, `doctor`, and `trace` gives the same stdout and exit code on ClickHouse as on `imbhd`, with ClickHouse behind TLS, a read-only user, a wrong password, and a route with a quote and backslashes.
- `compare`, `revisions`, `doctor`, `trace`, and `send` write their report as text for a person when stdout is a terminal: the status first, tables of the values, a tree of the spans of a trace, and the next commands filled with the values of the run. `--output auto|json|text` and `REVGATE_OUTPUT` choose the format, and `auto`, the default, writes JSON to anything that is not a terminal. The text shows only values that the JSON holds, the exit codes do not change, and `schema` always prints JSON. Color marks the status only on a terminal, never with `NO_COLOR` or `TERM=dumb`, and every colored item is also a word. Every value passes the cleaning rule of `trace`, so no control, bidirectional, or separator character from a span reaches the terminal. A next command repeats only values from the command line, never a value from a variable or a credential.
- A missing required argument adds a `tip:` line that names the command that finds the value, such as `revisions` for `--baseline` and `--candidate`. stdout stays empty and the exit code stays 2.
- `scripts/verify all` runs the `text-` journeys, which check every value of the text against the JSON of the same run on `imbhd` and ClickHouse and run the next command that the text prints, and the `terminal-` journeys, which run on a pseudo-terminal.
- `--revision-attribute`, `--run-id-attribute`, and `--status-attribute`, with the variables `REVGATE_REVISION_ATTRIBUTE`, `REVGATE_RUN_ID_ATTRIBUTE`, and `REVGATE_STATUS_ATTRIBUTE`, name the resource attribute of the revision and the span attributes of the run ID and the status for `compare`, `revisions`, `doctor`, and `trace`, on `imbhd` and on ClickHouse. The defaults are the names that revgate always read, so a command without them sends the same SQL. A name is 1 to 255 ASCII letters, digits, `.`, `_`, `-`, and `/`. `--run-id-attribute` rejects a captured request header such as `http.request.header.x-revgate-run-id`, which holds a list of strings and never equals a run ID.
- Each `revision_hash`, `run_id`, and `status_code` check of `doctor` names the attribute it read in the new field `attribute`. `schema_version` stays 1, because no field changes meaning.
- `docs/collector.md` shows how an OpenTelemetry Collector adds what revgate reads to the spans of an app that only runs an agent: the `k8s_attributes` processor with its RBAC for the namespace, the Deployment, and the `pod-template-hash`, and the `transform` processor for the run ID that the Java agent captures from the `x-revgate-run-id` header. [`examples/spring-boot`](examples/spring-boot) is a Spring Boot app with no OpenTelemetry code that runs the Java agent 2.34.0, and `deploy/kind/collector.yaml` deploys it with such a Collector.
- `scripts/verify all` runs `compare`, `revisions`, `doctor`, and `trace` with the three flags on spans that record the values under other names, on `imbhd` and on ClickHouse, and `scripts/verify-kind all` runs the journey `kind-collector`, which judges two revisions of the Spring Boot app from the attributes that the Collector adds.


### Changed

- What to fix that the text of `doctor` prints names the attribute of the check and points at the `k8s_attributes` and `transform` processors of the Collector and at the attribute flags, not only at a change to the app.
- `--output` of `compare` accepts `auto` and `text` and defaults to `auto`. A caller that reads stdout through a pipe still gets JSON. A caller that reads a terminal, such as a person or a tool that runs revgate on a pseudo-terminal, gets text unless it passes `--output json`.
- The build needs Rust 1.95 or later. It needed 1.85. The prebuilt archives of a release need no Rust.
- A `query_failed` error that a row of `imbhd` causes still starts with `IMBH row`. The error for a span kind or a status code that is not an OpenTelemetry word no longer says `that imbhd names`.
- `deny.toml` allows `Apache-2.0 WITH LLVM-exception`, the license of `ar_archive_writer`, a build dependency of the `kubernetes` feature that does not reach the binary.

## 0.2.0 - 2026-11-29

### Added

- `revisions` lists the `pod-template-hash` values of a Deployment from its SERVER spans in IMBH, oldest first, with the spans observed, the 5xx responses, and the first and the last start time of each. It takes the optional filters `--run-id` and `--route`, sends one query, and calls no Kubernetes API. `schema revisions` prints the JSON Schema of its output, `schema/revisions.v1.json`.
- `doctor` checks that the latest SERVER spans of a Deployment record what `compare` needs: a span exists, the `pod-template-hash` is a valid revision, the run ID is present when `--run-id` is given, the status code is a whole number from 100 to 599, and the span name is `{method} {route}`. Each check reports the spans that break it and up to three of their trace IDs. A failed check exits with the new status `checks_failed` and code 1. `schema doctor` prints the JSON Schema of its output, `schema/doctor.v1.json`.
- `scripts/verify all` and `scripts/verify-kind all` check `doctor` against a real `imbhd` 0.9.0 and against the sample app on kind.
- `scripts/verify all` and `scripts/verify-kind all` check `revisions` against a real `imbhd` 0.9.0 and against the ReplicaSets of a paused rollout on kind.
- `--imbh-url` accepts `https://`. revgate verifies the certificate and the host name with rustls and the Mozilla root certificates built into the binary, and no option turns the check off. A certificate that is not trusted, a certificate for another host, and a failed or stalled TLS handshake are `query_failed` with exit code 4, within `--timeout`.
- `--imbh-ca-file <path>` and `REVGATE_IMBH_CA_FILE` name a PEM file of CA certificates that replace the built-in roots, for a proxy signed by a private CA. A file that cannot be read, is larger than 1 MiB, or holds no certificate is an argument error with exit code 2.
- The default feature `tls` holds the TLS support. A build with `--no-default-features` has no TLS dependencies and rejects `https://` and `--imbh-ca-file` with exit code 2. `scripts/check.sh` lints that build and runs its rejection test.
- `scripts/verify all` starts nginx 1.31.10 as a TLS proxy in front of `imbhd` with a CA that it creates with `openssl`, and checks a `pass` with the CA file and exit code 4 without it.
- `trace <trace-id>` prints the spans of one trace from IMBH, such as a trace ID from the `evidence` of `compare`, with the kind, service, start time, duration, status, HTTP status, revision, and the type and message of each exception event. It keeps at most 64 spans, the failing spans first, at most 4 exceptions per span, 256 bytes of a name, and 1024 bytes of a message, and says when it left something out. The text that the app wrote is untrusted and stays inside JSON strings, with control and bidirectional formatting characters replaced by U+FFFD. A trace without spans is `not_found` with exit code 6. `schema trace` prints the JSON Schema of its output, `schema/trace.v1.json`.
- The sample app records an `exception` event and the status `Error` on every request that it fails on purpose.
- `scripts/verify all` and `scripts/verify-kind all` check `trace` against a real `imbhd` 0.9.0 and against a failed request of the sample app on kind.
- `scripts/tests-since.sh <tag>` lists the tests and the journeys added, removed, or renamed since a tag, and the release steps include a review of them.

### Changed

- `compare` selects `json_get_num(attributes, 'http.response.status_code')` in place of the whole `attributes` JSON text of each span, so the `imbhd` response no longer grows with the other attributes. A status that `json_get_num` reads as a whole number now counts even when the app recorded it as a float such as `500.0` or as a string such as `"500.0"` or `"5e2"`. Those used to be a query failure. A numeric string such as `"500"` counts as before.
- `--max-delta-pp` is a plain decimal: digits, optionally followed by a point and 1 to 9 digits. `1e2`, `+5`, `.5`, `5.`, `-0`, `NaN`, and `inf` are argument errors with exit code 2. A value whose digits without the point do not fit in a `u64` is an argument error too. `--max-delta-pp=-0` used to be accepted and reported as `-0.0`.

### Fixed

- A row from `imbhd` with an HTTP status outside 100 to 599 is a query failure with exit code 4. It used to count as a request that did not fail.
- Rows from `imbhd` that share a trace ID and a span ID and differ in revision or status are a query failure with exit code 4, and the error names both IDs. The CLI used to keep the first of them, so the tallies depended on the order of the rows.
- The verdict compares the counts with the allowance in exact integer arithmetic. It used to compare an `f64` division, so with tens of millions of spans an increase slightly above `--max-delta-pp` could pass, and counts near 2^60 overflowed.

## 0.1.0 - 2026-11-29

### Added

- `compare` reads SERVER spans of two revisions from IMBH and returns `pass`, `regression`, or `inconclusive` with exit codes 0, 1, and 3.
- `schema compare` prints the JSON Schema of the `compare` output.
- `scripts/verify all` checks `compare` against a real `imbhd` 0.9.0.
- `examples/checkout` is a sample app that records the spans `compare` reads with the OpenTelemetry Rust SDK, and `deploy/kind/demo.yaml` deploys it with `imbhd`.
- `scripts/verify-kind all` runs the reproduction test on kind with Kubernetes 1.37.0 or 1.35.8: pass, regression, inconclusive, and a paused rollout with a resent span.
- Property tests for the domain types, the verdict, the report, and the SQL and row parsing, and a check of every `compare` output against `schema/compare.v1.json`.
- `scripts/mutants.sh` runs mutation tests with cargo-mutants 27.1.0 and fails on a missed mutant. `docs/testing.md` describes every test layer.
- `cargo deny check` checks the licenses, the advisories, and the sources of the dependencies. `deny.toml` allows MIT, Apache-2.0, and Unicode-3.0.
- The `release` workflow builds archives for Linux and macOS on a version tag and attaches them to a GitHub release. CI checks the crates.io package with `cargo publish --dry-run`.
- CI checks the workflows with actionlint 1.7.12 and zizmor 1.33.1 and the advisories of the sample app, and a weekly `security` workflow checks the advisories again. Dependabot also updates the sample app and its base images.
- The README explains why the tool exists, how a run works, how the verdict is computed, and what the tool does not do.

### Changed

- A duration such as `--timeout 30s` is a whole number and one unit: `ms`, `s`, `m`, or `h`. The CLI parses it without the `humantime` crate, which has the unmaintained advisory RUSTSEC-2026-0542.
- `--expected-per-revision` is documented as a minimum. A revision that reports more spans is judged on all of them.

### Fixed

- `compare` ends within `--timeout`. It used to poll for the whole timeout, so starting and exiting the process came on top of it. Polling now stops a tenth of the timeout, at most 250 ms, before the end.
