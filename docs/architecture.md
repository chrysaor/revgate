# Architecture

This document explains how the code of `revgate` is organized and why. [The design](design.md) covers what the CLI does.

## The choice

`revgate` uses a functional core and an imperative shell. The core decides. The shell talks to the outside world. Three smaller rules complete the structure:

- The shell turns outside data into typed values once, at the place where the data enters.
- `main` is thin, and the logic lives in the library crate.
- The command line follows the Command Line Interface Guidelines.

## The candidates

| Candidate | What it asks for | Verdict |
| --- | --- | --- |
| Clean architecture and onion architecture | Four layers, a use-case object per action, and an interface for every dependency that points outward. | Rejected. One command and one data source do not fill four layers. Each layer would hold one type that forwards to the next. |
| Hexagonal architecture, also named ports and adapters | A trait for every outside system, and a struct that implements the trait for each technology. | Adopted for the trace store only, once it had two implementations. A trait with one implementation adds a name and removes nothing. See [When a port arrives](#when-a-port-arrives). |
| Functional core, imperative shell | Pure functions take data and return data. A thin shell does the I/O and calls them. | Adopted. The verdict is a function of counts, so the split is natural. |
| Thin `main` and a library crate | `main` parses, calls the library, and exits. Tests reach the logic through the library. | Adopted. The Rust book recommends this for every binary. |
| Parse, don't validate | A boundary turns raw input into a type that cannot hold a bad value. Code past the boundary does not check again. | Adopted. Argument values reach SQL, so the types are also the injection defense. |
| Command Line Interface Guidelines | Data on stdout, logs on stderr, documented exit codes, no prompt. | Adopted for the outside contract. |

Hexagonal architecture and a functional core share one instinct, which is to keep the domain apart from I/O. The functional core gets there with plain functions and data. Hexagonal architecture adds traits so that an adapter can be swapped. In `revgate` the only thing to swap is the store of spans, imbhd or ClickHouse, so it is the only trait.

## The map

```text
              shell                                core
  ┌───────────────────────────┐        ┌───────────────────────────────┐
  │ cli.rs    arguments  ─────┼──────▶ │ domain.rs   typed values,     │
  │ store.rs  the port, poll  │        │             revision summary  │
  │ rows.rs   rows to spans ──┼──────▶ │ verdict.rs  the decision      │
  │ imbh.rs   imbhd SQL       │        │ diagnosis.rs  span checks     │
  │ clickhouse.rs  ClickHouse │        │ report.rs   JSON, codes       │
  │ tempo.rs  Tempo TraceQL   │        │ report/text.rs  text          │
  │ cluster.rs  Kubernetes API┼──────▶ │ trace.rs    bounded trace     │
  │ target.rs the app, threads┼──────▶ │ send.rs     response tally    │
  │ main.rs   stdout, exit    ┼──────▶ │                               │
  └───────────────────────────┘        └───────────────────────────────┘
```

| Module | Side | Owns |
| --- | --- | --- |
| `src/domain.rs` | Core | The types: `Revision`, `RunId`, `Route`, `Routes`, `Identifier`, `ServerSpan`, `RoutedSpan`, `RevisionTally`, `Observation`, `RouteObservation`, `StartTime`, `TimedSpan`, `RevisionSummary`, `ReplicaSetState`, `ClusterRevision`, `ClusterView`. Their constructors reject bad values. `RevisionSummary::from_spans` tallies spans per revision and orders the revisions. `ClusterView::join` gives each summary its ReplicaSet and lists the ReplicaSets that no span names. |
| `src/verdict.rs` | Core | `judge`, which turns two tallies into a `Verdict` with the resolution, the interval, and the warnings of a compared run, and `evidence`. |
| `src/diagnosis.rs` | Core | `ObservedSpan`, which keeps a missing or malformed value of a span as an observation, the four rules of `Check`, and `Diagnosis::of`, which counts the spans that break each rule and names their first trace IDs. |
| `src/report.rs` | Core | The JSON object for each status of each command and the one mapping from status to exit code. |
| `src/report/text.rs` | Core | `render`, which turns a `Report` into the text for a person: tables with a fixed layout, the trace tree, the color codes when asked, the next commands with shell quoting, and the cleaning of every value with the rule of `src/trace.rs`. It reads the same typed outputs that `serde` serializes, and imports only `report`, `domain`, and `trace::clean`. |
| `src/trace.rs` | Core | `TraceSpan`, `TraceView`, and the bounds of `trace`. `TraceView::from_spans` orders the spans, keeps the failing spans first when there are too many, and cuts and cleans the text that the app wrote. |
| `src/send.rs` | Core | `Outcome`, what one request of `send` got back, and `SendTally::of`, which counts the responses of each revision with the evidence rule of `compare`. |
| `src/mcp.rs` | Core | Built only with the `mcp` feature. `Server::receive`, which reads one JSON-RPC message and decides the reply, or the command line of a tool call, and `answer`, which turns the `Report` of a call into its result. It reads no stdin and runs no command. |
| `src/cli.rs` | Shell | The clap definitions. It parses every argument into a domain type, and `CompletionShell::script` generates the completion script of a shell from the same definitions with `clap_complete`. |
| `src/store.rs` | Shell | The port: the four queries, `SpanQuery`, `RevisionQuery`, `DoctorQuery`, and `TraceQuery`, and the `TraceStore` trait that answers them with typed spans. Also what the stores share: the HTTP agent and its TLS settings, the CA file of `--imbh-ca-file`, `--clickhouse-ca-file`, and `--tempo-ca-file`, the POST and the GET that read a 2xx body up to 256 MiB, the polling loop, the single queries of `revisions`, `doctor`, and `trace`, and the clock. |
| `src/rows.rs` | Shell | The rows that every store answers with and the parsers that turn them into `ServerSpan`, `TimedSpan`, `ObservedSpan`, and `TraceSpan`, keeping one row per `(trace_id, span_id)`. |
| `src/imbh.rs` | Shell | The imbhd adapter: the SQL text of every query for `imbhd`, `POST /api/query`, and its JSON array of rows. |
| `src/tempo.rs` | Shell | The Tempo adapter: the TraceQL search of `compare`, `revisions`, and `doctor` with every value a quoted string, the window of each search, the `--tempo-url` rule, the search answer and the trace answer turned into the rows of `rows.rs`, and the rule that an answer Tempo may have cut is an error. |
| `src/clickhouse.rs` | Shell | The ClickHouse adapter: the SQL text of every query for the table of the Collector `clickhouse` exporter, the query parameters that carry every value, the `--clickhouse-url` rule, the user and password from the environment, and the `FORMAT JSON` answer. |
| `src/prometheus.rs` | Shell | Reads one Prometheus counter matrix. |
| `src/aligned.rs` | Shell | Validates the expected pod sets and checks per-series coverage from ClickHouse or Prometheus before the domain combines the counts. |
| `src/cluster.rs` | Shell | Built only with the `kubernetes` feature. The kubeconfig or in-cluster configuration, the two GET requests of the Kubernetes mode, the one `PUT` of `gate` and `changed`, which writes its change into the Deployment, their timeout, and `replica_set_revisions`, which turns the Deployment and its ReplicaSets into `ClusterRevision` values. |
| `src/target.rs` | Shell | The boundary to the app under test: the URL and header parsers of `send`, the `traceparent` of each request, the worker threads, the HTTP call, and the reading of the status and the `x-revgate-revision` header. |
| `src/main.rs` | Shell | The wiring: parse, open the store that `--store` names, poll or query or send, judge or summarize, report, write, exit. |

One run moves data in one direction. `compare`:

```text
arguments ─▶ CompareArgs ─▶ SpanQuery ─▶ rows ─▶ Vec<RoutedSpan> ─▶ RouteObservation ─▶ RouteVerdict ─▶ Report ─▶ stdout, exit code
  cli.rs       cli.rs        store.rs   a store     rows.rs           domain.rs          verdict.rs      report.rs    main.rs
```

`mcp` loops over the lines of stdin in `main.rs`. Each line goes to `Server::receive` in `mcp.rs`, and a tool call comes back as a command line that `cli.rs` parses with the same clap definition as the process arguments, with the store of the server in place of any store flag. `main.rs` runs the command as the process would and hands its `Report` to `mcp::answer`:

```text
stdin line ─▶ Server::receive ─▶ Call { argv } ─▶ Command ─▶ compare, revisions, doctor, trace ─▶ Report ─▶ mcp::answer ─▶ stdout line
  main.rs         mcp.rs            mcp.rs        cli.rs           main.rs                        report.rs     mcp.rs        main.rs
```

The store is `imbh.rs`, `clickhouse.rs`, or `tempo.rs`. Each turns the query into its own SQL or TraceQL, sends it, and hands the rows of its answer to the parsers in `rows.rs`. The other commands follow the same path.

`--route` becomes `Routes`, 1 to 32 distinct routes, in `cli.rs`. One query reads them all, and each row carries its route, so a `RoutedSpan` is a `ServerSpan` and the route it belongs to. `RouteObservation::of_routes` splits the spans into one `Observation` per route, `judge_routes` judges each with `judge`, and `report::compare` writes the report of the one route, or the `routes` report with the status of `verdict::worst`. The rule of each verdict does not know that other routes exist.

`revisions`:

```text
arguments ─▶ RevisionsArgs ─▶ RevisionQuery ─▶ rows ─▶ Vec<TimedSpan> ─▶ Vec<RevisionSummary> ─▶ Report ─▶ stdout, exit code
  cli.rs        cli.rs           store.rs     a store     rows.rs             domain.rs           report.rs    main.rs
```

`revisions --cluster` adds a second read after the query. A failed query stops the command before the cluster is read:

```text
RevisionsArgs ─▶ Deployment, ReplicaSetList ─▶ Vec<ClusterRevision> ─▶ ClusterView ─▶ Report
   cli.rs           Kubernetes API              cluster.rs              domain.rs    report.rs
```

`doctor`:

```text
arguments ─▶ DoctorArgs ─▶ DoctorQuery ─▶ rows ─▶ ObservedSpans ─▶ Diagnosis ─▶ Report ─▶ stdout, exit code
  cli.rs       cli.rs        store.rs   a store    rows.rs        diagnosis.rs  report.rs    main.rs
```

`doctor` reads values that `compare` rejects, so its rows do not become `ServerSpan`. `ObservedSpan` holds a `Revision` and an `HttpStatus` when the row has a valid one and `None` when it does not, and the rules in `diagnosis.rs` read those options. The rules are the same domain types that the arguments and the rows of `compare` parse into, so the two commands cannot disagree about what a valid revision or status is.

The parsers in `rows.rs` share one function that keeps one row per `(trace_id, span_id)` and fails on rows of one span that differ. Dropping a resent row and rejecting a conflicting one are part of reading untrusted rows, so they stay at the boundary, once for every command and every store. Grouping, counting, and ordering are decisions about typed spans, so they are in the core.

`trace`:

```text
arguments ─▶ TraceArgs ─▶ TraceQuery ─▶ rows ─▶ Vec<TraceSpan> ─▶ TraceView ─▶ Report ─▶ stdout, exit code
  cli.rs       cli.rs       store.rs   a store     rows.rs         trace.rs    report.rs    main.rs
```

`send`:

```text
arguments ─▶ SendArgs ─▶ Plan ─▶ requests ─▶ Vec<Outcome> ─▶ SendTally ─▶ Report ─▶ stdout, exit code
  cli.rs      cli.rs   target.rs   the app     target.rs      send.rs    report.rs    main.rs
```

`schema` and `completions` read nothing. `main.rs` writes the text of a schema from `report.rs`, or the script that `cli.rs` generates from `Cli::command()`, to stdout.

`send` reads the app under test, not a trace store, so it has its own boundary module. A response becomes an `Outcome` in `target.rs`: an `Answer` with a status that `HttpStatus` accepts and a revision that `Revision` accepts, or the error that stopped it. The workers each keep their own list of outcomes, and `target::send` merges them in sending order, so the core never sees a thread.

## The rules

`scripts/check-architecture.sh` enforces the first four rules and rule 4 of `report::text`. It runs in `scripts/check.sh` and in CI.

1. The core does not import the shell. `domain`, `verdict`, `diagnosis`, `report`, `report::text`, `trace`, and `send` never name `crate::cli`, `crate::store`, `crate::rows`, `crate::imbh`, `crate::clickhouse`, `crate::tempo`, `crate::cluster`, or `crate::target`.
2. The core does no I/O. It uses no `clap`, no `ureq`, no `kube`, no `k8s_openapi`, no `tokio`, no clock, no thread, no file, no environment variable, and no print macro.
3. `domain` imports no other module of the crate.
4. `verdict`, `diagnosis`, and `trace` import only `domain`. `send` imports only `domain` and `verdict`, whose `Evidence` and bound it shares with `compare`. Outside its tests, `report::text` reads only `report`, `domain`, and `trace::clean`, so the text cannot reach a value that the JSON does not have.
5. Raw data becomes a typed value at one place per boundary. Arguments become types in `cli.rs`. The parser of `--imbh-ca-file` and `--clickhouse-ca-file` is `store::CaCertificates::read`, because the certificates it returns are a `ureq` type, and `cli.rs` calls it as the parser of the flag. `--clickhouse-url` becomes `clickhouse::Url` and `--tempo-url` becomes `tempo::Url`, whose errors never repeat the value, and the two credential variables become `clickhouse::Login` in `Cli::parse_args`, only when `--store clickhouse` is chosen. The URL and the headers of `send` become `target::Url` and `target::Header` in their parsers, which `cli.rs` calls, because they hold `ureq` types. A response becomes an `Outcome` in `target.rs`. Rows become `RoutedSpan` in `rows::spans`, `TimedSpan` in `rows::timed_spans`, `ObservedSpan` in `rows::observed_spans`, and `TraceSpan` in `rows::trace_spans`. The `parse_*` functions of `imbh.rs`, `clickhouse.rs`, and `tempo.rs` only take the rows out of the answer of their store and call these. The Deployment and its ReplicaSets become `ClusterRevision` in `cluster::replica_set_revisions`, a pure function of the `k8s-openapi` types that unit tests and properties call without a server. Code past those places trusts its types.
6. A rule about the verdict is a pure function with a unit test. A fact about `imbhd` lives in `imbh.rs`, a fact about ClickHouse in `clickhouse.rs`, a fact about Tempo in `tempo.rs`, and `scripts/verify all` proves all three.
7. Every decision has one home. The mapping from status to exit code is in `report.rs` only. The text of a report is in `report/text.rs` only, and the choice between text and JSON is `OutputFormat::rendering` in `cli.rs`, from whether stdout is a terminal and whether `NO_COLOR` and `TERM` allow color, which `main.rs` reads. The SQL text for a store is in the module of that store only. What a column means is in `rows.rs` only.

The polling loop is in the shell, but its question, "are there enough spans?", is `Observation::is_sufficient` in the core, asked of the observation of each route. The loop only asks the question, waits, and watches the clock.

## How to add things

- **A new verdict rule.** Add a unit test in `src/verdict.rs`, then change `judge`. Touch no shell module.
- **A new field in the output.** Change `report.rs`, the schema of the command, `report/text.rs` when a person needs the value, and `docs/design.md` together.
- **A new argument.** Add the type to `domain.rs` if the value has rules, and the flag to `cli.rs`.
- **A new trace store.** Add a shell module that implements `TraceStore`: SQL or a request for each of the four queries that selects the columns of `rows.rs` with the same meaning, and a function that takes the rows out of its answer. Add a value to `StoreKind` and a branch to `open` in `main.rs`. Prove the meaning of each column against the real store in `scripts/verify all`, as the `clickhouse-` journeys do.
- **A new command.** Add the subcommand to `cli.rs`, a pure function for its decision, a report function and a schema, and a branch in `main.rs`. `revisions` and `doctor` followed these steps. They read IMBH and call no Kubernetes API, so they needed no new shell module. The Kubernetes mode of `revisions` reaches a second system, so it added `cluster.rs` behind a cargo feature. `doctor` added a core module, `diagnosis.rs`, because its rules are a decision of their own. `send` reaches another outside system, the app under test, so it added a shell module, `target.rs`, next to the core module `send.rs`.

## When a port arrives

The first port arrived with ClickHouse, a second store of the same spans. It is `store::TraceStore`, and `imbh::Client` and `clickhouse::Client` are its two implementations.

The port sits at the level of typed spans, not of `Observation`, because the second source serves all four commands, not only `compare`. A trait that returned an `Observation` would leave `revisions`, `doctor`, and `trace` without a store. The line between the stores is the rows: each store selects the same columns with the same meaning, so `rows.rs` turns them into spans once, and the rule for resent and conflicting rows cannot drift between stores. What differs is only the SQL, how a request carries it, and the shape of the answer. An enum of the two clients was the alternative. It would put a `match` in each of the four queries and in `main.rs`, where the trait puts one `match` in `open`.

A production collector often drops successful traces, so `compare --rate-from metrics` counts the requests from HTTP request metrics, with the spans as evidence. The metrics come from the same `imbhd`, with one implementation, so there is no second trait. `store::poll_counted` takes the count as a function, `imbh::Client::request_counts`, and `RouteObservation::counted` replaces the counts of the spans with it. `judge` and `report` do not change. `compare --live` has no run, so it takes `store::LiveQuery`, whose window is a `domain::LiveWindow` that `cli.rs` builds from the clock of the host, and `store::poll_live` takes both the failed spans, `imbh::Client::live_spans`, and the counts, `imbh::Client::live_counts`, as functions. When a second source of metrics arrives, the functions become the port.

The Kubernetes API is not that second source. It says which ReplicaSets exist and how many of their Pods are ready, not how many requests failed, so it adds context to an `Observation` and never replaces one. `main.rs` calls `cluster::read_revisions` directly, and there is no trait for it.

## Sources

- Gary Bernhardt introduced the functional core and imperative shell in his Destroy All Software talks. [Functional Core, Imperative Shell](https://kyle.au/notes/technology/development/functional-core-imperative-shell-pattern) summarizes the pattern.
- [Hexagonal architecture in Rust](https://tuttlem.github.io/2025/08/31/hexagonal-architecture-in-rust.html) shows traits as ports and structs as adapters.
- [A todo CLI in Rust with hexagonal architecture](https://blog-8aw.pages.dev/posts/todo-cli-rust-1-hexagonal-architecture/) states the cost and the payoff for a small CLI. The payoff came when the author replaced the CLI with a TUI.
- The Rust book explains the thin `main` in [Refactoring to Improve Modularity and Error Handling](https://doc.rust-lang.org/book/ch12-03-improving-error-handling-and-modularity.html).
- [Command Line Applications in Rust](https://rust-cli.github.io/book/tutorial/testing.html) covers tests that run the built binary.
- Alexis King named the boundary rule in [Parse, don't validate](https://lexi-lambda.github.io/blog/2019/11/05/parse-don-t-validate/).
- The [Command Line Interface Guidelines](https://clig.dev/) define the stdout, stderr, and exit code conventions.

### Finite inputs

The shell in `src/input.rs` owns bounded reads, polling, the clock and snapshot publication. The core in `src/evidence.rs` receives immutable bytes and a timestamp, validates the plan and both populations, then uses the existing rate and percentile rules. Only the caller that receives a completed capture before timeout can publish a snapshot.

### Offline reports

The independent `report` package reads one saved verdict. Its shell in `report/src/main.rs` handles bounded input and publishes each requested output through a new file. The pure reader in `report/src/contract.rs` checks the structural fields consumed by the renderer and rejects duplicate keys. The view builds one set of display fields for all formats. No component imports the gate or queries a backend. `scripts/check-report.sh` checks the embedded contract and logo against their originals. The source-only Prometheus integration target imports the example renderer, so it runs in checkout CI and is excluded from the packaged targets along with that example.

## Offline policy boundary

The optional core in `src/policy.rs` accepts policy and evidence text and a supplied Unix second. It resolves exact routes and delegates rate and percentile calculations to `verdict`. The CLI reads bounded stdin through `input`. The MCP adapter receives only inline strings and an evaluation time supplied by the shell. The offline Action supplies stdin to a trusted policy-enabled executable.
