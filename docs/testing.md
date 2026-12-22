# Testing

This document explains how `revgate` is tested: what each layer proves, what it does not prove, how to run it, and where a new test goes. [The architecture](architecture.md) explains the modules that the tests name.

## The layers

| Layer | Where | Command | Needs |
| --- | --- | --- | --- |
| Static checks | `scripts/check-no-comments.sh`, `scripts/check-architecture.sh`, `cargo fmt`, `cargo clippy` | `scripts/check.sh` | Rust |
| Dependency checks | `deny.toml` | `cargo deny check` | cargo-deny 0.20.2, network |
| Unit tests | `mod tests` in `src/*.rs` | `cargo test --lib` | Rust |
| Property tests | `mod properties` in `src/*.rs` | `cargo test --lib` | Rust |
| Contract tests | `tests/compare.rs`, `tests/revisions.rs`, `tests/doctor.rs`, `tests/trace.rs`, `tests/send.rs`, `tests/clickhouse.rs`, `tests/tempo.rs`, `tests/cluster.rs`, `tests/completions.rs`, `tests/golden.rs`, `tests/mcp.rs`, `tests/common/mod.rs` | `cargo test --tests`, `cargo test --tests --features kubernetes` for `tests/cluster.rs`, and `cargo test --test mcp --features mcp` for the server | Rust, `bash` and `python3` for some |
| GitHub Action | `scripts/check-action.py` | `python3 -I scripts/check-action.py target/debug/revgate`, in `scripts/check.sh` | Python 3 |
| Mutation tests | `.cargo/mutants.toml` | `scripts/mutants.sh` | cargo-mutants 27.1.0 |
| Real `imbhd`, ClickHouse, and Tempo | `scripts/verify` | `scripts/verify all` | Docker, Python 3, `openssl` |
| Reproduction on kind | `scripts/verify-kind` | `scripts/verify-kind all` | Docker, Python 3, kind v0.33.0, kubectl, jq, and network access to the Argo Rollouts release |

`scripts/check.sh` runs the static checks, the tests of the GitHub Action, and the unit, property, and contract tests in the default build and in the build with the `kubernetes` feature, and checks the build without TLS. CI runs every layer.

### Static checks

They prove that the code has no excuse comments, that the core imports no shell module and does no I/O, and that the code is formatted and passes `clippy` with denied warnings. They prove nothing about behavior.

### Dependency checks

`cargo deny check` reads the advisory database and the license of every crate in `Cargo.lock`, including the dev-dependencies. It fails on a license outside the list in `deny.toml`, a crate with an advisory, a yanked crate, and a crate from an unknown registry or git source. It needs the network, so CI runs it and `scripts/check.sh` does not.

CI also runs `cargo deny check advisories` on `examples/checkout`, `actionlint`, which rejects a workflow that GitHub would refuse to start, and `zizmor --offline .github`, which looks for unsafe patterns in the workflows: unpinned actions, template injection, and broad permissions. The `security` workflow repeats the advisory checks every Monday, because an advisory can appear without a change in this repository.

### Unit tests

A unit test states one example of a rule: an increase equal to the allowance passes, a row without a status code is an error. It proves the rule for that example. It does not prove the rule for other values.

### Property tests

A property test states a rule for every value that a strategy generates, with [proptest](https://docs.rs/proptest/1.11.0/proptest/). Each property runs 256 cases, and proptest shrinks a failing case to a small one.

| Module | Properties |
| --- | --- |
| `domain` | Each constructor accepts exactly the documented characters and lengths and never panics. Trace and span IDs are stored in lowercase, and parsing is idempotent. An allowance is accepted exactly when it is a plain decimal with at most 9 fraction digits that fits in a `u64` without the point, and it keeps its exact digits. An HTTP status is accepted exactly from 100 to 599. Tallies count the spans of each revision. A start time prints as RFC 3339 that reads back as the same instant, and start times sort as their text sorts. Revision summaries count every span once and do not depend on the order of the spans. A trace ID made from a number is that number in 32 lowercase hexadecimal digits. An `Identifier` is accepted exactly when it has 1 to 255 ASCII letters, digits, and underscores. `Routes` accepts exactly 1 to 32 routes that are all distinct. |
| `verdict` | `judge` agrees with exact rational arithmetic for any `u64` counts and any accepted allowance, also at the smallest allowance that passes, and the sign of `delta_pp` is the sign of the increase. A revision with fewer spans than expected is inconclusive. An increase equal to the allowance passes. One more candidate failure never improves the verdict, and one more baseline failure never worsens it. `evidence` holds at most three failures, ordered by trace ID, taken from the input, whatever the input order. Both warnings agree with exact rational arithmetic in `i128` for counts up to 300 and allowances with up to four decimals, also at an allowance that is either end of the interval, and `allowance_below_resolution` is exact for any `u64` counts. `interval_pp` lies in -100 to 100 and agrees with `allowance_within_chance` whenever the allowance is more than 10^-9 points from an end. A warning never changes the verdict. The integer of nine limbs multiplies, adds, and subtracts as `u128` does below 2^128 and as integers do above it. The status of several routes is `regression` when any route is one, otherwise `inconclusive` when any route is one, otherwise `pass`. |
| `diagnosis` | A span name passes `span_name` exactly when it is a route with a method in capital letters and a path. Each check counts the spans that break its rule and names the first three distinct trace IDs among them in order, whatever the order of the spans, and no check runs on no span. |
| `send` | A tally counts every outcome once, as answered or not, and the statuses of each revision add up to its answered count. It keeps at most 16 labelled revisions, those with the most responses, in revision order, and sets `truncated` exactly when it left one out. The evidence of each revision is the three 5xx responses with the lowest trace IDs. None of this depends on the order of the answers. |
| `report` | Every report matches `schema/compare.v1.json`, `schema/revisions.v1.json`, `schema/doctor.v1.json`, `schema/trace.v1.json`, or `schema/send.v1.json`, a `revisions` report keeps each summary in order, a `doctor` report keeps each check in order, a `trace` report keeps each span of the view, and its status and exit code follow the table in [the design](design.md#output-contract). A `compare` report holds the resolution, the interval, and the warnings of its verdict exactly when the verdict is `pass` or `regression`, and any other warnings leave the status, the exit code, and every other field the same. A `compare` report of 1 to 32 routes matches the schema, has the worst status of its routes, is the report of the route alone when there is one, and otherwise holds, for each route in order, the report of that route alone without the fields of the run. |
| `trace` | A text keeps the longest prefix of its characters, with the hidden ones replaced by U+FFFD, that fits its byte limit, and is marked cut exactly when it lost a character. A view keeps at most 64 spans in order, counts every span, keeps the earliest spans of each group, and keeps only failing spans when it leaves out a failing one. Each kept span is its original with its text bounded. A view does not depend on the order of the spans. |
| `imbh` | `sql_literal` gives one SQL string literal that reads back as its input. The text of `SpanQuery::sql` outside its literals depends only on the number of routes, and its literals are the values in order. `parse_spans` never panics on any text, any JSON, or a row with one or more bad fields, resent or reordered rows of two routes, one with a quote and backslashes, give the same spans and the same tallies of each route, and rows that share a trace ID and a span ID and differ in route, revision, or status fail in every order. The same holds for `parse_timed_spans`, which accepts a row exactly when `parse_spans` accepts it and its start time is a whole number, and also fails on rows of one span that differ in start time. The text of `RevisionQuery::sql` and of `DoctorQuery::sql` outside its literals depends only on the filters given. `parse_observed_spans` never panics on any JSON, keeps the revision and the status of every row that `parse_spans` accepts, gives the same spans for resent or reordered rows, and fails in every order on rows of one span that differ. `TraceQuery::sql` differs only in the trace ID. `parse_trace_spans` reads rows back as their spans whatever the case of the IDs, the other events, and the resent rows, fails on rows of one span that differ in any field, and never panics. The text of `SpanQuery::imbh_count_sql` outside its literals depends only on the number of routes, and its literals are the values in order. `parse_counts` never panics on any JSON. The rules for rows live in `src/rows.rs`, which both stores share, so these properties prove them for ClickHouse too. |
| `report::text` | No report, whatever text its spans or its error hold, puts a control, bidirectional, or separator character in the text, and the colored text without its color codes is the plain text. Every span of a trace view is drawn exactly once, whatever its parents, cycles included. A shown difference compares with the allowance as the exact difference does. A shown resolution keeps two significant digits. A `compare` report of any counts shows each warning of its JSON as one line that starts with the word `warning`, and no other line holds the word. A unit test shows several routes worst first, each as it would show alone. A word quoted for the next command reads back through a POSIX shell reading as the word. |
| `clickhouse` | A query parameter reads back as its value after the escaping of ClickHouse, whatever its characters, and an array parameter reads back as its values through a reader of array literals. Every `{name:Type}` in the SQL of each query has exactly one parameter, and no value of a query appears in its SQL. The SQL of `compare` is one text for every value and every number of routes, which travel in one array parameter, and the SQL of `trace` carries the trace ID only as a parameter. A URL error and a login error never repeat the value, and an accepted URL has no user, query, or fragment. `parse_trace_spans` never panics on any text. |
| `tempo` | Unit tests, not properties: a TraceQL string escapes each backslash and quote, the search of each query has its filters and only the optional ones given, a search answer gives back the leading zeros of a trace ID, a status that Tempo shows as `"nil"` is missing, an answer with 100000 traces or a trace with more matching spans than it shows is an error and a cut `doctor` answer is `truncated`, base64 IDs decode, and a trace answer from Tempo 3.1.1 gives each span with its parent, status, and exceptions. |

The exact arithmetic in the `judge` property covers counts up to 100000 per revision and allowances in hundredths of a point. In that range one `f64` division and one comparison give the exact answer. Beyond it the comparison can be wrong. See [Limits](#limits).

A property does not prove that the SQL runs on IMBH or on ClickHouse, or that the lexer in the test reads SQL the way `imbhd` does. Failure persistence is off, so a failing case prints its input and writes no file. The properties in `src/imbh.rs` stop shrinking after 128 steps. Their inputs are nested `prop_flat_map` strategies with shuffled rows, and each step past that point costs more: a mutant that breaks every revision spent 190 seconds shrinking one failure, longer than cargo-mutants allows on a loaded machine. A failure still fails at once, and its printed input is less small. Set `PROPTEST_RNG_SEED` to repeat a run.

### Contract tests

`tests/compare.rs`, `tests/revisions.rs`, `tests/doctor.rs`, and `tests/trace.rs` run the built binary against a fake `imbhd` in the test process. `tests/send.rs` runs it against a fake app under test, a TCP server that records each request and answers with a status, headers, and a delay that the test chooses. `tests/common/mod.rs` holds the fake and the helpers that they share. They prove the contract of the CLI: the stdout object, the exit code, the time limit, and the request that `imbhd` receives. Every stdout object is validated against the schema of its command with the [jsonschema](https://docs.rs/jsonschema/0.63.2/jsonschema/) crate, and the schema itself is validated against the draft 2020-12 meta-schema.

The fake answers what the test tells it to. It does not prove that the SQL runs on IMBH or that IMBH returns rows in that shape.

The fake can also listen behind TLS with rustls. The tests in `mod over_tls` create a CA and a server certificate with ECDSA P-256 keys from `ring` each time they run, so the repository holds no private key. They prove that `compare` judges an `https://` `imbhd` with `--imbh-ca-file` or `REVGATE_IMBH_CA_FILE`, that a certificate from another CA and a certificate for another host are exit code 4, that a server that never answers the TLS handshake still ends within `--timeout`, and that a CA file that cannot be read, is larger than 1 MiB, or holds no certificate is exit code 2. The certificates are built in the test with a small DER encoder, because `rcgen` needs the `time` crate, and every version of `time` without the advisory RUSTSEC-2026-0009 needs Rust 1.88, above the MSRV of 1.85.

For rollout policy regressions, run `cargo test --locked --lib --test compare --test prometheus mutation_`. The confidence fixtures use 1,000 observations. For 2 and 64 errors, the reference values solve the binomial lower tail at 0.05 using decimal arithmetic and binomial coefficients. For 65 and 999 errors, they use the Hoeffding bound capped at 100%. A synthetic decreasing tail checks equality at 0.05 and termination at consecutive floating-point values.

The loopback fixtures compare Prometheus and ClickHouse for invalid labels, counter precision, empty denominators, and deadline buckets. Both sources exercise the inclusive limits of 4,096 series and 16 MiB and reject one over each limit. A separate multi-route fixture keeps a complete route visible while a peer with an unfinished window makes the result inconclusive.

`tests/golden.rs` holds the bytes of `compare` without `--max-p95-increase-pct`: the SQL, the query parameters, the JSON, the text, and the exit code of one and several routes on `imbhd` and ClickHouse. It passed against the binary of the commit before the flag, so a later change that alters the output of a caller who never passes the flag fails it.

`tests/mcp.rs` runs `revgate mcp` as a child process and talks to it over its stdin and stdout. It proves that each tool call answers with the stdout of the CLI byte for byte in both protocol revisions, that each input schema names the flags of `--help` of its command that the server does not own, that a value that looks like a flag cannot change the store, that the password reaches ClickHouse only from the environment, that span text stays out of stderr, and every protocol error, including a line longer than 1 MiB. In a build without the `mcp` feature it proves exit code 2.

`tests/send.rs` proves the requests that `send` sends: the run ID and a different `traceparent` on each, the method and the headers of `--header`, no framing header on GET and `content-length: 0` on POST, one connection per request, a 302 that is not followed, and at most `--concurrency` requests in flight, which the fake counts. It proves the tally of each revision against what the fake answered, exit code 8 for an app that is unreachable, answers with a status outside 100 to 599, or answers too slowly, and that no header value and no URL reach stdout or stderr. Over TLS it proves only that the first bytes on the wire are a TLS handshake: the certificate check is the one of the IMBH client, which `mod over_tls` of `tests/compare.rs` and the journey `tls-send-untrusted-ca` of `scripts/verify` cover.

`tests/tempo.rs` runs the commands with `--store tempo` against a fake Tempo. It proves the verdict of `compare` from a search answer, the search request with its TraceQL, `limit`, `spss`, and a `start` and `end` that cover `--tempo-window` back from now, one hour by default, a Tempo error and a 404 as `query_failed`, `trace` on `/api/v2/traces/<id>` with a 404 as `not_found`, that a URL with a user, a query, or a fragment and a window outside `1s` to `168h` are argument errors that do not repeat the URL, and that the next command repeats the Tempo flags.

`tests/clickhouse.rs` runs the commands with `--store clickhouse` against a fake ClickHouse HTTP interface. It proves the verdicts and the outputs of `compare`, `revisions`, `doctor`, and `trace` from ClickHouse answers, a regression of one route of two with exit code 1, and the request that ClickHouse receives: a POST to `/`, a body of constant SQL that ends in `FORMAT JSON`, every value in a `param_<name>` field with each backslash doubled, the routes in one array parameter with each quote and backslash escaped once, the database and the table of the flags and the variables, and the user and the password in `X-ClickHouse-User` and `X-ClickHouse-Key` only when their variables are set. It proves that no flag takes a credential, that a URL with a user, a password, or a query is an argument error that does not repeat it, that a password never reaches stdout or stderr when the request fails, the answer is 403, 404, or 500, the body is not JSON, or rows conflict, and that the IMBH store ignores the ClickHouse variables. `mod over_tls` of `tests/compare.rs` proves `https://` with `--clickhouse-ca-file` and `REVGATE_CLICKHOUSE_CA_FILE`, with the password in a header, and that `--imbh-ca-file` does not make ClickHouse trusted.

Each of `tests/compare.rs`, `tests/revisions.rs`, `tests/doctor.rs`, `tests/trace.rs`, `tests/send.rs`, and `tests/cluster.rs` has a `mod text`, which runs one input with `--output text` and `--output json` and checks each value that the text shows against the JSON, the same exit code, the next command, and that no value from a variable and no credential reaches it. `mod text` of `tests/compare.rs` also proves that stdout into a pipe gets JSON without a flag, that `REVGATE_OUTPUT` chooses text and `--output` wins over it, and that an unknown format is exit code 2 with an empty stdout. `mod terminal` runs the binary on a pseudo-terminal in raw mode with the `pty` and `tty` modules of `python3`, so the test reads the bytes that revgate wrote without the line feed translation of the terminal, and proves that a terminal gets the text with a colored status after the progress lines of stderr, that `NO_COLOR` and `TERM=dumb` give it without color, and that `--output json` and `schema` still write JSON there. These tests need `python3`.

`mod one_route` of `tests/compare.rs` holds the bytes of stdout, JSON and text, that the commit before several routes wrote for a regression, a pass, an inconclusive run, and conflicting rows of one route, with the exit code, so a change for several routes cannot change the report of one. `mod several_routes` proves the report of several routes: each object of `routes` equals the report of that route alone, the order of the command line, the SQL with every route, the worst status and its exit code, polling until every route has its spans, a route given twice and 33 routes as argument errors, a row of a route that was not asked for and one span under two routes as query failures, and the text worst first with the next command of the inconclusive route.

`tests/completions.rs` proves the scripts of `completions`. It reads the commands, the flags of each command, and the values of each flag and argument with a fixed list from `Cli::command()`, the clap definition itself, so no list in the test can fall behind the CLI. The script of each shell names every one of them: a flag as `--name` in bash and zsh and as `-l name` in fish, and a value of an argument without a flag in bash and zsh only, because the fish generator completes only flags. A test checks that the definition it reads holds the commands, a hidden flag, the values of `--output`, and the shells of `completions`, so the other tests cannot pass on an empty list. Then `bash` sources the script and calls its completion function the way bash does on Tab, and the test requires that the candidates are exactly the commands after `revgate`, exactly the flags of each command after `--`, and exactly the values of each flag and argument with a fixed list. It needs `bash`, and the script it checks supports bash 3.2, the bash of macOS. Every shell gets the script of that shell, the script is the same into a pipe, on a terminal, and with each `REVGATE_OUTPUT`, and an unknown shell, no shell, two shells, and `--output` are exit code 2 with an empty stdout. zsh and fish complete the scripts in a terminal only by hand: no test drives their line editors.

`tests/trace.rs` also sends span text with quotes, line breaks, control characters, a bidirectional override, and 5000 bytes, and checks that the output stays one JSON object with that text inside its strings and that stderr does not show it. `mod text` sends the same text and checks that the text output holds no control character, no bidirectional character, and no line break inside a value.

Ten tests measure wall time in the default build, nine in a build without TLS, and two more of `tests/cluster.rs` in the build with the `kubernetes` feature, because the contract says the command ends within `--timeout`. They are the only tests that depend on the speed of the machine. The first start of the binary in a test process took 300 to 350 ms on macOS on 2026-11-29, and later starts took 2 to 5 ms, so `common::warm_up` runs `revgate --version` once, and a test that measures time calls it before it starts the clock. The binary with the `kubernetes` feature is larger, and its first start made a test of 2 seconds take 2.5 seconds when the clock started first. The tests of a slow `imbhd`, of a short candidate, and of a query cut off by the timeout use `--timeout 3s` and measure from the first request that the fake records, which leaves the whole closing reserve of 250 ms as margin. The test of a short candidate and the test of a cut-off query once used `--timeout 1s` and a bound of 1.8 s on the whole command, and failed three times on a loaded machine at 2.76 s, while in 26 runs under load on 2026-12-02 the command ended 0.85 to 0.90 s after its first request. The test of a slow app in `tests/send.rs` also uses `--timeout 3s` and measures from the request that the fake app records. A bound on the whole command failed 4 of 25 runs on a loaded machine on 2026-11-29: the first request arrived 1.1 to 2.4 s after the test started the process, and the command still ended 2.75 s after it. `the_largest_count_and_concurrency_are_accepted` needs 64 connections to open within the 1.8 s before the deadline of `--timeout 2s`, and the fake holds each one for 8 s. Prefer a request count or the stdout object to a clock in a new test.

### Production function complexity

The gate library, CLI with all features and standalone report binary must pass Clippy's `too_many_lines` and `cognitive_complexity` checks. Run `scripts/check.sh` to check both crates. Test fixtures and examples keep the standard lint suite.

### Mutation tests

[cargo-mutants](https://mutants.rs/) changes the code one small edit at a time, such as `<=` to `<` or a function body to `Ok(Default::default())`, and runs every unit, property, and contract test against each change. A change that no test notices is a missed mutant. It marks code whose behavior no test pins down.

`scripts/mutants.sh` checks the cargo-mutants version, fixes `PROPTEST_RNG_SEED` so that two runs test the same cases, and runs `cargo mutants`. It exits with 0 when every viable mutant is caught, 2 when a mutant is missed, and 3 when a test timed out. A mutant gets at least 240 seconds of test time. A mutant that breaks polling makes each contract test wait for its own `--timeout` of 10 seconds, and on a runner with two cores the 28 tests of `tests/compare.rs` then take longer than the 30 seconds that cargo-mutants allows by default. Extra arguments go to `cargo mutants`, such as `--file src/verdict.rs` or `--in-diff git.diff`. The results are in `mutants.out/`.

The rule is zero missed mutants. A missed mutant is fixed by a test that fails on it. Only an equivalent mutant, which behaves like the original code, is excluded, in `.cargo/mutants.toml` and in [the list below](#excluded-mutants). `.cargo/mutants.toml` sets `features = ["kubernetes", "mcp", "policy-yaml"]`, so cargo-mutants builds and tests the default features plus the Kubernetes mode, the MCP server and offline policies with YAML, and mutates `src/cluster.rs`, `src/mcp.rs`, and the code behind both features. The build without the feature compiles no code that the feature build leaves out: `cli.rs` rejects `--cluster` through the constant `cfg!(feature = "kubernetes")`, so the branch that rejects it is compiled, and mutated, in both builds. A mutant in code that only the build without TLS compiles is excluded when that build does not compile the mutant.

Mutation tests prove that the tests notice a change in behavior. They do not prove that the behavior is right.

The shared `mutations.yml` workflow runs the full suite in 16 round-robin shards every day at 02:00 Korea Standard Time (17:00 UTC on the preceding day). A manual CI run, a release PR (`release/*` or `chore/release-` followed by a version), or changes to the mutation runner, installer or exclusions also select all 16 shards. A tag must pass the full suite on its own commit before the release workflow creates a release or uploads files. Nightly results cannot substitute for this check.

The standalone report crate has a separate full run with `scripts/report-mutants.sh`. It runs alongside every full gate run and on changes under `report/`, to its runner, the mutation planner or the shared mutation workflow. Report-only changes skip the gate shards. A selected report run must succeed, including when the gate shards are skipped.

Ordinary PRs and main pushes use four shards of `--in-diff` for Rust source changes, including edits alongside existing tests. A PR compares its merge base to the checked-out revision. A push compares the previous main tip to the new one. A missing or all-zero base or a divergent push selects the full suite. Unresolvable Git revisions fail the check. If no Rust source under `src/` changed, ordinary PRs and pushes skip the shards. Test and dependency changes can weaken coverage in unchanged code, which only the full run checks. The required ci job waits for the mutation result even when no shards were selected.

### The build without TLS

`scripts/check.sh` runs `cargo clippy --no-default-features` on every target and `cargo test --no-default-features --test compare --test send without_tls`. The tests prove that this build rejects `https://` in `--imbh-url` and `--url`, and `--imbh-ca-file`, with exit code 2 and says that it has no TLS support. The other contract tests use `http://` and run in the default build only.

### The Kubernetes mode

`scripts/check.sh` runs `cargo clippy` and `cargo test` once more with `--features kubernetes`. `tests/cluster.rs` compiles only in that build. It serves the Deployment and the ReplicaSet list from a fake API server on `http://127.0.0.1`, named in a kubeconfig that the test writes with a token user. It proves the joined report and its schema, that the command sends exactly two GET requests, `REVGATE_CLUSTER`, `--kube-context`, exit code 7 for a missing Deployment, a forbidden list, a malformed ReplicaSet, and an unreachable server, and that an API server that never answers and a credential plugin that never ends both stop within `--timeout`. `mod compare` proves that `compare --cluster` judges the revisions of the rollout in progress, the choice of the baseline, `cluster_failed` before any query for a finished rollout, a Deployment without a ReplicaSet of its revision, and one without a revision number, that given revisions win, and the text lines. `mod gate` proves that `gate` resumes on `pass` and undoes on `regression` with one `PUT` that carries the template of the baseline without its hash label, `spec.paused: false`, and the `resourceVersion` it read, that `inconclusive` and `--dry-run` write nothing, that a changed `metadata.generation` or a refused `PUT` is `cluster_failed`, that a finished rollout sends no request, and the `gate` line of the text.

`tests/revisions.rs` runs in both builds. `without_the_cluster_mode_no_command_connects_to_the_kubernetes_api` points a kubeconfig and `KUBERNETES_SERVICE_HOST` at a listener that counts connections, runs every command without the mode and with `REVGATE_CLUSTER` set to `0`, `false`, and the empty string, and requires zero connections. In the build without the feature, `without_kubernetes_support_the_cluster_mode_is_an_argument_error_with_exit_2` proves that `--cluster` and `REVGATE_CLUSTER=1` are argument errors that read neither IMBH nor the cluster. `run_with_env` removes `REVGATE_CLUSTER` and the in-cluster variables and points `KUBECONFIG` at a missing file, so no test reads the kubeconfig of the machine that runs it.

The fake proves the contract of the CLI and how `kube` behaves. The journeys `kind-revisions-cluster`, `kind-compare-cluster`, and `kind-compare-cluster-finished` of `scripts/verify-kind` prove the ReplicaSet values and the choice of the revisions against a real API server, and `kind-gate-rbac`, `kind-gate-dry-run`, `kind-gate-undo`, and `kind-gate-resume` prove that `gate` resumes and undoes a real rollout with the narrow Role and that `--dry-run` changes nothing.

### Real `imbhd`

`scripts/verify all` starts `imbhd` 0.9.0 in Docker, sends spans over OTLP/HTTP, and runs the built CLI. It proves the SQL and the row parser against the server. It also starts `nginx:1.31.10-alpine-slim` on the same Docker network as a proxy that terminates TLS in front of `imbhd`, with a CA and a server certificate that `openssl` creates for the run. The journey `tls-private-ca` proves a `pass` through the proxy with `--imbh-ca-file`, and `tls-untrusted-ca` proves exit code 4 without it. The last journeys start `scripts/kind-traffic.py app`, a stand-in app on the host that answers as two revisions and posts the SERVER span of each request to `imbhd`, and prove that `send` and then `compare` judge a run without any other sender, and that the counts of `send` match the spans that `imbhd` stored. The commands work with OpenSSL 3 on the Ubuntu runner and with LibreSSL 3.3.6, the `openssl` of macOS. [The design](design.md#what-scriptsverify-all-confirms-against-a-real-imbhd) lists the facts it confirmed. Each `text-` journey runs one command with `--output json` and `--output text` against the real servers, and `scripts/check-text.py values` checks every value of the text against the JSON, that the text holds no hidden character, and that the next command it prints runs. The `compare-routes-` journeys judge two and three routes of one run on both stores: one regressed route of two with exit code 1 and its name, a route without spans next to one with them, a regression over an inconclusive route, a route with a quote and backslashes, and one of the routes alone in the report of one route. `text-compare-routes` checks the text of three routes with `scripts/check-text.py`, which checks each block of a route as the text of one. The `terminal-` journeys run `compare` and a trace with hostile text on a pseudo-terminal and check the color, `NO_COLOR`, `TERM=dumb`, and the order of stderr and stdout.

The same script starts `clickhouse/clickhouse-server:26.10.12.13-alpine` and `otel/opentelemetry-collector-contrib:0.165.0` with the `clickhouse` exporter. Every span goes over OTLP/HTTP to both `imbhd` and the Collector, never by `INSERT`, and the script waits until ClickHouse holds as many rows as `imbhd`. Each journey of `compare`, `revisions`, `doctor`, and `trace` then runs a second time with `--store clickhouse` as a `clickhouse-` journey, with a read-only user whose password the script creates. That journey passes when the exit code and the stdout are byte for byte those of `imbhd`, or, for a query failure, when the error starts with `ClickHouse` and holds the text that the journey wants. The ClickHouse journeys also prove TLS through the proxy with `--clickhouse-ca-file`, another database and table, an unknown table, a wrong password, a route with a quote and backslashes, and `send` and then `compare`, and the last one searches the evidence for every password. [The design](design.md#what-scriptsverify-all-confirms-against-a-real-clickhouse) lists the facts they confirmed.

The script also starts `grafana/tempo:3.1.1`, and the Collector exports every span to it as well, with the limit of live traces raised. The script waits until a `count_over_time()` query of Tempo counts as many spans as `imbhd` holds. Each journey then runs a third time with `--store tempo` as a `tempo-` journey, which passes as a `clickhouse-` journey does. `tempo_differs` names the two journeys where Tempo answers otherwise, a status recorded as a string and `doctor` past 10000 spans, and the result that each must give. [The design](design.md#what-scriptsverify-all-confirms-against-a-real-tempo) lists the facts they confirmed.

### Reproduction on kind

`scripts/verify-kind all` deploys the sample app and `imbhd` on a kind cluster and runs the CLI during real rollouts. It proves that the spans of a real Deployment carry the revision and that the tallies match what a client sent. The default PR and Action jobs run without the Java image. Run `scripts/verify-kind collector` separately or dispatch the **Java and Collector integration** workflow from GitHub Actions. This suite creates its own cluster named `revgate-kind-collector`, skips Argo Rollouts and deletes the cluster after the test. Run it after the Rust suite or assign distinct host ports. It deploys the Collector and the Spring Boot app of `deploy/kind/collector.yaml`, and the journey `kind-collector` proves that the `k8s_attributes` and `transform` processors give an app with no OpenTelemetry code every attribute that `compare` and `doctor` read. The `kind-example-` journeys run `examples/rollout/deployment.sh` as it is written, with the `kubectl` and `jq` of the host, and the `kind-argo-rollouts-` journeys run the analysis Job of `examples/rollout/argo-rollouts` on Argo Rollouts v1.10.2. [The design](design.md#reproduction-test) describes the journeys, and [Gate a rollout](rollouts.md) what the example journeys check.

### GitHub Action

`scripts/check-action.py` runs `action/install.sh` and `action/compare.py`, the two steps of `action.yml`, as the runner would: with the inputs in the environment, a `GITHUB_OUTPUT` file, a fake `imbhd`, and release archives on `file://` URLs with a fake `uname` for each platform. It reads the log as the runner does and fails when the text of a store or a route issues a workflow command. It cannot run the action on a runner, so the `action` job of CI uses it with `uses: ./` on the kind reproduction and checks the outcome and the outputs of each use. `scripts/verify-kind action-runs` makes the runs that the job judges. [The design](design.md#the-github-action) lists what both check.

## Mixed route snapshot measurement

For #113, compare a source build at `865e991` with the exact method and path selectors. Use local Prometheus 3.16.0 and ClickHouse 26.10.12.13, the same debug build profile and the same synthetic samples. No production traffic or credentials are needed.

1. Use GET /checkout and POST /checkout/submit with one Pod per revision, 10,000 requests each per route, 16 UTC minute snapshots, both status groups and classic histogram boundaries of 100 ms, 101 ms and +Inf. Require both p95 and p99 at 10%. All eligible observations fall in (100, 101] ms.
2. Add 2,500 GET /checkout/submit counters and 2,500 GET /checkout/N counters with distinct unrelated Pod UIDs. Check the uncompressed response size and one HTTP request through a local proxy. For timing, connect directly, warm up once and measure 30 CLI invocations via macOS `/usr/bin/time -l`. Report nearest-rank wall time p95 and maximum peak resident bytes.
3. Test separate fixtures with an unexpected Pod on a selected pair (exit 4), a missing point, reset and shifted timestamp (each exit 3) and a 10 percentage point error increase (exit 1). Confirm identical decisions and compare JSON after removing source identifiers on successful queries.

| Source and workload | Response bytes before → after | CLI p95 ms before → after | Peak RSS bytes before → after |
| --- | ---: | ---: | ---: |
| Prometheus, 5,000 unrelated | 1,264,596 → 20,706 | 54.46 → 11.91 | 12,894,208 → 8,552,448 |
| Prometheus, no unrelated | 20,666 → 20,666 | 11.56 → 12.33 | 8,568,832 → 8,552,448 |
| ClickHouse, 5,000 unrelated | 37,623 → 37,622 | 15.48 → 15.95 | 8,585,216 → 8,519,680 |
| ClickHouse, no unrelated | 37,581 → 37,581 | 18.06 → 16.50 | 8,634,368 → 8,568,832 |

ClickHouse already filtered exact pairs in SQL. Its response includes variable query statistics. The mixed Prometheus subquery can cost more on small inputs. These local observations measure client cost for this fixture and give no guarantee about server CPU or production latency.

## What CI runs

`scripts/ci-changes.sh` reads the files that a pull request changes. A pull request that changes only documentation skips the real `imbhd`, kind, action, and mutation jobs. Pushes to `main` retain the integration jobs. The [mutation plan](#mutation-tests) independently selects the mutation scope.

The `ci` job waits for every other job and fails when one of them failed or was cancelled. It is the only required check of `main`, because GitHub reports a skipped matrix job under a name without its matrix value, and a required check with the full name would never arrive.

While the repository is private, the macOS check runs only on a push to `main`, because a private repository pays ten times the Linux rate for a macOS minute. A public repository runs it on every pull request.

`scripts/ci-install.sh` downloads actionlint, cargo-deny, cargo-mutants, kind, and zizmor as release archives or binaries and checks the SHA-256 of each. To change a version, change its URL and its hash there.

## Where a new test goes

| The change | The first test |
| --- | --- |
| A verdict rule | A unit test in `src/verdict.rs`, and a property if the rule holds for a range of counts. |
| A rule of a domain type | A property in `src/domain.rs`. |
| A check of `doctor` | A unit test and a property in `src/diagnosis.rs`, a contract test in `tests/doctor.rs`, and a journey in `scripts/verify`. |
| A field or a status in the output | A property in `src/report.rs`, a contract test in the file of the command in `tests/`, and the schema of the command. |
| An argument | A contract test in the file of the command in `tests/` that runs the binary with it. |
| A bound or a text rule of `trace` | A unit test or a property in `src/trace.rs`. |
| Polling, the timeout, or the HTTP call | A contract test in `tests/compare.rs` with a fake `imbhd`. |
| The report of several routes | A property in `src/report.rs`, a contract test in `mod several_routes` of `tests/compare.rs`, and a `compare-routes-` journey. The golden tests of `mod one_route` must keep passing unchanged. |
| TLS or the CA file | A contract test in `mod over_tls` of `tests/compare.rs`, and a journey in `scripts/verify`. |
| The SQL, the TraceQL, or row parsing | A property in `src/imbh.rs` or `src/clickhouse.rs`, a unit test in `src/tempo.rs`, a contract test in `tests/clickhouse.rs` or `tests/tempo.rs` for the request, and a journey in `scripts/verify`, which runs it on every store. |
| The Kubernetes mode | A unit test or a property of `replica_set_revisions` in `src/cluster.rs` or of `ClusterView::join` or `Rollout` in `src/domain.rs`, a contract test in `tests/cluster.rs` with the fake API server, and the journeys `kind-revisions-cluster` and `kind-compare-cluster`. |

## Test review before a release

A release ends with a review of the tests that it adds or changes. A passing suite proves the code only as far as its tests are right, and a wrong test passes as quietly as a right one. The review is the last step before the release pull request merges.

`scripts/tests-since.sh v<previous version>` lists what to read: the tests and the journeys added, those removed or renamed, the changes to the mutant exclusions, and the test files with changed lines.

Read each added or changed test and each journey, and answer these questions:

- **Can it fail?** Break the behavior that the test names and run the test. A test that still passes proves nothing. `scripts/mutants.sh` answers this for the Rust tests. For a journey, check that the text it searches for appears only in the right result.
- **Does it check what its name says?** The assertion must cover the behavior in the name, and no less.
- **Is the expected value independent of the code under test?** An expected value computed by the function under test, or by a copy of its logic, agrees with a wrong result.
- **Does it check what a user observes?** Exit code, stdout, stderr, and the schema, and not the internals.
- **Does it depend on timing or on the load of the machine?** A time limit in a test needs a margin and a reason.
- **Was a test weakened?** Read each removed or renamed test and each assertion that became looser. The behavior it covered must be covered elsewhere, or the removal must follow a decision that the changelog records.
- **Is each excluded mutant still equivalent or out of reach?** Check each entry of `.cargo/mutants.toml` against [Excluded mutants](#excluded-mutants).
- **Does each new behavior of the changelog have a test and, when it reaches a store, a journey?**

Write the result in the description of the release pull request: the number of tests and journeys read, each defect found, and how it was fixed. A defect blocks the release.

## Excluded mutants

`.cargo/mutants.toml` excludes four mutants.

| Mutant | Why it is excluded |
| --- | --- |
| `src/store.rs`: replace `<` with `<=` in `poll_until` | The loop condition `Instant::now() + interval < deadline` and its `<=` form differ only when the sum equals the deadline to the nanosecond, which no test can arrange. The `<=` form then sleeps once more, finds no time left, and ends with the same observation. |
| `src/store.rs`: replace `CaCertificates::read` with `Ok(Default::default())`, and `CaCertificates::trust` with `Default::default()` | The `read` and `trust` of the build without TLS are code that the default build does not compile, so no test of the default build reaches them. The build without TLS rejects both mutants, because `CaCertificates` is an empty enum there, and neither it nor `ConfigBuilder<AgentScope>` implements `Default`. The patterns also match `read` and `trust` of the default build, whose same mutants are unviable for the same reason. |
| `src/target.rs`: replace `\|` with `^` in `trace_context` | The two halves of the trace ID are a `u64` shifted 64 bits left and a `u64`, so no bit is set in both. Exclusive or and inclusive or then give the same number for every input. |

## Limits

These are known gaps. The tests do not cover them, and the code does not handle them.

- `delta_pp` in the report is an `f64`. The property tests show that it is exact for a whole number of points with up to 100000 spans per revision, and that its sign is right for any `u64` counts. They do not bound its rounding error for larger counts. [The design](design.md#the-verdict) explains why the verdict does not depend on it.
- `resolution_pp` and `interval_pp` are `f64` values. A property shows that `interval_pp` agrees with the exact warning when the allowance is more than 10^-9 points from an end. Closer to an end the shown interval can disagree with the warning, which itself is exact.
- The table of request counts in `docs/usage.md` holds for a candidate with the same rate as the baseline. A test checks each answer and a window of counts above it, 3000 counts at a rate of 0.1% or less and 60 at 5%, not every larger count.
- Without `--rate-from metrics` or `--live`, a collector that samples traces makes the counts wrong. The journeys cover a sampler that keeps one in ten successful spans, with and without the metrics, and no other sampler. [The design](design.md#production-sampling) explains why.

## Offline reporter distribution

The [companion](../report/README.md) has its own manifest and lockfile. The following measurements used macOS arm64, rustc 1.100.0, cached registry sources, offline Cargo and two empty target directories per package. The baseline is the #128 tree before removing the example from the archive. Each pair follows build order.

| Package | Normal dependencies | Compressed crate (bytes) | Release binary (bytes) | Cold seconds | Peak RSS (bytes) |
| --- | ---: | ---: | ---: | --- | --- |
| Before separation | 44 | 339300 | 7282176 | 20.29 / 27.39 | 814858240 / 808419328 |
| Default | 44 | 322119 | 7282176 | 24.41 / 21.39 | 794099712 / 795607040 |
| Optional companion | 7 | 21325 | 800656 | 2.40 / 2.36 | 292651008 / 292503552 |

The normal dependency lists and both gate binary sizes match. The old example was already outside the gate executable. Removing the example, its logo and the integration target importing it saved 17181 archive bytes. That test still runs from the checkout. The first default build took longer and the second was faster than the corresponding baseline. The overlapping ranges and unchanged gate sources give no evidence of a repeatable speed change. Installing the companion adds its own binary and build cost.

To repeat, run these commands in the root of each checkout and in `report/` for the companion. Set `bin` to the package name. Count distinct name/version pairs excluding the root. Use a clean checkout, record the archive size from `target/package` and inspect its file list.

```sh
cargo tree --locked --edges normal --prefix none --format '{p}'
cargo package --locked --no-verify
cargo package --locked --list
for trial in 1 2; do
  target=$(mktemp -d)
  CARGO_TARGET_DIR="$target" CARGO_NET_OFFLINE=true /usr/bin/time -l cargo build --release --locked --bin "$bin"
  wc -c "$target/release/$bin"
done
```

Unpack the default crate outside the checkout. Run `cargo install --locked --path . --root "$destination"`, `cargo build --locked --release --lib` and `"$destination/bin/revgate" schema pipeline`. The companion is absent from this tree. In a checkout, run `scripts/check-report.sh` to compare the bundled schema, logo and licenses with their originals, check package exclusions and render the v0.6.0 and v0.7.0 fixtures offline.

See the [optional evidence reader study](reader-study.md) for coverage faults and local cost measurements.

See [compatibility and release proof](compatibility.md) for upgrade, rollback and performance checks.
