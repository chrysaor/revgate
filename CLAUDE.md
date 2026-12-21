# revgate

A Rust CLI for agents. It compares the HTTP 5xx rate of two revisions of a Kubernetes Deployment from OpenTelemetry traces stored in IMBH, in the ClickHouse table of the OpenTelemetry Collector `clickhouse` exporter, or in Grafana Tempo, and prints one JSON verdict. Public, dual-licensed `MIT OR Apache-2.0`. The design is in `docs/design.md`.

## Direction

Light for those who want it light, and full support for MCP clients and automated agents for those who want more. The default build and the default behavior stay small. A capability that adds dependencies or reaches another system is opt-in. `docs/design.md` has the rules.

## Language

- Everything committed to this repository is English: code, comments, docs, commit messages, PR text.
- Conversation with the maintainer follows the maintainer's global settings.

## Comments inform, they never excuse

- A comment must not soften or excuse the code beside it. No `TODO`, no "for now", no "workaround", no "should be fine", no note about what someone could add later. When code needs an excuse, change the code.
- Running code says what the code does: names, types, tests, and error messages.
- The only comments are `///` and `//!` documentation in `src/` and `examples/checkout/src/` that inform the reader of a fact: what a type is, what a flag means. The `///` lines in `src/cli.rs` are the text of `revgate --help`.
- Plain `//` comments, and comments in tests, scripts, and configuration, are not allowed.
- Reasons go in `docs/design.md`, `docs/architecture.md`, or the commit message.
- `scripts/check-no-comments.sh` enforces this, including a list of excuse phrases. It runs in `scripts/check.sh` and in CI.

## Architecture

`docs/architecture.md` explains the structure: a functional core and an imperative shell. `scripts/check-architecture.sh` enforces it.

- The core is `src/evidence.rs`, `src/domain.rs`, `src/verdict.rs`, `src/diagnosis.rs`, `src/report.rs`, `src/report/text.rs`, `src/trace.rs`, `src/send.rs`, and `src/mcp.rs`. It imports no shell module and does no I/O: no `clap`, no `ureq`, no `kube`, no `tokio`, no clock, no print macro.
- The shell is `src/input.rs`, `src/cli.rs`, `src/store.rs`, `src/rows.rs`, `src/imbh.rs`, `src/clickhouse.rs`, `src/tempo.rs`, `src/cluster.rs`, `src/target.rs`, and `src/main.rs`.
- `src/cluster.rs` is the Kubernetes API boundary, built only with the `kubernetes` feature. It reads the Deployment and its ReplicaSets with two GET requests and turns them into domain types in one pure function. `gate` is the only command that writes to the cluster: one `PUT` of the Deployment, after a second read that checks `metadata.generation`. Without `--cluster` or `REVGATE_CLUSTER`, no code path reaches it.
