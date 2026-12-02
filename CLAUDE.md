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

- The core is `src/domain.rs`, `src/verdict.rs`, `src/diagnosis.rs`, `src/report.rs`, `src/report/text.rs`, `src/trace.rs`, `src/send.rs`, and `src/mcp.rs`. It imports no shell module and does no I/O: no `clap`, no `ureq`, no `kube`, no `tokio`, no clock, no print macro.
- The shell is `src/cli.rs`, `src/store.rs`, `src/rows.rs`, `src/imbh.rs`, `src/clickhouse.rs`, `src/tempo.rs`, `src/cluster.rs`, `src/target.rs`, and `src/main.rs`.
- `src/cluster.rs` is the Kubernetes API boundary, built only with the `kubernetes` feature. It reads the Deployment and its ReplicaSets with two GET requests and turns them into domain types in one pure function. Without `--cluster` or `REVGATE_CLUSTER`, no code path reaches it.
- `src/cli.rs` is the argument boundary. It parses and validates once and builds the types in `src/domain.rs`. Code past it does not validate again.
- `src/store.rs` is the port to a trace store: the four queries and the `TraceStore` trait, with the HTTP call, the CA file, and the polling loop that both stores share. `src/rows.rs` turns the rows of every store into spans and counts each `(trace_id, span_id)` once.
- `src/imbh.rs` is the IMBH adapter. It builds the SQL for `imbhd` and calls `POST /api/query`.
- `src/clickhouse.rs` is the ClickHouse adapter. It builds constant SQL for the exporter table, sends every value as a `param_<name>` query parameter, and sends the user and the password from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD` in headers. The password never appears in a flag, a URL, stdout, stderr, or an error.
- `src/tempo.rs` is the Tempo adapter. It builds one TraceQL search for `GET /api/search` with every value a quoted string, reads `GET /api/v2/traces/<id>` for `trace`, and turns both answers into the rows of `src/rows.rs`. An answer that Tempo may have cut is an error.
- `src/target.rs` is the boundary to the app under test. `send` sends its requests there and reads the status and the `x-revgate-revision` header of each response.
- `src/mcp.rs` is the MCP server as pure functions, built only with the `mcp` feature. `src/main.rs` reads the lines of stdin, and `src/cli.rs` builds the tools from the clap definition and parses each call with it.
- `src/report.rs` owns the JSON output and the one mapping from status to exit code. `src/report/text.rs` renders the same report as text for a person.
- Do not add a trait for a dependency that has one implementation. `TraceStore` is the one port, and `docs/architecture.md` says why it sits at the level of typed spans.
- `schema/compare.v1.json`, `schema/revisions.v1.json`, `schema/doctor.v1.json`, `schema/trace.v1.json`, and `schema/send.v1.json` are the public contracts of the output. Change it with the code, and raise `schema_version` when a field or a status changes meaning.

## The output contract

- stdout carries one report: one JSON object, or the same report as text with `--output text` or on a terminal, or that text in a Markdown code fence with `--output markdown`. Progress goes to stderr. `docs/design.md` has the rules of the text. `schema` and `completions` print a document instead, a JSON Schema or a shell script, whatever `--output` and the terminal are.
- The command never prompts and ends within `--timeout`.
- Exit codes: 0 `pass` or `ok`, 1 `regression` or `checks_failed`, 2 argument error, 3 `inconclusive`, 4 `query_failed`, 5 report not written, 6 `not_found`, 7 `cluster_failed`, 8 `incomplete`.
- Compare rates from the integer counts. Two rounded percentages subtracted in `f64` misjudge an increase that equals the allowance.
- Values from arguments reach SQL. The domain types restrict their characters. Do not build SQL from a raw string. For ClickHouse, the SQL is constant text and every value is a query parameter.
- Text that the app under test wrote in a span is untrusted. Keep it inside JSON strings, or in the text of `src/report/text.rs`, bounded and with hidden characters replaced, as `src/trace.rs` does. Never print it to stderr or put it in an error message.

## IMBH, ClickHouse, and Tempo facts are not guesses

- `docs/design.md` lists the IMBH, ClickHouse, and Tempo facts that `scripts/verify all` confirms against a real `imbhd`, a real ClickHouse, a real Tempo, and a real Collector. Do not add a branch for behavior you have not observed.
- The IMBH documentation is not the source of truth. It does not list `json_get_num`, and `imbhd` 0.9.0 has it. Ask the server.
- A change to the SQL, the TraceQL, or row parsing is proven by `scripts/verify all`, not by the fake `imbhd`.

## Verification

`docs/testing.md` explains each test layer, what it proves, and where a new test goes.

- A change starts with a failing test. Run it, see it fail for the expected reason, then change the code. Do not weaken a test to make it pass.
- Run `scripts/check.sh` before you claim that a change works. It checks the default build, the build with the `kubernetes` feature, and the build without TLS.
- Run `scripts/mutants.sh` before you claim that the tests cover a change. The rule is zero missed mutants. Kill a missed mutant with a test. Exclude only an equivalent mutant, in `.cargo/mutants.toml`, with its reason in `docs/testing.md`.
- Use the `verify-revgate` skill (`.claude/skills/verify-revgate/SKILL.md`) to prove behavior against a real `imbhd`. Its `features/` directory maps what a user can do.
- A change to a verdict rule starts as a unit test or a property in `src/verdict.rs`.
- A change to the CLI contract starts as a test in `tests/` that runs the built binary against the fake `imbhd`.
- The fake `imbhd` proves the contract of the CLI. `scripts/verify all` proves that the SQL runs on IMBH. It needs Docker. Say which of the two you checked.

## Commands

```sh
scripts/check.sh
scripts/mutants.sh
cargo deny check
scripts/verify all
cargo run -- schema compare
cargo run -- schema revisions
cargo run -- schema doctor
cargo run -- schema trace
cargo run -- schema send
cargo run -- completions zsh
cargo run -- compare --help
cargo run -- revisions --help
cargo run -- doctor --help
cargo run -- trace --help
cargo run -- send --help
cargo run --features mcp -- mcp --help
```

## What stays out of the repository

- Research notes and working logs.
- Personal names beyond the license files, email addresses, and local paths.
