# revgate verification map

This directory is the maintained source for verifying what a user of `revgate` can observe. Read this index before you drive the CLI, then use the matching feature file as the recipe.

## Baseline preconditions

- `scripts/verify launch` printed `launch: imbhd (...) answers at http://127.0.0.1:14319`.
- For the ClickHouse journeys, it also printed `launch: ClickHouse (...) answers at http://127.0.0.1:14322`.
- `scripts/verify doctor` exits 0.
- Never drive a container that `launch` did not start.
- For the kind journeys, `scripts/verify-kind doctor` exits 0 instead. Never drive a cluster that `scripts/verify-kind launch` did not create.

## Driving conventions

- Run every `compare` through `scripts/verify compare --`, every `revisions` through `scripts/verify revisions --`, every `trace` through `scripts/verify trace`, and the built `revgate send` with the URL of the stand-in app or of the Service. The helper adds `--imbh-url` and keeps the evidence.
- Use a new run ID for each ad hoc case, so spans of an earlier case do not count.
- The baseline revision is `aaaaaaaaaa` and the candidate revision is `bbbbbbbbbb` in every `scripts/verify` recipe. On kind, the revisions are the hashes that the cluster assigns, and `rollouts.txt` lists them.
- Treat every command as literal. Keep quoted values and flags unchanged.

## Proof and skip reporting

- Proof of a `compare`, a `revisions`, or a `trace` is `command.txt`, `stdout.json`, and `exit-code.txt` from the evidence directory.
- Record the journey ID with every result that you report.
- Report a journey that you could not run with the command that you tried and the precondition that failed.
- Do not report a skipped journey as verified through another journey.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph that describes the behavior a user sees. It then has four H2 sections in this order: `Sub-features`, `How to get to it (user POV)`, `Driving it with scripts/verify`, and `Gotchas`. The third section names `scripts/verify-kind` when the feature runs on kind.

## Features

- [Compare verdicts](./compare-verdicts.md) covers `pass`, `regression`, `inconclusive`, and evidence.
- [Compare several routes](./compare-several-routes.md) covers `--route` given more than once, the worst status, and the `routes` array.
- [Judge the p95 latency](./judge-latency.md) covers `--max-p95-increase-pct`, the p95 of the spans without a 5xx, and `regressions`.
- [Count the requests from metrics](./count-from-metrics.md) covers `--rate-from metrics`, the window of the run, and a sampled run.
- [Judge live traffic](./judge-live-traffic.md) covers `--live`, `--until`, a window without a run ID, and a restarted Pod.
- [Which spans count](./which-spans-count.md) covers resent spans, other runs, other routes, and CLIENT spans.
- [Serve the tools over MCP](./serve-mcp.md) covers `revgate mcp`, the store that its flags fix, and results equal to the stdout of the CLI.
- [Reject bad arguments](./reject-bad-arguments.md) covers exit code 2 and values that must not reach SQL.
- [List revisions](./list-revisions.md) covers `revisions`, its order, its filters, and `schema revisions`.
- [Check the spans](./check-the-spans.md) covers `doctor`, each of its checks, no span, `truncated`, and `schema doctor`.
- [Read a trace](./read-a-trace.md) covers `trace`, its bounds, untrusted text, `not_found`, and `schema trace`.
- [Send the test requests](./send-requests.md) covers `send`, its tally, `incomplete`, header rules, and `schema send`.
- [Read the text output](./read-the-text.md) covers `--output text`, the terminal, color, `NO_COLOR`, and the next commands.
- [Output schema](./output-schema.md) covers `schema compare` and the shape of each status.
- [Query failures](./query-failures.md) covers exit code 4.
- [Connect over TLS](./connect-over-tls.md) covers `https://`, `--imbh-ca-file`, and the build without TLS.
- [Read the spans from ClickHouse](./read-from-clickhouse.md) covers `--store clickhouse`, the twin journeys against ClickHouse and the Collector, credentials, and the database and the table.
- [Read the spans from Tempo](./read-from-tempo.md) covers `--store tempo`, the twin journeys against Tempo, the window, and the limit of live traces.
- [Name the attributes](./name-the-attributes.md) covers `--revision-attribute`, `--run-id-attribute`, `--status-attribute`, the `attribute` of each `doctor` check, and the Collector of the kind journey `kind-collector`.
- [Judge a rollout on a real cluster](./judge-a-rollout.md) covers the kind journeys: a real app, the Downward API, rolling updates, and a paused rollout.
