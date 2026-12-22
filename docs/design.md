# Design

Design 0.1, 2026-11-28. Updated 2026-11-29 with the results of the kind test, the `revisions`, `doctor`, and `send` commands, the Kubernetes mode, ClickHouse as a second trace store, and the text output for a person, and the GitHub Action.

This document covers what the CLI does. [The architecture](architecture.md) covers how the code is organized.

`revgate` answers one question for an agent or a CI job. Did the candidate revision of a Deployment return more HTTP 5xx responses than the baseline revision for the same test requests?

A test sends the same requests to both revisions. The sample app records an OpenTelemetry trace for every request and sends it to one `imbhd` instance, the reference server of [IMBH](https://github.com/moriyoshi/imbh). With `--store clickhouse`, the CLI reads the same spans from the ClickHouse table of the OpenTelemetry Collector `clickhouse` exporter instead, as [ClickHouse](#clickhouse) describes. The CLI reads those traces, compares the HTTP 5xx rates, and prints a verdict with the trace IDs of failed requests. The agent reads the verdict and the trace IDs to explain the result.

## Direction

Light for those who want it light, and full support for MCP clients and automated agents for those who want more.

- The default build and the default behavior stay small. `compare` reads traces from IMBH, or from ClickHouse with `--store clickhouse`, and contacts nothing else. It needs no cluster credentials. `send` is the one command that contacts the app under test, and only at the URL that the caller names.
- A capability that costs something is opt-in: a cargo feature when it adds dependencies, a flag or a separate command when it reaches another system. The Kubernetes mode, the MCP server, and any command that changes a rollout follow this rule. `completions` is the one capability with a dependency of its own that the default build holds without a feature, because it costs one crate and 3.8% of the binary, as [Default build or a feature](#default-build-or-a-feature) measures.
- An agent is a first-class user. Every command that reports a result prints one JSON object with a published schema to a program, and the same report as text to a person at a terminal, never prompts, ends within its timeout, and reports its result in the exit code. A new command must hold to the same contract. `schema` and `completions` report no result: they print a document, a JSON Schema or a shell script, and keep the rest of the contract.
- An opt-in capability adds context or convenience. It does not change what a verdict means.

## Commands

| Command | Purpose | State |
| --- | --- | --- |
| `compare` | Compare two revisions for one test run and one or more HTTP routes. | Implemented. Checked against `imbhd` 0.9.0 and against ClickHouse 26.10 with the Collector contrib 0.165.0. |
| `schema compare` | Print the JSON Schema of the `compare` output. | Implemented. |
| `revisions` | List the revisions of a Deployment from its SERVER spans, oldest first, with the requests observed for each. | Implemented. Checked against `imbhd` 0.9.0, against ClickHouse 26.10 with the Collector contrib 0.165.0, and on kind. |
| `revisions --cluster` | Add the ReplicaSet revision number, replicas, and ready replicas of each revision from the Kubernetes API. Needs the `kubernetes` feature. | Implemented. Checked with a fake API server and on kind. |
| `schema revisions` | Print the JSON Schema of the `revisions` output. | Implemented. |
| `doctor` | Check that the SERVER spans of a Deployment record what `compare` needs, and name the traces of the spans that do not. | Implemented. Checked against `imbhd` 0.9.0, against ClickHouse 26.10 with the Collector contrib 0.165.0, and on kind. |
| `schema doctor` | Print the JSON Schema of the `doctor` output. | Implemented. |
| `trace` | Print the spans and exception messages of one trace, such as a trace ID from `evidence`. | Implemented. Checked against `imbhd` 0.9.0, against ClickHouse 26.10 with the Collector contrib 0.165.0, and on kind. |
| `schema trace` | Print the JSON Schema of the `trace` output. | Implemented. |
| `gate` | Send the test requests to the rollout in progress, compare its two revisions, and resume the rollout on `pass` or undo it on `regression`. Needs the `kubernetes` feature. | Implemented. Checked with a fake API server and on kind with a Role that grants only what it needs. |
| `send` | Send requests that carry a run ID to the app under test, and count the responses of each revision. | Implemented. Checked against `imbhd` 0.9.0 with a stand-in app and on kind. |
| `schema send` | Print the JSON Schema of the `send` output. | Implemented. |
| `completions` | Print the tab completion script of bash, zsh, or fish. | Implemented. Checked in bash 3.2.57, zsh 5.9, and fish 4.6.0. |
| `mcp` | Serve `compare`, `revisions`, `doctor`, and `trace` as MCP tools over stdio, with the store that its flags name. Needs the `mcp` feature. | Implemented. Checked against `imbhd` 0.9.0 and ClickHouse 26.10, with results equal to the stdout of the CLI. |

```sh
revgate compare \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 \
	--expected-per-revision 100 --max-delta-pp 5 \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "regression",
	"expected_per_revision": 100,
	"baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0},
	"candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 10},
	"delta_pp": 10,
	"max_delta_pp": 5,
	"resolution_pp": 1,
	"interval_pp": {"low": 3.4878562749526707, "high": 16.119986862302234},
	"warnings": ["allowance_within_chance"],
	"evidence": [
		{"trace_id": "4bf92f3577b34da6a3ce929d0e0e4736", "http_status": 500}
	]
}
```

## Output contract

- The command writes one report to stdout and progress logs to stderr. The report is one JSON object, or the same report as text, as [Text for a person](#text-for-a-person) describes.
- `schema/compare.v1.json`, `schema/revisions.v1.json`, `schema/doctor.v1.json`, `schema/trace.v1.json`, and `schema/send.v1.json` are the versioned JSON Schemas of the objects of `compare`, `revisions`, `doctor`, `trace`, and `send`. `schema_version` changes when a field or a status value changes meaning.
- The command never prompts. It ends within `--timeout`, which is at most 24 hours. A longer value is an argument error.
- A duration is a whole number and one unit: `ms`, `s`, `m`, or `h`, such as `500ms` or `2m`. The CLI parses it itself. The `humantime` crate that did this before has an unmaintained advisory, RUSTSEC-2026-0542.
- `evidence` holds at most three traces, all from failed candidate requests. It is filled for every status, so a `pass` with a few failures still names them.
- `schema` and `completions` write a document, not a report, and have no status. They exit with 0 when the document is written, 2 for an argument error, and 5 when stdout cannot be written.

| Exit code | Status | Meaning |
| --- | --- | --- |
| 0 | `pass` | The 5xx rate rose by no more than `--max-delta-pp` percentage points. |
| 0 | `ok` | `revisions` read the spans, including when none matched. |
| 0 | `ok` | `doctor` found spans and every check passed. |
| 0 | `ok` | `send` got a response to every request, whatever its status. |
| 1 | `regression` | The 5xx rate rose by more than `--max-delta-pp` percentage points. |
| 1 | `checks_failed` | `doctor` found no span, or a check failed. |
| 2 | none | A required argument is missing or malformed. stdout is empty. |
| 3 | `inconclusive` | A revision has fewer spans than `--expected-per-revision`. `reason` is `insufficient_spans`, and the object reports expected and observed counts. |
| 4 | `query_failed` | The request to the trace store failed or the response could not be read. |
| 5 | none | revgate could not encode or write its report. |
| 6 | `not_found` | `trace` read no span of the trace from the trace store. |
| 7 | `cluster_failed` | `revisions --cluster` could not read the Deployment or its ReplicaSets from the Kubernetes API. |
| 8 | `incomplete` | `send` got no response to some requests, or the timeout ran out before it sent them all. |

## Text for a person

`--output auto|json|text|markdown`, or `REVGATE_OUTPUT`, chooses how `compare`, `revisions`, `doctor`, `trace`, and `send` write their report. `auto`, the default, writes text when stdout is a terminal and JSON otherwise, so a pipe, a file, a CI log, and an agent get JSON without a flag. `--output json` writes JSON to a terminal too. `--output markdown` writes the status word in bold and then the text without color in a code fence, for a CI summary or a pull request comment. A flag wins over the variable, and a value other than the four is an argument error with exit code 2.

The text is a second rendering of the same report. It shows no value that the JSON lacks, the exit code is the same, and the command still never prompts and never redraws the screen. A contract test of each command runs it on one input with `--output text` and `--output json` and checks every value that the text shows against the JSON, and the `text-` journeys of `scripts/verify` do the same against a real `imbhd` and ClickHouse.

```text
REGRESSION  the 5xx rate of the candidate rose by more than the allowance

  revision    requests  5xx    rate
  64b8d95f77       100    0   0.00%  baseline
  75bc9649b6       100   10  10.00%  candidate

  difference  +10 pp
  allowed     5 pp
  resolution  1 pp per failed request
  interval    +3.49 to +16.12 pp (95%)
  expected    100 spans per revision

  warning  the allowance is inside the interval: chance alone can decide the verdict at these counts

  evidence
    4bf92f3577b34da6a3ce929d0e0e4736  HTTP 500

next
  revgate trace 4bf92f3577b34da6a3ce929d0e0e4736 --imbh-url http://imbh:4318
```

- The first line is the status in capital letters and a sentence. `compare` puts the verdict first, then the table of both revisions, the difference, the allowance, the resolution and the interval, one line per warning that starts with the word `warning`, the reason of an `inconclusive` verdict in the first line, and the evidence. The resolution keeps two significant digits. An end of the interval is shown as the difference is, with the digits that order it against the allowance. The word `warning` is colored on a terminal, and without color it is still the first word of the line.
- `revisions` is a table, oldest first. With `--cluster` it adds the ReplicaSet revision and the ready and desired replicas, `gone` for a revision whose ReplicaSet is gone, and a `without spans` table.
- `doctor` writes one line per check with `ok` or `failed`, and under a failed check what to fix and its trace IDs.
- `trace` draws the spans as a tree by parent, each with its kind, service, duration, status, HTTP status, and revision, and its status message and exceptions under it. A span whose parent is not in the view starts a tree of its own, and a cycle of parents still draws every span once.
- `send` writes the counts, a table of the statuses of each revision, and the evidence.
- `query_failed`, `cluster_failed`, `not_found`, and `incomplete` are text too: the status, what failed, and the error.
- `schema` prints the JSON Schema whatever `--output` and stdout are, and takes no `--output`. Its output is a document for a program, a JSON Schema is already readable as it is, and a text form would be a second schema to keep in step. `completions` follows the same rule for its script, as [Shell completions](#shell-completions) describes.

### Next commands

The text ends with `next` and the commands that follow, filled with the values of this run, so a person can copy one line. The JSON has no such field: a program builds its own next call.

| After | Next |
| --- | --- |
| `compare` with evidence | `trace` of the first evidence trace |
| `compare` that is `inconclusive` | `doctor` with the same filters, before `trace` |
| `compare` of several routes | `doctor` with the first inconclusive route, then `trace` of the first evidence of the worst route |
| `revisions` with two or more revisions | `compare` with the older of the last two as the baseline and the newer as the candidate |
| `revisions` with no revision | `doctor` with the same filters |
| `doctor` that passed | `revisions` with the same filters |
| `doctor` with a failed check | `trace` of the first trace of the first failed check |
| `send` | `revisions` with the run ID |

- A next command repeats a value only when it came from the command line. A value from a `REVGATE_*` variable or a default is left out, because the shell that runs the next command has the same variables, and a variable can hold a secret. No credential is a flag: the ClickHouse user and password come only from variables, and `--header` values of `send` never reach the output.
- An `--imbh-url` with `@`, `?`, or `#` can carry a user, a password, or a token, so the next command names the flag without its value. A `--clickhouse-url` with them is already an argument error.
- A value that the command does not know is not written as a placeholder such as `<route>`, which a shell reads as a redirection that creates a file. The line below the command says `add --run-id and --route` instead. The `--expected-per-revision` of the `compare` after `revisions` is the smaller count of the two revisions, and only when `--run-id` and `--route` were given, because the count of another run or route is not the count of this one.
- Each word is quoted for a POSIX shell: a word of letters, digits, and `-_./:=@%+,` as it is, and any other word in single quotes with each `'` written as `'\''`. A property test reads every quoted word back.

### Argument errors

A missing required value keeps the message, the usage line, the exit code 2, and the empty stdout of clap, and adds a `tip:` line that names what finds the value: `revisions` for `--baseline` and `--candidate`, `revisions` or `send` for `--expected-per-revision`, `kubectl get deployments` for `--namespace` and `--deployment`, and `compare` or `doctor` for a trace ID. Two values with the same tip get it once.

### Decisions

| Question | Choice | Rejected |
| --- | --- | --- |
| Where the text comes from | `src/report/text.rs`, in the core: a pure function of the typed `Report` that `serde` serializes, the same input as the JSON, plus the values that the next commands repeat. | Rendering from a `serde_json::Value`, where a renamed field would vanish from the text without a compile error. Rendering in `main.rs`, in the shell, away from the unit tests and properties of the core. |
| Width | A fixed layout. Columns are two spaces apart and padded by character count, and nothing is cut. Every value in a column has ASCII characters by its rule: revisions, counts, rates, hexadecimal IDs, and timestamps. Text that the app wrote, which `trace` already bounds to 256 or 1024 bytes, comes last on its line, and the terminal wraps it. | Reading the terminal width, which needs an `ioctl` through `unsafe` code or a new crate, and makes the text differ between a terminal and `--output text \| less`. Cutting long values, which breaks a trace ID or a revision that a person copies into the next command. |
| Color | Only when stdout is a terminal, `NO_COLOR` is unset or empty, and `TERM` is not `dumb`. `--output text` into a pipe or a file has no color. The status word, `ok` and `failed` of `doctor`, an `error` span status, and a 5xx code are bold green, red, or yellow, with codes that the renderer writes itself. Each colored item is also a word, so the meaning never depends on color, and a reader who cannot tell red from green loses nothing. | A `--color` flag, which no use asks for yet. A color crate, a dependency for six escape codes. |
| Hidden characters | Every piece of text goes through `trace::clean` before the renderer adds a color code. A control character, which includes the escape that starts CSI and OSC sequences and the line feed, a bidirectional formatting character, or a line or paragraph separator in any value becomes U+FFFD. The only escape bytes in the output are the color codes. | Cleaning only the fields that the app wrote, which would trust every other path that a value takes, such as the error of a store that quotes its answer. |
| Progress | stderr is unchanged. revgate writes its progress lines before the report, so on a terminal they come first and in whole lines. | Hiding progress on a terminal, which would make the two renderings differ on stderr. |
| Markdown | The text in one code fence under the status word in bold. The fence is longer than every run of backticks in the text, so no value closes it, and Markdown renders nothing inside it. A property test runs it over the text of hostile spans and errors. | Markdown tables and links, which would need every value that the app or the store wrote escaped for each renderer: a span name such as `![x](https://example.com/p)` would make each reader of a pull request comment load that URL. A second layout of each command, which would double the tests of the text. |
| A report file | None. Exit code 5 means that the report was not written to stdout. A future file output, such as `--report-file`, writes JSON whatever `--output` says, because a file is read by a program. | |

## Shell completions

`revgate completions bash|zsh|fish` prints the tab completion script of the shell. [clap_complete](https://docs.rs/clap_complete/4.6.12/clap_complete/) generates it from the clap definition in `src/cli.rs`, the same definition that parses the arguments and writes `--help`, so a flag cannot be in one and missing from the other. The script completes the commands, the flags of each command, and the values of a flag or an argument that has a fixed list, such as `--store`, `--output`, `--method`, and `schema`. The README shows how to install it in each shell.

### The output

- stdout holds the script and one line feed at its end, and stderr is empty.
- `completions` takes no `--output` and ignores `REVGATE_OUTPUT` and the terminal, as `schema` does. The script is a document for a shell, not a report: it has no JSON form, no text form, and no schema, so `schema` names no `completions`.
- It exits with 0 when the script is written. A shell other than the three, no shell, two shells, and any flag other than `--help`, `--output` included, are argument errors with exit code 2 and an empty stdout. A failed write to stdout is exit code 5.
- It reads no file, no variable, and no server, so it takes no `--timeout`.
- The script completes a command named `revgate`. A binary installed under another name needs a script for that name, which this command does not write.

### What the scripts complete

These are facts of clap_complete 4.6.12, checked in bash 3.2.57, zsh 5.9, and fish 4.6.0.

- Every script also offers `--poll-interval` of `compare`, which `--help` hides. clap_complete writes every argument, hidden or not, and has no setting to leave one out. Leaving it out would need a second definition of the command line, which is the drift that generation prevents.
- The fish script completes flags and their values, but not the values of an argument without a flag: in fish, `revgate schema <Tab>` and `revgate completions <Tab>` offer file names. The fish generator supports only named options. bash and zsh complete both.
- The bash script works in bash 3.2, the bash of macOS, and in later versions.
- A value that only a trace store or a cluster knows, such as a revision, a run ID, or a trace ID, is not completed. That needs the shell to run revgate on each Tab, which the dynamic completion of clap_complete does behind its `unstable-dynamic` feature.

### Default build or a feature

The measurements were taken on 2026-12-01 in two copies of the crate that differed only in this change, on macOS 26.6 on an Apple M3 Max with rustc 1.100.0, the same way as [the TLS candidates](#why-rustls-with-ring). The build time is a clean `cargo build --release --locked`, the median of 3 runs of each copy, taken in turn, with a 1-minute load average between 12 and 15.

| Build | Crates, macOS / Linux | `Cargo.lock` entries | Binary, unstripped / stripped | Clean build, CPU / wall |
| --- | --- | --- | --- | --- |
| Before | 49 / 49 | 228 | 4,496,176 / 3,548,032 bytes | 54.9 s / 9.5 s |
| With `completions` | 50 / 50 | 229 | 4,664,864 / 3,682,384 bytes | 57.5 s / 9.3 s |

- The command adds one crate, `clap_complete` 4.6.12, whose only dependency is `clap`, which revgate already builds. Its license is `MIT OR Apache-2.0`, the license of `clap` and of revgate, so `deny.toml` does not change, and `cargo deny check` passes. It declares Rust 1.85, below the 1.95 of revgate.
- The stripped binary grows by 134,352 bytes, 3.8%. `CompletionShell::script` calls the generator of each shell by its type. Calling it through the `clap_complete::Shell` enum also linked the generators of elvish and PowerShell, which no argument reaches, and made the stripped binary 16,816 bytes larger.
- `clap_complete` compiles in 0.5 s of a clean build, in parallel with rustls and ureq and before revgate starts to compile, so the wall time does not change beyond the noise of the machine. The CPU time grows by 2.6 s, the crate and the generators that revgate compiles in.

| Option | Verdict |
| --- | --- |
| In the default build, without a feature (chosen) | The people who need completion type the commands by hand and install with `cargo install revgate` or a release archive. Both have the command, and [the usage guide](usage.md#tab-completion) gives them one way to install the script. |
| A default feature, as `tls` is | Rejected. `--no-default-features` could then leave out 134 KB, at the cost of a second build of the command line to test, a branch in `cli.rs`, and an error message for the build without the command. |
| An opt-in feature, as `kubernetes` is | Rejected. The release archives and a plain `cargo install` would lack the command, so the users it is for would have to build revgate again to get it. |
| A script per shell, written by hand | Rejected. It drifts from the flags with each change of `src/cli.rs`. |
| Scripts generated by `build.rs` and embedded as text | Rejected. `build.rs` cannot build `Cli` without compiling the modules that `src/cli.rs` imports, and the binary would carry the same text. |

[The direction](#direction) makes a capability that adds dependencies opt-in, so that the default stays small. That rule exists for costs such as the Kubernetes mode, which adds 84 crates, triples the binary, and reads credentials. `completions` adds one crate from the project of `clap`, 3.8% of the binary, and no I/O beyond stdout. A feature would cost more to maintain than it would save, so the command is in the default build.

### Release archives

The release archives carry no completion scripts. The binary in each archive prints the script of its own version, and `release.yml` does not change.

| Option | Verdict |
| --- | --- |
| No scripts in the archives (chosen) | One way to install for every user: the binary writes the script, whether it came from an archive or from `cargo install`. A package recipe runs the binary as well, as Homebrew does with `generate_completions_from_executable`. Nothing in the release workflow runs only on a tag. |
| Three scripts in each archive, written by the packed binary | Rejected. They repeat what the binary prints, a user of `cargo install` would not have them, and the step that writes them would be checked only by a run of the release workflow. |

## The verdict

The 5xx rate of a revision is `http_5xx / observed * 100`. `delta_pp` is the candidate rate minus the baseline rate. A `delta_pp` equal to `--max-delta-pp` passes.

`--max-delta-pp` is an exact decimal `m / 10^s`. It is written as digits, optionally followed by a point and 1 to 9 digits, such as `5`, `0.3`, or `2.125`. The digits without the point must fit in a `u64`. `1e2`, `+5`, `.5`, `5.`, `-0`, `NaN`, and `inf` are argument errors. The CLI does not read the allowance through `f64`: the `f64` nearest to 0.3 is below 0.3, so an increase of exactly 0.3 points would compare as above it.

The verdict uses no floating point. With `b5` failures of `bn` baseline spans and `c5` failures of `cn` candidate spans, the increase as a fraction of spans is `(c5*bn - b5*cn) / (bn*cn)`. Each product of two `u64` counts fits in `u128`. The verdict is `pass` when `c5*bn <= b5*cn`, and otherwise when `(c5*bn - b5*cn) * 10^(s+2) <= m * bn*cn`. Both sides of that comparison can need 192 bits, so `judge` multiplies a `u128` by a `u64` into a high and a low half and compares the pairs. The verdict equals exact arithmetic for every pair of `u64` counts and every allowance that the CLI accepts.

`delta_pp` and `max_delta_pp` in the report are JSON numbers, so they are `f64` values. `max_delta_pp` is the `f64` nearest to the argument. `delta_pp` is `f64(c5*bn - b5*cn) * 100 / f64(bn*cn)`. While `(c5*bn - b5*cn) * 100` and `bn*cn` are below 2^53, which holds up to about 9 million spans per revision, it is rounded once, so an increase of exactly 10 points is `10.0` and not `10.000000000000004`. The two numbers are for reading, and the verdict does not use them. An increase that is closer to the allowance than `f64` can show reports the two as equal: a baseline of 29273374 spans with 41739 failures, a candidate of 29070819 spans with 28821561 failures, and `--max-delta-pp 99` give `regression` with `delta_pp` 99.0, because the exact increase is 99 + 1/141833492845551 points.

The CLI polls until both revisions reach `--expected-per-revision` spans or the timeout expires. It never judges a revision on a partial sample, because a missing span could be a missing failure.

`--expected-per-revision` is a minimum. A revision that reports more spans is judged on every span it reports, and the rate uses the observed count. During a rollout the Service splits requests between the revisions unevenly, so the caller knows the least each revision will serve and not the exact number. In the paused rollout of the reproduction test, 200 requests split 137 to 63 on one run and 138 to 62 on another. The cost is that two test runs that share one run ID are judged as one. The caller must give each run its own run ID.

Polling stops a closing reserve before the timeout. The reserve is a tenth of `--timeout`, at most 250 ms, and leaves time to start the process, write the report, and exit. A query that would run past that point is cut off there. Without the reserve, an inconclusive run on kind with `--timeout 15s` took 15003 ms of wall time. With it, the same run took 14380 ms.

## Resolution and chance

The verdict compares the counts exactly and does not ask how far chance moves them. A run of 100 requests per revision with `--max-delta-pp 0.5` passes when the candidate fails no request and is a regression when it fails one, so a flaky test request decides it. `compare` reports what the counts can tell apart and warns when they cannot tell the allowance apart. The warnings are fields of the report. They never change the status or the exit code, so a script that reads the exit code acts as before, and one that wants enough requests can fail on a non-empty `warnings`.

The fields exist for `pass` and `regression` only. `inconclusive` judges no difference, so it has none.

- `resolution_pp` is `100 / cn`, the change of `delta_pp` that one more failed candidate span makes. The candidate is the side whose failures count against the verdict, so its count sets the step.
- `interval_pp` is the 95% Agresti-Caffo interval of the candidate rate minus the baseline rate, in points, cut to -100 and 100.
- `allowance_below_resolution` is in `warnings` when `--max-delta-pp` is below `resolution_pp`. An allowance equal to it does not warn, because one failure then still passes.
- `allowance_within_chance` is in `warnings` when the interval, cut to -100 and 100, holds a difference at most the allowance and a difference above it. An allowance at the lower end of the interval warns, because the lower end passes and the rest does not. An allowance at the upper end does not, because every difference in the interval passes. An allowance of 100 points or more never warns, because no difference is above it.

### The interval

With `b5` failures of `bn` baseline spans and `c5` of `cn` candidate spans, Agresti-Caffo adds one failure and one success to each side, `xb = b5 + 1` of `nb = bn + 2` and `xc = c5 + 1` of `nc = cn + 2`, and takes the Wald interval of the new counts:

```text
center = xc/nc - xb/nb
half   = 1.96 * sqrt(xc*(nc - xc)/nc^3 + xb*(nb - xb)/nb^3)
```

| Interval | 0 of 100 against 0 of 100 | 0 of 10000 against 0 of 10000 | What an exact warning needs | Why not |
| --- | --- | --- | --- | --- |
| Wald | 0 to 0 | 0 to 0 | One square root | A side with no failure has no variance, so the run that most needs the warning gets none. Fagerland et al. advise against it. |
| Agresti-Caffo | -2.70 to +2.70 | -0.028 to +0.028 | One square root | Chosen. |
| Newcombe hybrid score | -3.70 to +3.70 | -0.038 to +0.038 | The ends of two Wilson intervals, each the root of a quadratic, inside another square root | Fagerland et al. prefer it, but an exact comparison of its ends needs nested squaring. |
| Miettinen-Nurminen score | not computed | not computed | A root found by iteration | No closed form. |
| Agresti-Min exact unconditional | not computed | not computed | A search over a nuisance parameter | Its cost grows with the counts, and a test run has hundreds to millions of spans. |

Fagerland, Lydersen and Laake compared intervals for the difference of two independent binomial proportions and recommend Newcombe and Agresti-Caffo for samples above about 30 per group, with Agresti-Caffo slightly conservative, and advise against Wald. A test run has at least `--expected-per-revision` spans per side, usually 100 or more. Agresti-Caffo is the only recommended interval whose ends are one rational center and one square root of a rational, so the warning can be computed without rounding.

### Exact arithmetic

The allowance is `m / 10^s` points, so as a fraction of spans it is `m / D` with `D = 10^(s+2)`. `allowance_below_resolution` is `m * cn < D`, a product of two `u64` values in `u128`. `allowance_within_chance` needs the difference `A` of the center and the allowance over the common denominator `nc * nb * D`, and the variance `B` over `nc^3 * nb^3`:

```text
A = xc*nb*D - xb*nc*D - m*nc*nb
B = xc*(nc - xc)*nb^3 + xb*(nb - xb)*nc^3
warn when 625 * A^2 * nc * nb < 2401 * B * D^2, or when the two are equal and A > 0
```

`2401 / 625` is `1.96^2`. Both sides need at most 530 bits for `u64` counts and an allowance with 9 decimals, so `within_chance` multiplies in a fixed integer of nine 64-bit limbs. The comparison has no rounding. Only `resolution_pp` and `interval_pp` in the report are `f64` values, and the warnings do not read them. A property checks that `interval_pp` agrees with `allowance_within_chance` whenever the allowance is more than 10^-9 points from an end, and that `resolution_pp * cn` is 100.

### Boundaries

Each row is a unit test in `src/verdict.rs`.

| Baseline | Candidate | Allowance | Warnings |
| --- | --- | --- | --- |
| 0 of 100 | 0 of 100 | 0.5 points | both |
| 0 of 10000 | 0 of 10000 | 0.5 points | none |
| 0 of 100 | 0 of 100 | 1 point, the resolution | `allowance_within_chance` |
| 0 of 100 | 0 of 100 | 0.999999999 points | both |
| 3 of 6 | 3 of 6 | 49 points, the upper end of the interval | none |
| 3 of 6 | 3 of 6 | 48.999999999 points | `allowance_within_chance` |
| 3 of 18 | 3 of 3 | 20.8 points, the lower end of the interval | both |
| 3 of 18 | 3 of 3 | 20.799999999 points | `allowance_below_resolution` |
| 0 of 1 | 1 of 1 | 100 points | none |
| 0 of 1 | 1 of 1 | 99.999999999 points | both |

A property compares both warnings with arithmetic in `i128` on counts up to 300 and allowances with up to four decimals, and draws allowances at both ends of the interval. Another sets the warnings of a verdict to every subset and checks that the status, the exit code, and every field of the report but `warnings` stay the same.

### The table of request counts

[How many requests](usage.md#how-many-requests) gives, for a baseline rate and an allowance, the fewest requests per revision `n` at which a candidate with the same rate gets no warning, and every count above `n` gets none either. A side of `n` requests at the rate `r` has `floor(n * r)` failures, so the interval does not narrow evenly and a count can warn after a smaller one did not. A test in `src/verdict.rs` searches with `resolution`, checks a window of counts above the answer, writes the table, and fails when the README holds another one.

## Several routes

`--route` can be given up to 32 times. One query reads the spans of every route, each route gets its own verdict, and the status of the run is the worst of them.

```sh
revgate compare --namespace demo --deployment checkout --run-id smoke-42 \
	--route 'GET /checkout' --route 'POST /cart' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100
```

```json
{
	"schema_version": 1,
	"status": "regression",
	"expected_per_revision": 100,
	"max_delta_pp": 5.0,
	"routes": [
		{"route": "GET /checkout", "status": "pass", "baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0}, "candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 0}, "delta_pp": 0.0, "resolution_pp": 1.0, "interval_pp": {"low": -2.7041544834568483, "high": 2.7041544834568483}, "warnings": [], "evidence": []},
		{"route": "POST /cart", "status": "regression", "baseline": {"revision": "64b8d95f77", "observed": 100, "http_5xx": 0}, "candidate": {"revision": "75bc9649b6", "observed": 100, "http_5xx": 10}, "delta_pp": 10.0, "resolution_pp": 1.0, "interval_pp": {"low": 3.4878562749526707, "high": 16.119986862302234}, "warnings": ["allowance_within_chance"], "evidence": [{"trace_id": "05311a9517ac507d1e95b22c9f5c31d7", "http_status": 500}]}
	]
}
```

- **The status of the run** is `regression` when any route is a regression, otherwise `inconclusive` when any route is inconclusive, otherwise `pass`. The exit code is the code of that status: 1, 3, or 0. `verdict::worst` is the rule, and `Kind` orders the three kinds. A regression outranks an inconclusive route because a regression that is already measured does not become a pass when more spans of another route arrive.
- **Each route is judged alone.** An object of `routes` is the report that `compare` writes for that route alone, without `schema_version`, `expected_per_revision`, and `max_delta_pp`, which belong to the run, and with `route` first. It has its own counts, `delta_pp`, `resolution_pp`, `interval_pp`, `warnings`, `evidence`, and `reason`. The routes are in the order of the command line. A property checks that every object equals the report of its route alone.
- **`--expected-per-revision` and `--max-delta-pp`** hold for every route. A route with fewer spans is `inconclusive` with `insufficient_spans`, whatever the other routes have.
- **Polling** stops when every route has the expected spans of each revision, or at the timeout. The routes that reached the count are judged on the last answer, and only the others are inconclusive. Each query writes `revgate: query N: K of M routes have E spans of each revision` to stderr.
- **A route given twice** is an argument error with exit code 2 that names the route. Two objects of one route would be one route counted twice.
- **32 routes at most.** ClickHouse reads a query parameter of at most 128 KiB after URL encoding, the `http_max_field_value_size` of 131072 bytes, and all routes travel in one parameter. A route is at most 512 bytes. In the parameter it takes at most 1027 bytes, its bytes with a backslash before each quote and backslash, two quotes, and a comma, and URL encoding makes each byte at most 3 bytes. 32 routes take at most 98597 bytes with the brackets, and 43 can take more than 131072. ClickHouse 26.10 confirmed both ends: 32 routes of 509 quotes and three digits took 98115 bytes and passed, and 43 took 131841 bytes and failed with `Field value too long`. The SQL for `imbhd` grows by at most 1028 bytes per route, a literal with each quote doubled and a separator, and `imbhd` 0.9.0 ran a query of 64 routes and 64765 bytes.
- **A row of a route that was not asked for** fails the query with exit code 4, as a row that breaks any other rule does. The error does not repeat the name, because the name is text that the app wrote.
- **One route keeps its report.** With one `--route`, the JSON, the text, and the exit code are byte for byte those of the commit before several routes, and a golden test of each verdict in `tests/compare.rs` holds those bytes. The same tests pass against the binary of that commit. The SQL changes from `name = 'x'` to `name IN ('x')` for `imbhd` and from `{route:String}` to `{routes:Array(String)}` for ClickHouse, and the rows carry the route.

### The text

The headline counts the routes of the worst status, such as `REGRESSION  the 5xx rate of the candidate rose by more than the allowance on 1 of 3 routes`. A table of the status, the difference, and the name of each route follows, worst first and in the order of the command line within one status, so the route at fault is the first row. Then each route, worst first, is the text that `compare` writes for it alone, under `route  <name>` and indented by two spaces. `next` names `doctor` with the first inconclusive route, then `trace` of the first evidence of the worst route that has one.

### The schema

| Question | Choice | Rejected |
| --- | --- | --- |
| One route | The report of one route, unchanged. | Always `routes`, even for one route. A caller that reads `status`, `delta_pp`, or `evidence` from the top level today would find them gone. |
| Several routes | A fourth form of `schema/compare.v1.json`: `routes` with 2 to 32 objects. `schema_version` stays 1, because no field of the one-route report changes meaning, and a caller of one route never sees the new form. | `schema_version` 2 for every report, which breaks every caller for a feature that only a new caller uses. A second schema file, which a caller of `schema compare` would have to choose before it knows the command line. |
| The top level of several routes | `status`, `expected_per_revision`, and `max_delta_pp`. | Summed counts, `delta_pp`, and `evidence` at the top level. A sum of two routes is a rate of no route, and a pass of the sum can hide a regression of one route. |
| The rule of the worst status | Three `if`/`then` rules in the schema, so a validator rejects a `pass` with a `regression` route. | A rule that only the code and its tests hold. |

### What `revisions` and `doctor` take

`revisions` and `doctor` keep one optional `--route`. `revisions` without `--route` already counts every route, and `doctor` without it checks every route. A list would add a filter and no new answer.

## Tagged percentile policy

The opt-in policy evaluates both revisions from the same deduplicated run before the span observations are consumed. The expected count must match exactly on both sides and each non-5xx span must contribute one duration. A report-only check contributes diagnostics but never changes the verdict. Only required checks join the 5xx assessment in severity order.

For percentile fraction `q`, the sample floor is the smallest integer `n` with `q^n <= 0.025`, or 72 for p95 and 368 for p99. This bounds the chance of missing the upper tail for independent observations. It gives no confidence guarantee for a difference between quantiles. The nearest rank is `ceil(q n)`. Both checks reuse the exact integer comparison below. A zero baseline leaves the displayed percentage undefined.

Schema v1 adds optional `policy.percentiles` only on the new path. A legacy p95 limit paired with p99 becomes a required policy check. Legacy p95 alone retains its warning, output fields and exit behavior. The following section describes that legacy path.

## p95 latency

`--max-p95-increase-pct <pct>` adds a second check to every route: the p95 latency of the candidate may rise by at most `pct` percent of the p95 of the baseline. Without any latency flag, nothing changes: the SQL reads no duration, and the JSON, the text, and the exit code are byte for byte those of the commit before the flag. `tests/golden.rs` holds those bytes for one and several routes on both stores, and it passes against the binary of that commit too.

```json
"max_p95_increase_pct": 20.0,
"latency": {"status": "regression", "baseline_p95_ns": 95000000, "candidate_p95_ns": 114000095, "increase_pct": 20.0001},
"regressions": ["p95_latency"]
```

- **Which spans.** The p95 of a revision is over its spans without a 5xx. A failed request that returns at once would pull the p95 down and hide a slow candidate, and the 5xx rate already judges failures.
- **Which p95.** The nearest rank: the duration at rank `ceil(95 n / 100)` of the sorted durations. It is one of the measured durations, so both stores give the same p95 for the same spans, and no interpolation adds a fraction of a nanosecond.
- **Exact arithmetic.** The limit is `m / 10^s` percent, held as integers like `--max-delta-pp`. The candidate p95 `c` regressed when `c * 10^(s+2) > b * (10^(s+2) + m)` in `u128`, so an increase equal to the limit passes, as `delta_pp` equal to `--max-delta-pp` does, and a baseline p95 of 0 lets only a candidate p95 of 0 pass. `increase_pct` is for a reader and is `null` when the baseline p95 is 0.
- **When latency is judged.** Only when the 5xx rate of the route is a `pass` or a `regression`. A route with fewer spans than expected is `inconclusive` for the rate, and its report has no `latency`.
- **No p95.** A revision whose every span is a 5xx has no p95. Its `latency` is `inconclusive` with the reason `no_spans_without_5xx`, and the route is `inconclusive` unless its rate regressed.
- **The status of a route** is the worst of its two checks, by the same `verdict::worst` that orders routes: `regression` when either check regressed, otherwise `inconclusive` when the latency is, otherwise `pass`. `regressions` names the checks that regressed, `http_5xx_rate` and `p95_latency`, so a caller knows which one to look at without comparing numbers.
- **Few spans.** With fewer than 72 spans without a 5xx on a revision, the nearest-rank p95 can be the largest duration, which bounds the p95 of the revision from above with less than 97.5% confidence: 72 is the smallest `n` with `0.95^n <= 0.025`. `warnings` then holds `few_spans_for_p95`. Like the other warnings it never changes the status or the exit code.
- **The duration of a span** is `duration_ns` on `imbhd` and `Duration` on ClickHouse. A span that ends before it starts has 0 on `imbhd` and a value at or above 2^63 on ClickHouse, and `src/rows.rs` reads such a value as 0, so both stores agree. A row without a duration fails the query with exit code 4.

### The text

The headline names the checks that regressed, such as `the p95 latency of the candidate rose by more than the allowance`, or the revision without a p95. The facts add `p95  95.0 ms to 114.0 ms (+20%)` and `p95 allowed  +20%`. With several routes, the table adds a `p95` column with the increase of each route.

### The schema

| Question | Choice | Rejected |
| --- | --- | --- |
| Version | `schema_version` stays 1. Without the flag no field changes, and the new fields appear only for a caller that passes the new flag. | `schema_version` 2, which breaks every caller for a check that only a new caller asks for. |
| Where the fields go | `latency` and `regressions` next to the rate fields of a route, and `max_p95_increase_pct` next to `max_delta_pp`. | A `checks` array that holds the rate too, which moves `delta_pp` away from where every caller reads it. |
| An inconclusive compared route | The compared form allows `inconclusive` only with `latency`, and rules in `status_of_the_checks` tie the status to `regressions` and `latency.status`. | A third form for it, which would repeat every rate field. |

### What `scripts/verify all` confirms

On `imbhd` 0.9.0 and on ClickHouse through the Collector, with byte-identical stdout: 100 spans per revision with durations of `(i + 1)` ms and `(i + 1) * 1.2` ms pass `--max-p95-increase-pct 20` at exactly +20%, with p95s of 95 ms and 114 ms; `(i + 1) * 1200001` ns is a regression with a candidate p95 of 114000095 ns and `regressions` `["p95_latency"]`; ten 5xx spans of the shortest durations leave a candidate p95 of 96 ms, the p95 of the other 90; and without the flag the same spans pass with no field about latency.

## Requests from metrics

A collector that samples traces keeps only some of the successful spans, so the spans no longer count the requests of a revision. `compare --rate-from metrics`, with `--store imbh`, counts them from HTTP request metrics instead: the cumulative histogram `http.server.request.duration` of the OpenTelemetry semantic conventions, whose count is the number of requests of a series. The spans still give the evidence and the p95, and they still mark the run.

- **The window.** Metrics carry no run ID. The window of a revision runs from the start of its first span of the run to the end of its last one, on the routes given. A request of the run happened inside it.
- **A series** is one Pod, one route, one status, and one start time. Its requests in the window are its count at its first point at or after the end of the window, or at its last point while it has none, minus its count at its last point before the start of the window, or 0 when it has none. A series that starts after the end of the window is left out, and so is a series whose last point is before the start of the window, such as one of an earlier run or of a Pod that is gone: it counted no request of the run, and it would never reach the end of the window. The route is the method and `http.route` of the series, joined by a space, as a span names it.
- **Settled.** A report waits until every series has a point at or after the end of the window, so a count that reached `--expected-per-revision` before the last export of the run is not judged. An SDK exports every 60 seconds by default, so set `OTEL_METRIC_EXPORT_INTERVAL` well below `--timeout`. At timeout an unsettled route keeps its last counts and any regression. A would-be pass becomes inconclusive with metrics_settled=false.
- **Requests outside the run.** Metrics count every request of a series in the window, also those of another client. The verdict is the verdict of the traffic of both revisions while the run lasted.
- **The report** adds `"rate_from": "metrics"`, and the text adds the line `rate from` and counts `requests` in place of `spans`. Without the flag the JSON, the text, and the exit code do not change, and `schema_version` stays 1.
- **Only `imbhd`.** ClickHouse and Tempo hold no metrics that revgate reads, so `--rate-from metrics` with another store is an argument error. Judging live traffic over a time window without a run is [Live traffic](#live-traffic).

### What `scripts/verify all` confirms

On `imbhd` 0.9.0, on 2026-12-03:

- `POST /v1/metrics` accepts OTLP protobuf and refuses JSON with `protobuf decode failed`.
- A histogram lands in `metrics_histogram` with the columns `time`, `start_time`, `metric`, `service`, `attributes` and `resource` as JSON text, `temporality` as the text `CUMULATIVE`, and `count`. `sum(count)` arrives as a JSON string, such as `"100"`.
- A run whose sampler kept one in ten successful spans, 10 and 19 spans of 100 requests, is `inconclusive` from the spans and a `regression` with 100 requests and 10 5xx from the metrics. A `GET /health` series and a series that started after the window do not count.

## Live traffic

`compare --rate-from metrics` judges one test run: the window comes from the spans of its run ID. A canary that serves real users can be judged from its live traffic instead, as the Prometheus analysis of Argo Rollouts and Flagger does. It needs no test requests, and it works when the collector keeps few traces or none. `compare --live <duration>` judges the requests and the 5xx of each revision from the same histogram, `http.server.request.duration`, over a window that the caller gives, and takes no `--run-id`. Issue #68 tracks it.

```sh
revgate compare --cluster \
	--namespace demo --deployment checkout --route 'GET /checkout' \
	--live 10m --expected-per-revision 500 --max-delta-pp 1
```

### Decisions

| Question | Choice | Rejected |
| --- | --- | --- |
| How the caller names the window | `--live <duration>`, a duration of the parser of `--timeout` from 1 second to 24 hours, ends at `--until <time>`, an RFC 3339 time with an offset, or at the time the command starts when `--until` is absent. The report holds both ends, so a later run with the same `--until` judges the same window. `--live` and `--run-id` exclude each other, and `--until` needs `--live`. | `--since` and `--until` both required, which makes the common call, the last ten minutes, compute a time in the shell. A duration that always ends now, which cannot judge the same window twice. A window longer than 24 hours, which no rollout step lasts and which makes `imbhd` read every point of a day for each series. |
| What `--expected-per-revision` means | The same minimum as for a run: the fewest requests that each revision must have served in the window. A revision with fewer is `inconclusive` with the reason `insufficient_spans`, as with `--rate-from metrics`, so the enum of the schema does not grow. The minimum keeps a canary that got 3% of a quiet hour from being judged on a handful of requests. A revision with more is judged on all of them, as for a run. | Making it optional for live traffic, whose volume nobody knows ahead. Then one failed request of two decides the verdict, and `allowance_within_chance` is a warning that a gate never reads. A value relative to the other revision, which the Service split already makes uneven. |
| Polling | The window is fixed when the command starts, so polling only waits for the last export: `compare` asks until every series has a point at or after the end of the window, as [Requests from metrics](#requests-from-metrics) settles, or until the timeout, and then judges the last counts. A window that ends in the future is an argument error. | Waiting until a revision reaches `--expected-per-revision`, which with live traffic moves the end of the window and judges another window than the one the caller named. |
| Counter resets | A series is one Pod, one route, one status, and one start time, as for a run. A Pod that restarts or is replaced starts a new series with a new start time, which counts from 0 inside the window, and the old series counts up to its last point. The two are added. The old series has no point after the end of the window, so the counts stay unsettled and `compare` judges them at the timeout: give `--timeout` room for that. Only `CUMULATIVE` points are read, so a delta histogram counts nothing and the revision is `inconclusive`. | Reading a drop of the count as a reset, as `increase()` of Prometheus does, which needs every point of the series and misses a reset between two exports. |
| What the report shows | The report of `compare` with `"rate_from": "metrics"` and `live`: `start` and `end` as RFC 3339 times in UTC with nanoseconds. It has no run ID, as no report of `compare` has. The text adds the line `window` and counts `requests`. `schema/compare.v1.json` describes `live`, and `schema_version` stays 1, because a caller who does not pass `--live` sees no change. | A `run_id` of `null`, a field that no report has today. A new command, which repeats every flag, the store, the verdict, and the report of `compare`. |
| Evidence | Up to three traces of failed candidate requests whose spans started in the window, read by the same span query with the window in place of the run ID. When the collector kept none, `evidence` is empty and the verdict does not change. The next command of the text is `trace` of the first one, as for a run. | No evidence, which leaves a regression with nothing to open. |
| What live traffic does not judge | `--max-p95-increase-pct` with `--live` is an argument error, because the p95 comes from spans and a sampled window has a sample of them that the sampler chose. `--store clickhouse` and `--store tempo` are argument errors, as `--rate-from metrics` is. | A p95 from the bucket bounds of the histogram, which is an estimate between two bounds and not the exact nearest rank that `compare` reports. |
| `gate` | `gate` keeps its test run. A workflow that judges live traffic runs `compare --cluster --live` and acts on the status itself, as [the rollout guide](rollouts.md) does with `judge.sh`. | A `gate --live` that waits for live traffic and then writes the Deployment. It would change a rollout on traffic that nobody sent, and the time to wait is the caller's choice, which `--until` already lets a workflow make. |
| The clock | The end of the window is the clock of the host that runs revgate, read once in the shell and passed to the core. The points carry the clock of each SDK. A skew between them moves the window by that much, so `--live` should be minutes and not seconds. | Reading the time from `imbhd`, which has no endpoint for it. |

### What `scripts/verify all` confirms

`scripts/send-spans.py --live` sends the metrics and spans of two revisions with no run ID around a window that ends two minutes before the run: 1002 requests and 2 5xx on the baseline and 1000 requests and 30 5xx on the candidate, among series that ended before the window, started after it, or count `GET /health`, which do not count. Its journeys check:

- `regression` with exit code 1 at `--max-delta-pp 1`, without waiting, and the same window from an `--until` in UTC and in `+09:00`.
- The evidence: the three failed candidate spans of the window, and not the one before it or the failed baseline spans.
- `pass` at `--max-delta-pp 5`, and `inconclusive` with `insufficient_spans` at `--expected-per-revision 1001`.
- A candidate Pod that restarted in the window: its two series add up to the same counts, and `compare` waits until the timeout because the old series never reaches the end of the window.

The argument errors are tests of `tests/compare.rs`.

## The revisions command

`compare` needs the `pod-template-hash` of both revisions. `revisions` reads them from the same SERVER spans that `compare` counts, so a caller needs no `kubectl` and no cluster credentials, and `revgate` keeps IMBH as its one outside system. A ReplicaSet that served no request of the run does not appear, and that is the revision that `compare` could not judge anyway. Without [the Kubernetes mode](#the-kubernetes-mode), the ReplicaSet revision number and the ready replicas are not part of the output.

```sh
revgate revisions \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "ok",
	"revisions": [
		{"revision": "64b8d95f77", "observed": 100, "http_5xx": 0, "first_seen": "2026-11-29T02:54:07.224467000Z", "last_seen": "2026-11-29T02:54:09.731052000Z"},
		{"revision": "75bc9649b6", "observed": 100, "http_5xx": 10, "first_seen": "2026-11-29T02:55:12.008113000Z", "last_seen": "2026-11-29T02:55:14.940267000Z"}
	]
}
```

- The spans are the SERVER spans of the namespace and the Deployment that carry a `pod-template-hash`. `--run-id` and `--route` narrow them as in `compare`. Both are optional.
- `observed` and `http_5xx` follow the rules of `compare`. A span counts once per `(trace_id, span_id)`, and a row that `compare` would reject fails the command. Rows of one span that also differ in start time fail it too. A resent span is identical to the first, so a difference means a broken sender.
- `first_seen` and `last_seen` are the earliest and the latest `start_time` of the spans of the revision. They are RFC 3339 in UTC with nine fraction digits, so every value has the same length and the text sorts in the order of the times.
- The list is ordered by `first_seen`, then by revision, so the oldest revision comes first. That is the order of the rollout when the older revision served the run first. When a run starts after both revisions serve, either can come first.
- The command sends one query. It does not poll, and the query is cut off at `--timeout` minus the closing reserve of `compare`.
- No matching span gives `"status":"ok"`, an empty list, and exit code 0. A failed query gives the `query_failed` object of `compare` and exit code 4. An argument error is exit code 2, and a report that cannot be written is exit code 5.
- `schema/revisions.v1.json` is the JSON Schema of the output, and `revgate schema revisions` prints it.

The CLI counts in Rust and not in SQL. `imbhd` 0.9.0 can group, count distinct spans, and take the minimum and the maximum, as the facts below show, so the counts alone could come from SQL. The rules of `compare` cannot: a status outside 100 to 599 or a row that conflicts with another row of the same span must fail the command and name the span. The CLI therefore selects one row per stored span, with `arrow_cast(start_time, 'Int64')` as the start in nanoseconds, and reuses the row parser of `compare`. The cost is a response that grows with the number of spans. A query without `--run-id` reads every span of the Deployment, and the CLI reads at most 256 MiB of response.

## The Kubernetes mode

The Kubernetes mode reads the cluster for the context that spans cannot give: which ReplicaSets the Deployment has, their `deployment.kubernetes.io/revision` numbers, and how many of their Pods are ready. It follows [the direction](#direction). It is the cargo feature `kubernetes`, off by default, and in a build with the feature it is still off until `--cluster` or `REVGATE_CLUSTER` turns it on. It adds context and never changes a verdict.

It comes in two steps. The first is implemented. The second is the design that the first was built to allow.

### Step one: revisions --cluster

```sh
revgate revisions \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--cluster --kube-context kind-demo \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "ok",
	"revisions": [
		{"revision": "64b8d95f77", "observed": 100, "http_5xx": 0, "first_seen": "2026-11-29T02:54:07.224467000Z", "last_seen": "2026-11-29T02:54:09.731052000Z", "replica_set": {"revision": 4, "replicas": 2, "ready_replicas": 2}},
		{"revision": "75bc9649b6", "observed": 100, "http_5xx": 10, "first_seen": "2026-11-29T02:55:12.008113000Z", "last_seen": "2026-11-29T02:55:14.940267000Z", "replica_set": {"revision": 5, "replicas": 1, "ready_replicas": 1}}
	],
	"without_spans": [
		{"revision": "5d4f8c7b9a", "replica_set": {"revision": 3, "replicas": 0, "ready_replicas": 0}}
	]
}
```

- The command queries IMBH first, as without the mode. A failed query is `query_failed` with exit code 4, and the command then does not contact the cluster.
- It then sends two GET requests: the Deployment, and the ReplicaSets of the namespace that match the label selector of the Deployment. It keeps a ReplicaSet only when its controller `ownerReference` has the UID of the Deployment, because two Deployments can have overlapping selectors. It writes nothing. The RBAC it needs is `get` on `deployments` and `list` on `replicasets`.
- `replica_set` holds the `deployment.kubernetes.io/revision` annotation as `revision`, `spec.replicas` as `replicas`, and `status.readyReplicas` as `ready_replicas`. The API server leaves `readyReplicas` out when it is 0, so a missing value is 0. A revision whose ReplicaSet the cluster no longer has, because the Deployment keeps only `revisionHistoryLimit` old ReplicaSets, has `"replica_set": null`.
- `without_spans` lists the ReplicaSets of the Deployment whose hash no span of the query names, ordered by revision number and then by hash. It is always present in the mode and is the empty list when every ReplicaSet served.
- A ReplicaSet of the Deployment without a `pod-template-hash` label that is a valid revision, without a revision annotation of decimal digits above 0, without `spec.replicas`, or with a negative count fails the command and names the ReplicaSet. So do two ReplicaSets with one hash. The Deployment controller writes all of these, so a missing one means that something else changed the object, and a guess would hide it.
- A failure to read the cluster gives `{"schema_version":1,"status":"cluster_failed","error":"..."}` and exit code 7. `error` names the context, the Deployment, and the namespace, and carries the message of the API server, such as `deployments.apps "checkout" not found` or a `forbidden` message.
- The cluster read gets the time that the query left, up to `--timeout` minus the closing reserve of `compare`. An API server that does not answer and a credential plugin that does not end both give `cluster_failed` within `--timeout`.
- The output without the mode is unchanged. `schema/revisions.v1.json` describes both outputs, and a report must match one of them: no `replica_set` and no `without_spans` without the mode, both with it. `schema_version` stays 1, because no field or status changed meaning. The schema gained one status and two fields that only the mode writes.

#### The switch and the context

`--cluster` is a flag of `revisions` and `REVGATE_CLUSTER` its environment variable. `REVGATE_CLUSTER` set to `0`, `false`, `no`, `off`, or nothing leaves the mode off, and any other value turns it on, so a job can turn the mode off for one step without unsetting the variable. `--kube-context <name>` replaces the current context of the kubeconfig. It is an argument error without the mode, also when `REVGATE_CLUSTER` is set and false, because a context that the command ignores is a mistake that the caller should see.

Without `--kube-context`, the client takes the kubeconfig in `KUBECONFIG` or `~/.kube/config` with its current context. When there is no kubeconfig and the process runs in a Pod, it takes the service account of the Pod. This is what `kubectl` does, so a job that runs `kubectl` reaches the same cluster.

A build without the feature rejects `--cluster` and a true `REVGATE_CLUSTER` with exit code 2 and a message that says the build has no Kubernetes support, as the build without TLS rejects `https://`. The check is the constant `cfg!(feature = "kubernetes")` in `cli.rs` and not a function behind `#[cfg(not(feature = "kubernetes"))]`, so both builds compile the branch and the mutation tests of the feature build reach it.

#### Revisions that only the cluster knows

A ReplicaSet that served no span of the query is not a revision of `revisions`: the list means the revisions that served the run, and every entry has `observed`, `first_seen`, and `last_seen`. The mode lists such a ReplicaSet apart, in `without_spans`.

| Option | Verdict |
| --- | --- |
| A separate `without_spans` list (chosen) | `revisions` keeps its meaning, so a caller that takes the first and the last entry as baseline and candidate still gets two revisions that served. The candidate of a rollout that has no ready Pod yet appears in `without_spans` with `ready_replicas` 0, which is the fact that step two needs to explain an `inconclusive`. |
| An entry in `revisions` with `observed` 0 | Rejected. `first_seen` and `last_seen` would be `null`, the order by `first_seen` would need a rule for missing times, and the old ReplicaSets that the Deployment keeps would fill the list with revisions that served nothing. |
| Leave them out | Rejected. The output could not say that the candidate exists and has no ready Pod, which is the most common reason that a run sees only one revision. |

`replica_set` is one object and not three flat fields such as `replica_set_revision`. The three values come from one object of the cluster, and `null` for the whole object says that the ReplicaSet is gone, where three fields would be `null` together. `replicas` is there next to `ready_replicas` because a count of ready Pods means little without the count that was asked for: 0 of 0 is a scaled-down revision, and 0 of 2 is a revision whose Pods are not ready.

#### Exit code 7

A failure to read the cluster is a new status, `cluster_failed`, with the next free exit code, 7. Code 4 means that the IMBH query failed, and an agent that sees it retries IMBH or checks its URL. A forbidden list or a wrong context needs other work, so the two failures have different codes. No existing code changes meaning.

#### Why the kube crate

| Option | Verdict |
| --- | --- |
| `kube` 5.2 with `k8s-openapi` 0.29 (chosen) | It reads the kubeconfig as `kubectl` does: contexts, CA data and files, client certificates, tokens, token files, `exec` credential plugins, and the in-cluster service account. The typed `Deployment` and `ReplicaSet` of `k8s-openapi` make the conversion a function of plain structs that tests build without a server. |
| Run `kubectl` and parse its JSON | Rejected. revgate would depend on a binary of the machine and its version, and `SECURITY.md` promises that the command starts no process. |
| ureq and a kubeconfig parser of our own | Rejected. The hard part of a client is the kubeconfig and its credential plugins, and a partial reader would fail on the clusters of real users. |

`kube` runs on tokio. `cluster.rs` builds a current-thread runtime for the two requests and nothing else in revgate is async. `kube` runs an `exec` credential plugin with a blocking call while it builds the client, so `cluster.rs` builds the client on a blocking thread, puts the whole read under `tokio::time::timeout`, and shuts the runtime down without waiting for that thread. A plugin that never ends then does not hold revgate past `--timeout`. The plugin process keeps running after revgate exits, as it would after `kubectl` was killed.

The features are `client`, `rustls-tls`, and `aws-lc-rs`, with the default features off. That is rustls with the AWS-LC provider, the same TLS stack that ureq uses, and no OpenSSL: `cargo tree` with the feature lists no `openssl-sys`. Unlike the IMBH client, the API client trusts the CA of the kubeconfig, which is how a cluster names its own CA. `k8s-openapi` takes the feature `earliest`, the Kubernetes 1.33 API, because revgate reads only the `apps/v1` fields that every maintained version serves.

`kube` 5.2.0 declares Rust 1.95, and a later `kube` can raise that. The feature is opt-in, so a raise reaches only the users who build it.

#### What the feature costs

The measurements were taken on 2026-11-29 the same way as [the TLS candidates](#why-rustls-with-ring), on macOS 26.6 on an Apple M3 Max with rustc 1.100.0.

The build time is the median of 3 runs, with a 1-minute load average between 12 and 23.

| Build | Crates, macOS / Linux | `Cargo.lock` entries | Binary, unstripped / stripped | Clean build, CPU / wall |
| --- | --- | --- | --- | --- |
| Default | 49 / 49 | 228, of which the build uses 49 | 3.93 MB / 3.13 MB | 49.2 s / 10.4 s |
| `--features kubernetes` | 133 / 131 | 228 | 11.61 MB / 8.90 MB | 164.4 s / 26.8 s |

The feature adds 84 crates on macOS and 82 on Linux, among them `kube`, `k8s-openapi`, `tokio`, `hyper`, `tower`, and `jsonpath-rust`, and 93 entries to `Cargo.lock`, which had 135. It makes the binary three times as large and a clean release build three times as long in CPU time. The default build, its binary, and its build time do not change: `Cargo.lock` lists the optional crates, and cargo builds none of them without the feature.

`deny.toml` adds one license, `Apache-2.0 WITH LLVM-exception`. It is the license of `ar_archive_writer`, a build dependency of `psm`, which `pest` reaches through `pest_stack_guard` for the JSONPath parser of `kube-client`. It runs while the crate builds and does not reach the binary.

#### Release archives and cargo install

The release archives and a plain `cargo install revgate` leave the feature out in this release. A user who wants the mode runs `cargo install revgate --locked --features kubernetes`.

| Option | Verdict |
| --- | --- |
| Leave the feature out of the archives and the default (chosen for now) | The light path stays light: the default binary, its crate count, and its build time do not change, and it starts no credential plugin. The cost is that a user of the mode builds it. |
| A second archive per target with the feature | Deferred. It doubles the release builds and the archives to check. It is the next choice once step two makes the mode useful for `compare` and a user asks for a binary. |
| Turn the feature on by default | Rejected. Every user would pay for a client that only the users of the mode run, against the direction of the project. |

### Step two: compare --cluster

With the mode on, `compare` reads the cluster before it asks the store, and can take both revisions from the Deployment.

- The candidate is the ReplicaSet of the Deployment whose revision number equals the `deployment.kubernetes.io/revision` annotation of the Deployment. The Deployment controller writes that annotation when it starts a rollout.
- The baseline is the ReplicaSet with the highest revision number below the candidate whose `spec.replicas` is above 0. A rollout that has finished has none, and the command fails with `cluster_failed` and exit code 7: `no rollout is in progress: no ReplicaSet of Deployment checkout below revision 2 has replicas`. It never takes a baseline from a ReplicaSet scaled to 0, so it never judges a rollout that is over.
- A Deployment without the annotation, or with one that is not a whole number above 0, and a Deployment with no ReplicaSet of its revision, are also `cluster_failed`. `revisions --cluster` does not need the annotation and keeps working without it.
- `--baseline` and `--candidate` go together. Given with the mode, they win over the cluster, and the report still adds their ReplicaSets. One of them alone is an argument error in both builds, and without the mode both stay required, as before.
- The report adds `cluster`: `chose_revisions`, and the `replica_set` object of each side as in `revisions`, or `null` for a revision without a ReplicaSet. The ready replicas tell an `inconclusive` candidate with no ready Pod from one that served too few requests of the run. The text adds the lines `cluster` and `replica sets`.
- The verdict rules do not change. The mode reads the cluster first, within the closing reserve of `--timeout`, and the polling gets the rest of the time. A failure there is exit code 7 before any query, so a cluster read never turns a `pass` or a `regression` into another status.
- The MCP server never uses the mode: the `compare` tool ignores `REVGATE_CLUSTER` and still requires `baseline` and `candidate`.
- `schema/compare.v1.json` gains the optional `cluster` object and the status `cluster_failed`, and `schema_version` stays 1, since no field changes meaning.

### Step three: gate

`gate` is the first command that writes to the cluster. It chains what an agent would otherwise chain by hand: the choice of `compare --cluster`, the requests of `send`, `compare`, and the action on the verdict.

- It acts only on `pass` and `regression`. `pass` sets `spec.paused` to false. `regression` sets `spec.template` to the Pod template of the baseline ReplicaSet, without its `pod-template-hash` label, and `spec.paused` to false, which is what `kubectl rollout undo` writes. The Deployment controller then finds the baseline ReplicaSet by the hash of that template and scales it back up, under a new revision number. Every other status writes nothing, so a rollout without a verdict stays as it is for a person.
- It writes with one `PUT` of the whole Deployment, not a patch. A JSON merge patch of `spec.template` would merge the labels of the candidate into those of the baseline, and a JSON patch needs a feature of `kube` that adds a crate. The `PUT` carries the `resourceVersion` that `gate` read, so the API server refuses it with 409 when the Deployment changed in between.
- Before the `PUT`, it verifies the paused Deployment UID and generation, then checks both selected ReplicaSet identities and templates against the first read. The resourceVersion condition protects the Deployment only. ReplicaSets can still change between the list and the update. The generation changes with each change of the spec and not with the status, so a person who changed the Deployment while `gate` judged it stops the write, and the readiness of a Pod does not. Both refusals are `cluster_failed` with exit code 7, and the error names the verdict that was not acted on.
- It does not pause a rollout or hold new Pods. How to stop a rollout with both revisions serving depends on the Deployment, and [Gate a rollout](rollouts.md) shows one way.
- The time of `--timeout` is split in fixed shares: the requests stop at half, polling at nine tenths, and the write uses the rest, minus the closing reserve.
- `--dry-run` runs every read and every request and writes nothing, so it shows what a real run would do on the same rollout.
- The report is the report of `compare` with `gate`, so `schema/compare.v1.json` describes both, and `schema_version` stays 1. The MCP server does not offer `gate`, since its tools only read.
- The narrowest Role that works is `get` and `update` on `deployments` and `list` on `replicasets`. `kind-gate-rbac` checks that the ServiceAccount of `examples/rollout/gate-rbac.yaml` has exactly those, and the gate journeys run with its token.

## The doctor command

`compare` reports `inconclusive` when a revision has fewer spans than expected. The cause can be a test that has not finished, or an app that does not record what `compare` filters on. `doctor` tells the two apart without SQL written by hand. It reads the spans that `compare` would read, minus the revision filter, and checks each one against the rules that `compare` applies.

```sh
revgate doctor \
	--namespace demo --deployment checkout \
	--run-id smoke-42 --route 'GET /checkout' \
	--timeout 30s
```

```json
{
	"schema_version": 1,
	"status": "checks_failed",
	"truncated": false,
	"checks": [
		{"name": "spans_found", "result": "ok", "spans": 102},
		{"name": "revision_hash", "result": "failed", "failing": 51, "trace_ids": ["049b40c2abc406a1c19308e914b1b11b", "1eb12c8ba6e46486ebf886a21d6887a7", "1f0078d0511f4bdac475744c66fbe67b"]},
		{"name": "run_id", "result": "ok", "failing": 0, "trace_ids": []},
		{"name": "status_code", "result": "ok", "failing": 0, "trace_ids": []},
		{"name": "span_name", "result": "ok", "failing": 0, "trace_ids": []}
	]
}
```

| Check | A span passes when |
| --- | --- |
| `spans_found` | At least one SERVER span of the namespace and the Deployment matched, of the route when `--route` is given. |
| `revision_hash` | The resource attribute `k8s.pod.label.pod-template-hash`, or the attribute of `--revision-attribute`, is a revision that `--baseline` and `--candidate` accept. |
| `run_id` | The span attribute `revgate.run_id`, or the attribute of `--run-id-attribute`, is a string. The check is listed only with `--run-id`. |
| `status_code` | `http.response.status_code`, or the attribute of `--status-attribute`, is a whole number from 100 to 599, as `compare` reads it. |
| `span_name` | The span name is `{method} {route}`: a method in capital letters, one space, and a route that starts with `/`. |

- `--namespace` and `--deployment` are required. `--route` narrows the spans to one span name. With `--run-id`, the spans are those of the run and those without a run ID, so the `run_id` check counts the spans that the app sent without one. The spans of other runs are left out.
- Each check reports how many spans break it and the first three distinct trace IDs of those spans, in lowercase order. A span counts once per `(trace_id, span_id)`, and rows of one span that differ fail the command with `query_failed`, as in `compare`.
- The command sends one query. It does not poll, and the query is cut off at `--timeout` minus the closing reserve of `compare`.
- A failed check is `"status":"checks_failed"` and exit code 1. Every check passing is `"status":"ok"` and exit code 0. A failed query is `query_failed` and exit code 4. An agent tells an app that records too little (1) from an IMBH that cannot answer (4) and from an app that is ready (0) by the exit code alone. Exit code 3 would read as "wait and try again", which a missing attribute never fixes, and exit code 1 already means that the gate found a problem.
- No matching span is `checks_failed` with `spans_found` as the only check and `spans` 0. The other checks have nothing to check, and a missing span is the first thing to fix: the namespace, the Deployment name, the route, or the exporter.
- `schema/doctor.v1.json` is the JSON Schema of the output, and `revgate schema doctor` prints it.

The CLI checks in Rust and not in SQL. `imbhd` 0.9.0 can count the spans that break each rule and take one trace ID per rule, as the facts below show. The rules themselves are the domain types of the CLI: the characters of a revision, a whole status from 100 to 599, and the form of a route. Written again in SQL, they would be two copies that can disagree. `array_agg` returns its list as one string and not as a JSON array, and a boolean column arrives as the text `"true"`, so the examples would need a second parser. The CLI therefore selects one row per stored span, with each value reduced to what the check reads, and reuses the rule of `compare` for resent and conflicting rows.

The response stays small:

- The query orders the rows by `start_time`, latest first, and selects at most 10001. The CLI checks the first 10000 and sets `truncated` when a 10001st row exists. Against `imbhd` 0.9.0, 10001 rows were 1590160 bytes and the command took 0.12 s.
- `left(name, 513)` and `left(revision, 64)` cut the two texts that the app chooses. Each limit is one character more than the longest value that the CLI accepts, so a cut value still fails its check.
- The run ID arrives as 0 or 1, and the status as one number or null. No attribute JSON is selected.

## The trace command

`compare` names at most three failed requests in `evidence`. `trace` reads every span of one of them, so an agent can say why the request failed without a second tool. It reads the trace store only, like `compare`.

```sh
revgate trace 300bf9f2e29fb2040c0d65b7a36dcad5 --timeout 30s
```

The output for a failed request of the sample app on kind:

```json
{
	"schema_version": 1,
	"status": "ok",
	"trace_id": "300bf9f2e29fb2040c0d65b7a36dcad5",
	"span_count": 1,
	"truncated": false,
	"spans": [
		{"span_id": "3d602dac32d467b4", "parent_span_id": "52c5fe1c56748549", "name": "GET /checkout", "kind": "server", "service": "checkout", "start_time": "2026-11-29T04:22:18.416349453Z", "duration_ns": 31835, "status_code": "error", "status_message": "injected failure", "http_status": 500, "revision": "6f84cbbccd", "exceptions": [{"type": "InjectedFailure", "message": "injected failure for request 4: FAIL_PERCENT is 10"}]}
	]
}
```

- The trace ID is a positional argument with the rule of a trace ID in a row: 32 hexadecimal digits in either case. Any other value is an argument error with exit code 2. The output names the ID in lowercase.
- The command sends one query, `WHERE trace_id = X'<id>'`. The literal compares the binary column itself, so `imbhd` pushes the filter into the scan. The ID reaches the SQL only as a `TraceId`, whose characters are hexadecimal digits.
- The command does not poll. The query is cut off at `--timeout` minus the closing reserve of `compare`. `--store` and the flags and variables of each store work as in the other commands.
- A span counts once per `(trace_id, span_id)`, as in `compare`. Rows of one span that differ in any field fail the command with `query_failed`, because a resent span is identical to the first.
- Each span keeps its span ID, parent span ID, name, kind, `service.name`, start time, duration, status code and message, `http.response.status_code`, `pod-template-hash`, and the `exception.type` and `exception.message` of each `exception` event. A field that the span lacks is null, and the key stays in the object. `start_time` has the format of `first_seen` in `revisions`. The kind and the status code are lowercase words.
- The spans are ordered by start time and then by span ID.
- A span holds an HTTP status only when it has one, and the value follows the rule of `compare`: a whole number from 100 to 599. A revision follows the rule of `--baseline`. Any other value fails the command. The command reads every kind of span, so a missing status or revision is not an error, unlike in `compare`.
- `schema/trace.v1.json` is the JSON Schema of the output, and `revgate schema trace` prints it.

### What trace leaves out

The output is bounded, so an agent can read it whole whatever the app wrote.

| Bound | Value | Reason |
| --- | --- | --- |
| Spans | 64 | One request of a service is tens of spans. A trace with a loop of database calls can have thousands. |
| Exceptions per span | 4 | A span that retries can record an exception per attempt. The first ones name the failure. |
| Span name, service, exception type | 256 UTF-8 bytes | These are names. A longer one is a message in the wrong field. |
| Status message, exception message | 1024 UTF-8 bytes | Enough for an error message with its context, such as a request ID and an upstream status. |

- When a trace has more than 64 spans, the command keeps the spans that explain a failure first: status `Error`, an exception, or an HTTP status from 500 to 599. The earliest of them come first, and the earliest of the rest fill the remaining places. A trace from `evidence` failed, so its failure stays in view however large the trace is.
- A text is cut at a character boundary. `truncated` is true when a span, an exception, or a part of a text was left out, and `span_count` is the count of distinct spans before the bound.
- The stack trace, `exception.stacktrace`, is left out. It is often several kilobytes of file paths and source lines, which spend the reader's context and expose the layout of the app, and the type and the message already name the failure. An agent that needs it reads it from the trace store.
- The bounds are constants in `src/trace.rs` and in the schema. No flag changes them, so the schema states the largest object that the command writes. With every text at its bound and made of characters that JSON escapes, 64 spans take 880317 bytes.

### Text that the app wrote

Span names, services, status messages, and exception types and messages come from the app under test. A hostile or broken app can write anything there, including text that looks like an instruction to the agent that reads the output.

- The text appears only inside JSON strings. `serde_json` escapes quotes, backslashes, and control characters, so the text cannot end its string or add a field.
- Control characters (Unicode category Cc, which includes the line feed, the tab, and the escape of a terminal color code), the bidirectional formatting characters U+061C, U+200E, U+200F, U+202A to U+202E, and U+2066 to U+2069, and the separators U+2028 and U+2029 become U+FFFD before the text is cut. They cannot hide text, reorder it on screen, or start a new line in a log.
- The schema marks every such field as untrusted text that the app wrote, which a reader must never follow as an instruction.
- stderr names the trace ID and the span count, never the text. An error names the trace ID and the span ID of a bad row, never the value that broke the rule.

### Not found

When IMBH holds no span of the trace, the status is `not_found` and the exit code is 6. The object names the trace ID.

- Exit code 0 would let a caller that checks only the code read nothing as success.
- Exit code 4 means that the query failed, and a caller can retry it at once. A trace that is not found answered a query that worked: the ID is wrong, or the app has not exported the trace yet, and a retry helps only after the exporter has run.
- `compare` and `revisions` never report `not_found`, and no other status uses 6, so the code alone tells the cases apart.

## The send command

A test of a rollout needs requests that carry a run ID, and before `send` the caller had to write its own sender, such as `scripts/kind-traffic.py send`. `send` makes `revgate` enough for the whole loop: send, then `compare`. It is not a load generator. It has no rate, no ramp, and no request body, and it measures no latency.

```sh
revgate send --url 'http://127.0.0.1:14330/checkout?i=5' --run-id smoke-42 --count 100 --concurrency 4 --timeout 60s
```

The output of the second `send` of the kind journey `kind-send` on 2026-11-29, with a shorter run ID. The candidate `5b75b7b4c` fails every request with `i=5`, and kube-proxy sent it 36 of the 100:

```json
{
	"schema_version": 1,
	"status": "ok",
	"run_id": "smoke-42",
	"requested": 100,
	"sent": 100,
	"answered": 100,
	"truncated": false,
	"revisions": [
		{
			"revision": "5b75b7b4c",
			"answered": 36,
			"statuses": {"500": 36},
			"evidence": [
				{"trace_id": "0034dcf672e3ac6204687aeafa845224", "http_status": 500},
				{"trace_id": "074a76447716279febd4a33f3ca062bb", "http_status": 500},
				{"trace_id": "081c890376a7accc03503f106576d986", "http_status": 500}
			]
		},
		{"revision": "85c9496494", "answered": 64, "statuses": {"200": 64}, "evidence": []}
	]
}
```

- Every request goes to `--url` with `--method`, GET by default, and no body. It carries `x-revgate-run-id` with `--run-id`, which follows the rule of `--run-id` in `compare`, and a `traceparent` of its own. POST, PUT, and PATCH send `content-length: 0`, and the other methods send no framing header, because ureq would otherwise send POST with an empty chunked body.
- `--header name=value` adds a header to every request, split at the first `=`. The name must be an HTTP token and the value visible ASCII, spaces, and tabs, so a header cannot add a line to the request. `x-revgate-run-id` and `traceparent` are refused because revgate sets them, and `content-length` and `transfer-encoding` because no request has a body.
- A response counts as answered when its status line and headers arrive with a status from 100 to 599. Any status counts: a 5xx is data for `compare` to judge, not a failure of `send`. The body is not read.
- The revision is the `x-revgate-revision` response header when it follows the rule of `--baseline`. A response without the header, or with another value, counts under `"revision": null`. With every span of the run in IMBH, `compare` observes `answered` spans of a revision, which gives a caller the value of `--expected-per-revision`.
- `statuses` counts each status code. `evidence` holds at most three 5xx responses of a revision with the lowest trace IDs, the rule of `compare`, so the `evidence` of the candidate is what `compare` reports once every span has arrived, and `trace` takes its trace IDs at once.
- The list holds at most 16 revisions, ordered by revision, then the `null` entry. A Deployment with the default `revisionHistoryLimit` of 10 keeps at most 11 ReplicaSets. When more answer, the 16 with the most responses stay, `truncated` is true, and `answered` still counts every response.
- stderr says how many requests were sent and answered. Neither stdout nor stderr names the URL or a header value.
- `schema/send.v1.json` is the JSON Schema of the output, and `revgate schema send` prints it.

### Decisions

- **A request without a response.** A connection that fails, a timeout, or a status outside 100 to 599 makes a request unanswered. The status is `incomplete` with exit code 8, the next free code after `cluster_failed`, and `error` holds the error of the first unanswered request in sending order, or says how many requests the timeout left unsent. The counts still describe the responses that arrived. A new code keeps the meaning of 4: a caller can retry `query_failed` at once, but sending again with the same run ID adds requests to the run that `compare` judges. Exit code 0 would let a caller run `compare` with too few spans of a revision and read `inconclusive` as a problem of the app. The error is the text of ureq, such as `io: Connection refused (os error 61)` or `timeout: global`, which names no URL.
- **`--timeout` bounds the command**, as in every other command. Requests start until `--timeout` minus the closing reserve of `compare` runs out, each with the time that is left as its `timeout_global`, so a request in flight is cut off then. A separate limit per request was left out: one limit is what an agent needs to plan, and a request that hangs still ends at the deadline.
- **Concurrency is threads.** `--concurrency` workers, 1 by default and at most 64, run on `std::thread::scope` and take the next request index from one atomic counter. Each worker keeps its own outcomes, and they are merged in index order at the end, so no lock is shared. An async runtime would add dependencies for at most 64 blocking requests.
- **Every request opens its own connection.** The agent keeps no idle connection. kube-proxy picks an endpoint per connection, so a kept-alive connection would send every request to one Pod and hide the other revision.
- **https:// needs the `tls` feature**, like `--imbh-url`. The default build verifies the certificate chain against the built-in Mozilla roots and the host name. `--imbh-ca-file` does not apply, because the app and `imbhd` can have different issuers. A build with `--no-default-features` rejects `https://` with exit code 2 and says that it has no TLS support.
- **A redirect is not followed.** The 3xx status is counted. Following it could carry the run ID and the headers of `--header`, such as `authorization`, to another host, and the trace of the redirected request would be a different trace.
- **Every request gets a `traceparent`** with a new 128-bit trace ID and 64-bit parent span ID and the sampled flag. The IDs come from the keyed SipHash of `std::collections::hash_map::RandomState` over the request index, which needs no new crate, and neither ID is zero. The trace ID of a 5xx response appears in `evidence`. The other trace IDs are not printed: 100000 of them would make an object of megabytes, and `compare` already names the failures.

### What send changes in the threat model

`send` is the first command that sends requests to an address other than `--imbh-url`, and the address comes from the caller. `SECURITY.md` has the full model.

- It reaches what the host can reach, including internal addresses. It sends only to `--url`, without following redirects, and never reads the body.
- Text from the app reaches the output only as a status code and as a revision that follows the rule of `--baseline`, so a hostile app cannot write into the report.
- Header values stay out of stdout, stderr, and debug output, but an argument is visible to other users of the host in the process list.
- Like the IMBH client, it follows `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY`, which ureq reads by default.

## The MCP server

`revgate mcp` serves `compare`, `revisions`, `doctor`, and `trace` as MCP tools over stdio, one JSON-RPC message per line. It is in a build with the cargo feature `mcp`, which adds no crate. A build without it rejects `revgate mcp` with exit code 2.

```sh
cargo install revgate --locked --features mcp
revgate mcp --imbh-url http://imbh:4318
```

- **The store is the server's.** The store flags of `mcp`, and their environment variables, name the one store that every tool call reads. A tool has no store argument, and the ClickHouse password comes only from `REVGATE_CLICKHOUSE_PASSWORD` of the server process. A client cannot point a call at another host.
- **A tool is its command.** The arguments of a tool are the flags of its command that `--help` shows, minus the store flags, `--output`, `--cluster`, and `--kube-context`, so the input schema follows the clap definition and cannot drift from it. A test compares each input schema with `--help`. The server turns the arguments into a command line with each value after `=`, as in `--route=-x`, so a value that starts with a dash stays a value, and parses it with the same clap definition as the process arguments.
- **The answer is the report.** The result holds the JSON that `revgate <tool> --output json` prints, byte for byte, as text, and the same object as `structuredContent`. The output schema of each tool is the schema of its command. A test runs every call and the command line of the CLI on the same input and compares the bytes.
- **What a tool error is.** `query_failed` sets `isError`, because the store did not answer and a retry may help. A `regression`, an `inconclusive` verdict, `checks_failed`, and `not_found` are answers, as their exit codes are answers to a script. An argument that clap rejects is a tool error with the message that the CLI prints.
- **Read only.** Every tool has `readOnlyHint` and `idempotentHint`, and no `send`: a tool that sends requests to an app is a choice for a later design, not a default.
- **Text that the app wrote** stays inside JSON strings, as in the CLI, and the description of `trace` tells the model that the span text is data. stderr gets the progress lines of the command, as for the CLI, and never the text of a span.
- **Two protocol revisions.** A request whose `params._meta` names `io.modelcontextprotocol/protocolVersion` is served statelessly by revision 2026-07-28: `server/discover` and every other request carry the version and `io.modelcontextprotocol/clientCapabilities`, a result carries `resultType` and the server info, and another version is error -32022 with the supported versions. Any other request follows revision 2025-11-25, which needs `initialize` first and gets `protocolVersion` 2025-11-25 whatever the client asked for, as that revision allows. Both revisions name the same tools, and both output schemas have `type: "object"` at the root, which 2025-11-25 requires.
- **Bounds.** A line longer than 1 MiB is rejected with -32600 without being held whole, and the server keeps serving. A batch, a non-object, and an ID that is neither a string nor an integer are errors. A notification gets no reply. The server ends with exit code 0 when stdin ends.

| Question | Choice | Rejected |
| --- | --- | --- |
| A feature | `mcp`, off by default, as the direction asks of the MCP server. | In the default build, where a person who never runs an agent would still carry the server. |
| A crate for MCP | None: the protocol over stdio is a loop of JSON lines, and `serde_json` is already here. | An SDK crate, which adds an async runtime and a dependency tree for four tools. |
| The tools | A table built from the clap definition at start. | Tool schemas written by hand next to the clap definition, two copies of one contract. |
| The store | Fixed by the flags of the server. | A store argument on each tool, which would let any prompt that reaches the model send a query, and a password, to any host. |

## Kubernetes

The CLI works with a standard `apps/v1` Deployment. During a RollingUpdate, Pods of both revisions can receive requests at the same time, so a span must say which revision served it.

The sample app in `examples/checkout` reads its `pod-template-hash` label through the Downward API and records the value in the OpenTelemetry resource attribute `k8s.pod.label.pod-template-hash`. The hash changes when only a Pod environment variable changes, so it separates two rollouts of one app version. `service.version` is the app version shown in reports.

```yaml
env:
  - name: POD_TEMPLATE_HASH
    valueFrom:
      fieldRef:
        fieldPath: metadata.labels['pod-template-hash']
```

The sample app also records the namespace, the Deployment name, and the test run ID. It sends traces over OTLP/HTTP protobuf to one `imbhd` instance. `deploy/kind/demo.yaml` is the complete Deployment.

### What a rollout needs from the app

`kubectl rollout status` reports a rollout as complete before kube-proxy stops sending new connections to the old Pods. An app that exits as soon as it receives SIGTERM leaves those connections without an answer. On kind, the first request after `rollout status` hung for 10 seconds until the client gave up. The sample app therefore has a `preStop` sleep of 5 seconds, so an old Pod keeps serving while kube-proxy removes it, and it flushes its spans on SIGTERM. A test that sends requests to one revision also waits until the Pods of every other revision are deleted.

## The query

The CLI sends SQL to `POST /api/query` and reads SERVER spans for one run and the routes of `--route`, with the name of each in the column `route`. It counts each `(trace_id, span_id)` pair once, because an exporter can send the same span again.

| Filter | Where the value lives |
| --- | --- |
| `--route` | The span name, one of the routes: `name IN ('GET /checkout', 'POST /cart')`. The HTTP span conventions name a SERVER span `{method} {http.route}`. |
| `--namespace` | Resource attribute `k8s.namespace.name`. |
| `--deployment` | Resource attribute `k8s.deployment.name`. |
| `--baseline`, `--candidate` | Resource attribute `k8s.pod.label.pod-template-hash`, or the attribute of `--revision-attribute`. |
| `--run-id` | Span attribute `revgate.run_id`, or the attribute of `--run-id-attribute`. |

The status is the span attribute `http.response.status_code`, or the attribute of `--status-attribute`.

### Attribute names

An app that runs only an OpenTelemetry agent records none of the revision, the run ID, and the namespace that revgate filters on. [`collector.md`](collector.md) shows how a Collector adds them. When the spans hold the values under other names, `--revision-attribute`, `--run-id-attribute`, and `--status-attribute` name them, with `REVGATE_*` variables. The defaults are the names above, so a command without the flags sends the same SQL as before the flags existed.

- `AttributeName` in `src/domain.rs` allows 1 to 255 ASCII letters, digits, `.`, `_`, `-`, and `/`. Every attribute name of the OpenTelemetry conventions and every Kubernetes label key with a prefix fits, and no character that ends a SQL literal does.
- `imbhd` takes the name as a SQL literal in `json_get_str` and `json_get_num`, like every other value. ClickHouse takes it as a query parameter in `ResourceAttributes[{revision_attribute:String}]` and the other map reads, so its SQL stays one constant text. Each statement sends only the parameters that its SQL names.
- The flags belong to the store arguments, so every command that reads spans takes them. `trace` reads no run ID and still accepts `--run-id-attribute`, so one set of `REVGATE_*` variables serves a whole job, and a next command can repeat the flags.
- `--run-id-attribute` rejects a name that starts with `http.request.header.`. The instrumentation records a captured header as a list of strings, which never equals `--run-id`. `imbhd` returns null for it, and ClickHouse returns the text `["smoke-42"]`, which matches no run ID and so counts no span without an error.
- `doctor` names the attribute of each check in its output, so the fix it prints is about the name that the command read.
- revgate does not guess another name when the default is missing. A guess would count spans under an attribute that the caller did not choose, and two names that both hold values would need a rule for which one wins.

### How a row is read

The response of `imbhd` is untrusted input. The CLI parses every row into a typed span, and a row that does not parse ends the command with `query_failed` and exit code 4. A wrong verdict is worse than no verdict.

- The trace ID is 32 hexadecimal digits and the span ID is 16, in either case.
- The revision follows the same rule as `--baseline` and `--candidate`.
- The HTTP status is the value of `json_get_num(attributes, 'http.response.status_code')`, and it must be a whole number from 100 to 599. A status of 0 or 700 is not a request that succeeded, so it fails the query. So does null, which `json_get_num` returns for a missing status, a word, or a boolean, and a fraction such as 500.5.
- Rows with the same `(trace_id, span_id)` are one span. When they agree on the revision and the status, the span counts once. When they differ, the query fails and the error names the trace ID and the span ID. A resent span is identical to the first, so a difference means a broken or hostile sender, and the CLI does not guess which row is right. The query has no `ORDER BY`, so a rule that kept the first row would make the tallies depend on the order in which `imbhd` returns the rows.

### Difference from design 0.1

Design 0.1 counted 5xx responses in SQL with `json_get_num(attributes, 'http.response.status_code')`. The CLI selects one row per span instead, with `json_get_num` of the status code, and counts in Rust.

`json_get_num` exists in `imbhd` 0.9.0, although the IMBH documentation does not list it. Counting in SQL is therefore possible. The CLI keeps the row-level query because it needs each `(trace_id, span_id)` pair to count a resent span once, and `imbhd` stores a resent span as a second row. It selects the number alone and not the `attributes` JSON text, so the response does not grow with the other attributes of a span. With the three span attributes of `scripts/send-spans.py`, a row is 121 bytes in place of 226.

A status recorded as a numeric string, such as `"500"`, counts as before, because `json_get_num` reads it as a number. The CLI cannot tell from the row whether the app recorded `500`, `500.0`, `"500"`, or `"5e2"`, so all four count as 500. Before this query, a float or a string with a point or an exponent failed the query.

### What `scripts/verify all` confirms against a real `imbhd`

The script starts `ghcr.io/moriyoshi/imbh:0.9.0`, sends spans over OTLP/HTTP, and runs the built CLI. It confirmed these facts on 2026-11-29:

- `/api/query` answers with a JSON array of row objects.
- `kind` holds the text `SERVER`.
- `json_get_str` treats a key with dots, such as `k8s.namespace.name`, as one key. It returns null for a number.
- `hex(trace_id)` returns 32 lowercase hexadecimal digits with no prefix.
- `attributes` is a flat JSON object, and an integer attribute stays a JSON number.
- `json_get_num` reads a status recorded as the string `"500"` as the number 500, and returns null for the word `"five hundred"`.
- `imbhd` stores a resent span again. The CLI counts it once.
- `imbhd` also stores a span that is sent again with another status as a second row. The CLI reports `query_failed` for it.
- A query error answers with status 400 and `{"error": "..."}`.
- A doubled single quote is the only escape in a string literal. A backslash is a plain character, so `'GET /o\'` is one literal.
- On 2026-11-30, `name IN ('GET /checkout', 'GET /health')` with `GROUP BY name, revision` counted the spans of each route apart, and `name = 'GET /checkout' OR name = 'GET /health'` gave the same counts. `EXPLAIN` of `name IN ('x')` with one literal shows `name = Utf8("x")`. A route with a doubled quote inside the list matched its spans. A query with 64 routes in the list, 64765 bytes of SQL, answered. The `compare-routes-` journeys judge two and three routes, one of them with a quote and backslashes.
- `arrow_cast(start_time, 'Int64')` gives the start in nanoseconds since the Unix epoch, and a row holds it as a JSON integer, such as `1795920847224467001`.
- `GROUP BY`, `min`, and `max` work on the `Int64` cast, and `count(DISTINCT concat(hex(trace_id), hex(span_id)))` counts a resent span once. `count(DISTINCT CASE WHEN ... THEN ... END)` skips the rows where the `CASE` is null.
- `revisions` lists two revisions in the order they were sent, counts a resent span once, and reports the counts and the start times that `imbhd` computes with `GROUP BY`, `count(DISTINCT ...)`, `min`, and `max`.
- Spans that record the revision as the resource attribute `app.revision`, the run ID as `test.run`, and the status as the string attribute `status` count with `--revision-attribute app.revision --run-id-attribute test.run --status-attribute status`, or with the three `REVGATE_*` variables, in `compare`, `revisions`, `doctor`, and `trace`. Without the flags `compare` finds none of them, `doctor` fails `revision_hash`, `run_id`, and `status_code` for each of them, and `trace` shows them with no `http_status`.

Queries sent by hand with `curl` to the same image on 2026-11-29 showed more about `json_get_num`. The spans came from an OTLP request that recorded the status as each kind of value:

- `json_get_num` returns an `f64`. `arrow_typeof` of it is `Float64`, and a row holds it as a JSON number with a point, such as `503.0`.
- `json_get_num` reads a JSON number and a string that parses as a number. `503` gives `503.0`, `500.0` gives `500.0`, and `500.5` gives `500.5`. The strings `"500"`, `"0500"`, `"+500"`, `"500.0"`, and `"5e2"` give `500.0`.
- `json_get_num` returns null for a missing key, a boolean, the empty string, a word such as `"abc"`, and a numeric string with a space, such as `" 500"` or `"500 "`.
- `json_get_num` of a NaN or infinite value, or of the strings `"NaN"` and `"inf"`, puts the bare tokens `NaN` and `inf` in the response. They are not JSON, so the whole response fails to parse and the CLI reports `query_failed`.
- `imbhd` 0.9.0 has no `json_get_int`, `json_get_float`, `json_get`, or `typeof`.

Queries sent by hand with `curl` to the same image on 2026-11-29 showed more about `start_time` and grouping:

- `start_time` is a `Timestamp(ns, "UTC")`. A row holds it as RFC 3339 text with a `Z` and 0, 3, 6, or 9 fraction digits, such as `2026-11-29T02:54:07.224467Z`, `2026-11-29T02:54:07.224467001Z`, and `2023-11-14T22:13:20Z`. The text does not sort in the order of the times, because `07.224467Z` sorts after `07.224467001Z`.
- `min(start_time)` and `max(start_time)` return the same text form.
- `count(DISTINCT (hex(trace_id), hex(span_id)))` fails with `Only identifiers and literals are supported in tuples`.
- `json_get_str(resource, '<missing key>')` is null, so `IS NOT NULL` is false and `IS NULL` is true for every span.

Queries sent by hand with `curl` to the same image on 2026-11-29 showed what `doctor` relies on:

- A boolean column, such as `x IS NOT NULL`, `regexp_like(...)`, `name LIKE ...`, `name ~ ...`, or `starts_with(...)`, arrives as the JSON string `"true"` or `"false"`. `CASE WHEN ... THEN 0 ELSE 1 END` arrives as a JSON integer.
- `json_get_str(attributes, 'revgate.run_id')` is null for a run ID recorded as the integer 42.
- `CASE WHEN abs(json_get_num(...)) < 1e300 THEN json_get_num(...) END` is null for `"NaN"` and `"-inf"`, which otherwise put the bare tokens `NaN` and `-inf` in the response. It keeps `200.0`, and a missing status stays null.
- `substr` and `substring(... from ... for ...)` fail with status 400: `Substring could not be planned by registered expr planner`. `left(text, n)` works and counts characters, not bytes: a name of 605 characters and 1205 bytes became 513 characters and 1021 bytes. `left` of null is null, and `left` keeps control characters.
- `character_length`, `octet_length`, `regexp_replace`, `strpos`, `split_part`, `upper`, `btrim`, and `to_hex` exist. `md5` does not.
- `ORDER BY start_time DESC LIMIT n` returns the `n` latest spans.
- `count(DISTINCT CASE WHEN <rule> THEN concat(hex(trace_id), hex(span_id)) END)` and `min(CASE WHEN <rule> THEN hex(trace_id) END)` work. `array_agg(DISTINCT hex(trace_id))` returns the text `[a, b]` and not a JSON array.
- `doctor` checks spans with a missing hash, a missing run ID, a missing status, a word status, a `"NaN"` status, and a name without a route, each check failing alone, and 10100 spans give `truncated`, in `scripts/verify all`.

### What `scripts/verify all` confirms about a trace

Queries sent by hand with `curl` to `imbhd` 0.9.0 on 2026-11-29, and the `trace` journeys of `scripts/verify all`, showed these facts about the `spans` table and the events of a span:

- `DESCRIBE spans` lists `trace_id` as `FixedSizeBinary(16)`, `span_id` and `parent_span_id` as `FixedSizeBinary(8)`, `name`, `kind`, and `status_code` as `Utf8`, `start_time` as `Timestamp(ns, "UTC")`, `duration_ns` as `UInt64`, `status_message` as nullable `Utf8`, `service` as a nullable dictionary of `Utf8`, `attributes` as `Utf8`, and `events` and `links` as nullable `Utf8`. `information_schema` and `SHOW TABLES` do not exist.
- `trace_id = X'<hex>'` selects the rows of one trace, in either case of the digits. The plan applies it as a filter on the binary column. A literal of another length, or an ID that no span has, gives no rows and no error.
- `hex(parent_span_id)` is null for a root span.
- `kind` holds `UNSPECIFIED`, `INTERNAL`, `SERVER`, `CLIENT`, `PRODUCER`, or `CONSUMER`. `status_code` holds `UNSET`, `OK`, or `ERROR`, and `status_message` is null when the span sent none.
- `service` is the `service.name` resource attribute. It is null when the resource has none, and the empty string when the value is empty.
- `duration_ns` is 0 for a span that ends before it starts.
- `events` is null for a span without events. Otherwise it is the JSON text of an array of objects with `name`, `time` in nanoseconds, and `attributes`. `imbhd` leaves out `attributes` for an event without attributes and `name` for an event with an empty name. An integer attribute stays a JSON number, and a control character is stored escaped, such as `\u0001`.
- `json_get_str` takes a `Utf8` value and one `Utf8` key. It takes no array index and no path, and `json_length`, `json_get_json`, `json_as_text`, and `json_contains` do not exist. The CLI therefore selects `events` whole and reads the exceptions in Rust.
- `imbhd` stores a resent span as a second row with the same events. `trace` counts it once.
- A trace of 81 spans gives 64 spans with `truncated` true, and both failing spans stay in view, one of them the last to start.

## ClickHouse

`compare`, `revisions`, `doctor`, and `trace` can read the spans from ClickHouse in place of `imbhd`: the table that the `clickhouse` exporter of the OpenTelemetry Collector contrib distribution writes. The four commands keep their output, their schemas, their verdicts, and their exit codes. Only the store changes.

```sh
export REVGATE_CLICKHOUSE_USER=revgate_reader
export REVGATE_CLICKHOUSE_PASSWORD='...'
revgate compare --store clickhouse --clickhouse-url http://clickhouse:8123 \
	--namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100
```

| Flag | Variable | Default | Meaning |
| --- | --- | --- | --- |
| `--store` | `REVGATE_STORE` | `imbh` | `imbh`, `clickhouse`, or `tempo`. |
| `--clickhouse-url` | `REVGATE_CLICKHOUSE_URL` | `http://127.0.0.1:8123` | The HTTP interface, `http://` or `https://`. |
| `--clickhouse-ca-file` | `REVGATE_CLICKHOUSE_CA_FILE` | none | The CA file for an `https://` ClickHouse, with the rules of `--imbh-ca-file`. |
| `--clickhouse-database` | `REVGATE_CLICKHOUSE_DATABASE` | `otel` | The `database` setting of the exporter. |
| `--clickhouse-table` | `REVGATE_CLICKHOUSE_TABLE` | `otel_traces` | The `traces_table_name` setting of the exporter. |
| none | `REVGATE_CLICKHOUSE_USER` | none | The user. |
| none | `REVGATE_CLICKHOUSE_PASSWORD` | none | The password. |

What a ClickHouse needs for `revgate`:

- The HTTP interface, port 8123 by default, reachable from where `revgate` runs. The exporter writes over the native protocol on port 9000. `revgate` only reads, and reads over HTTP with the `ureq` client it already has.
- A user that can read the span table and nothing else. `readonly = 1` is enough, because every query is a `SELECT` sent in the body of a POST:

```sql
CREATE USER revgate_reader IDENTIFIED BY '...' SETTINGS readonly = 1;
GRANT SELECT ON otel.otel_traces TO revgate_reader;
```

- The schema that the exporter creates with `create_schema: true`, whose attributes are `Map(LowCardinality(String), String)` columns. The exporter has an option for a schema with the `JSON` type, and `revgate` does not read it.

### Decisions

- **HTTP, not the native protocol.** The exporter writes over the native protocol, and the `clickhouse` crate reads it, but that crate and its async runtime would be new dependencies for four queries. The HTTP interface answers the same SQL with JSON, which `ureq` and `serde_json` already read. ClickHouse support adds no dependency and no cargo feature. Without `--store clickhouse`, no code path reaches it.
- **One port at the level of rows.** `src/store.rs` holds the four queries and the `TraceStore` trait. Each store selects the same columns with the same meaning, so `src/rows.rs` turns the rows of both stores into spans with one set of rules, including the rule that counts each `(trace_id, span_id)` once and fails on rows of one span that differ. Only the SQL, the request, and the shape of the answer differ. [The architecture](architecture.md#when-a-port-arrives) has the reason for a trait over an enum.
- **Constant SQL and query parameters.** The SQL for ClickHouse is built from constant text alone. Every value, the database and the table included, reaches ClickHouse as a `param_<name>` field of the URL that the SQL names as `{name:String}` or `{name:Identifier}`. A value cannot change the SQL, whatever its characters. The domain types still restrict the characters of every value, as for `imbhd`.
- **A backslash is doubled.** ClickHouse reads the value of a query parameter in its escaped text format, where a backslash starts an escape sequence. A route that ends in a backslash fails with `CANNOT_PARSE_ESCAPE_SEQUENCE`, and `\N` reads as the empty string. `clickhouse::param_value` doubles each backslash, so the value arrives as it is. A route of `GET /o'brien\N\` selects its spans in `scripts/verify all`.
- **The routes are one array parameter.** `compare` sends every route in one `{routes:Array(String)}` parameter, so the SQL stays one text for any number of routes. ClickHouse reads an array parameter as an array literal, `['GET /checkout','POST /cart']`, where a backslash escapes the next character inside the quotes. `clickhouse::array_param_value` puts a backslash before each backslash and each quote, once. Doubling them again, as for a `String` parameter, fails with `Cannot read array from text`. A property reads every encoded array back.
- **The database and the table are identifiers.** `--clickhouse-database` and `--clickhouse-table` take 1 to 255 ASCII letters, digits, and underscores, the `Identifier` domain type. ClickHouse quotes an `Identifier` parameter itself.
- **Credentials only from the environment and only in headers.** The user and the password come from `REVGATE_CLICKHOUSE_USER` and `REVGATE_CLICKHOUSE_PASSWORD`. No flag takes them, so they never show in the process list. They travel in the `X-ClickHouse-User` and `X-ClickHouse-Key` headers, never in the URL, which a proxy or an error could log. A `--clickhouse-url` with a user, a password, a query, or a fragment is an argument error, and the message does not repeat the URL. A value that is not UTF-8 or holds a control character is an argument error that names the variable and not the value. An unset or empty variable sends no header. The variables are read only with `--store clickhouse`. A contract test sends a password through every failure path, a refused connection, a 403, a 500, a body that is not JSON, and conflicting rows, and finds it in neither stdout nor stderr. `scripts/verify all` searches every file of its evidence for the password.
- **`FORMAT JSON`, not `JSONEachRow`.** The answer is one object, so an answer that is cut off does not parse, and the command fails with `query_failed`. The rows are its `data` array.
- **POST, not GET.** The SQL is the body of the request and stays out of the URL.

### The query

The SQL for each store selects the same columns. For every command, a row is the one that `src/rows.rs` reads.

| Column or filter | `imbhd` 0.9.0 | The table of the `clickhouse` exporter |
| --- | --- | --- |
| SERVER spans | `kind = 'SERVER'` | `SpanKind = 'Server'` |
| `trace_id`, `span_id` | `hex(trace_id)`, `hex(span_id)` | `TraceId`, `SpanId` |
| `--route`, `name` | `name IN ('a', 'b')` | `SpanName IN {routes:Array(String)}` |
| `--namespace` | `json_get_str(resource, 'k8s.namespace.name')` | `ResourceAttributes['k8s.namespace.name']` |
| `--deployment` | `json_get_str(resource, 'k8s.deployment.name')` | `ResourceAttributes['k8s.deployment.name']` |
| `revision`, `--baseline`, `--candidate` | `json_get_str(resource, 'k8s.pod.label.pod-template-hash')` | `ResourceAttributes[{revision_attribute:String}]` |
| A span with a revision, in `revisions` | `... IS NOT NULL` | `mapContains(ResourceAttributes, {revision_attribute:String})` |
| `--run-id` | `json_get_str(attributes, 'revgate.run_id')` | `SpanAttributes[{run_id_attribute:String}]` |
| `has_run_id`, in `doctor` | `CASE WHEN ... IS NULL THEN 0 ELSE 1 END` | `mapContains(SpanAttributes, {run_id_attribute:String})` |
| `http_status` | `json_get_num(attributes, 'http.response.status_code')`, a number or null | `SpanAttributes[{status_attribute:String}]`, the text of the attribute, empty when it is missing |

The `imbhd` column shows the default names. The three attribute flags replace them, and in ClickHouse the three parameters hold them.
| `start_ns` | `arrow_cast(start_time, 'Int64')` | `toUnixTimestamp64Nano(Timestamp)` |
| `name` and `revision`, in `doctor` | `left(..., 513)`, `left(..., 64)` | `leftUTF8(..., 513)`, `leftUTF8(..., 64)` |
| The latest spans, in `doctor` | `ORDER BY start_time DESC LIMIT 10001` | `ORDER BY Timestamp DESC LIMIT 10001` |
| One trace | `trace_id = X'<id>'` | `TraceId = {trace_id:String}` |
| `parent_span_id` | `hex(parent_span_id)`, null for a root | `nullIf(ParentSpanId, '')` |
| `kind`, `status_code` | `kind`, `status_code` | `upper(SpanKind)`, `upper(StatusCode)` |
| `service` | `service` | `ResourceAttributes['service.name']`, null when the key is missing |
| `duration_ns` | `duration_ns`, 0 for a span that ends before it starts | `Duration`, 0 when it is 2^63 or more |
| `status_message` | `status_message`, null when the span sent none | `nullIf(StatusMessage, '')` |
| `events` | `events`, JSON text | `arrayZip(Events.Name, Events.Attributes)` |

The status column of ClickHouse is text, so `src/rows.rs` reads a text with the `f64` parser of Rust, and a text that does not parse as null. That parser agrees with `json_get_num` on every string that the facts about `imbhd` list: `"500"`, `"0500"`, `"+500"`, `"500.0"`, and `"5e2"` give 500, and `""`, `"abc"`, `" 500"`, and `"500 "` give null. `"NaN"` and `"inf"` parse, and the rule of a status rejects them, as it rejects them from `imbhd`.

### Where the stores differ

- **Every attribute is text in ClickHouse.** The exporter stores an integer attribute 42 as `"42"` and a double 42.5 as `"42.5"`. `json_get_str` of `imbhd` is null for a number. A run ID or a `pod-template-hash` recorded as a number is therefore missing in `imbhd` and present in ClickHouse. `doctor` on `imbhd` counts such a span as one without a run ID. On ClickHouse the span belongs to run `42`. An app that records the run ID as a string sees no difference.
- **Errors name the store and its row.** A row that breaks a rule fails the command on both stores, and the message starts with `IMBH row` or `ClickHouse row`. The stores return rows in different orders, so the row number differs, and for rows of one span that differ, the two stores can name them in the other order.
- **A ClickHouse error carries the start of the SQL.** ClickHouse puts the query in the text of some errors, and the command keeps the first 200 characters of the body, as for `imbhd`. Every control character, line separator, and bidirectional mark of those characters is replaced with U+FFFD, as in the text of a span, so the body cannot start a line of its own on stderr. The message of the Kubernetes API server gets the same treatment. The SQL is constant text, and it holds no value and no credential.

### What `scripts/verify all` confirms against a real ClickHouse

The script starts `clickhouse/clickhouse-server:26.10.12.13-alpine` and `otel/opentelemetry-collector-contrib:0.165.0` with the `clickhouse` exporter, `create_schema: true`, database `otel`, and table `otel_traces`. It sends every span over OTLP/HTTP to both `imbhd` and the Collector, waits until ClickHouse holds as many rows as `imbhd`, and runs each journey of `compare`, `revisions`, `doctor`, and `trace` against both. A `clickhouse-` journey passes when the exit code and the stdout of ClickHouse are byte for byte those of `imbhd`. When `imbhd` fails the query, the ClickHouse error must start with `ClickHouse` and hold the text that the journey wants, with `IMBH` replaced. It confirmed these facts on 2026-11-29, and queries sent by hand with `curl` to the same images showed the rest:

- The exporter creates `otel.otel_traces`, `otel.otel_traces_trace_id_ts`, and the materialized view `otel.otel_traces_trace_id_ts_mv`. The engine of `otel_traces` is `MergeTree`, partitioned by `toDate(Timestamp)` and ordered by `(ServiceName, SpanName, toDateTime(Timestamp))`.
- `DESCRIBE otel.otel_traces` lists `Timestamp` as `DateTime64(9)`, `TraceId`, `SpanId`, `ParentSpanId`, and `StatusMessage` as `String`, `SpanName`, `SpanKind`, `ServiceName`, and `StatusCode` as `LowCardinality(String)`, `ResourceAttributes` and `SpanAttributes` as `Map(LowCardinality(String), String)`, `Duration` as `UInt64`, `Events.Name` as `Array(LowCardinality(String))`, and `Events.Attributes` as `Array(Map(LowCardinality(String), String))`.
- `SpanKind` holds `Server`, `Client`, `Internal`, or `Unspecified`, and `StatusCode` holds `Unset`, `Ok`, or `Error`. `upper` gives the words that `imbhd` stores.
- `TraceId` and `SpanId` are lowercase hexadecimal digits. `ParentSpanId` of a root span and `StatusMessage` of a span without a message are the empty string.
- An integer attribute 200 is `"200"`, a double 500.0 is `"500"`, a double 42.5 is `"42.5"`, and the string `"500.0"` stays `"500.0"`. A missing key reads as the empty string from `Map[...]`, and `mapContains` tells it apart. Without `service.name`, `ServiceName` is the empty string and the key is missing.
- A map read whose key is a query parameter, such as `SpanAttributes[{status_attribute:String}]` and `mapContains(ResourceAttributes, {revision_attribute:String})`, reads the key that the parameter holds. The journeys with the attribute flags give the stdout of `imbhd`.
- The exporter stores a resent span as a second row, and a span sent again with another status as a second row that differs. `compare` counts the first once and fails on the second, as for `imbhd`.
- A span that ends 5 ns before it starts has `Duration` 18446744073709551611. `if(Duration < 9223372036854775808, Duration, 0)` gives 0, as `imbhd` does.
- `toUnixTimestamp64Nano(Timestamp)` keeps the nanoseconds that the span sent.
- With the default settings, a `FORMAT JSON` answer is an object with `meta`, `data`, `rows`, and `statistics`. An `Int64` or `UInt64` is a bare JSON number, because `output_format_json_quote_64bit_integers` is 0. `mapContains` is a `UInt8`, 0 or 1. `if(..., ..., NULL)` and `nullIf` give null.
- `arrayZip(Events.Name, Events.Attributes)` is an array of `[name, {attributes}]` pairs, and `[]` for a span without events.
- `{database:Identifier}.{table:Identifier}` names the table, and ClickHouse quotes the name. A table that does not exist answers 404 with `Code: 60`.
- `leftUTF8` counts code points, as `left` of `imbhd` counts characters. `left` of ClickHouse counts bytes.
- A wrong password answers 403 with `Code: 516`. The message names the user and not the password.
- A user with `readonly = 1` and `SELECT` on the table runs every query, its parameters included.
- `GET /o'brien\N\` as a route, with its backslashes doubled, selects the spans of that name.
- On 2026-11-30, `SpanName IN {routes:Array(String)}` and `has({routes:Array(String)}, SpanName)` selected the spans of each route of the parameter. 14 routes with a quote, a backslash, `\N`, `,`, `[`, `]`, `"`, a tab written as `\t`, `''`, a trailing backslash, `%41+b&c=d`, spaces at both ends, and letters outside ASCII came back as they were sent, encoded by `array_param_value`. The same values with each backslash doubled again failed with `Cannot read array from text`. The server has `http_max_field_value_size` 131072, `http_max_uri_size` 1048576, and `http_max_fields` 1000. A parameter of 131072 bytes after URL encoding passed and one of 131073 failed with `Field value too long`. 32 routes of 509 quotes and three digits took 98115 bytes and passed, and 43 took 131841 bytes and failed. `compare-routes-` journeys judge two and three routes, one of them with a quote and backslashes, with the stdout of `imbhd`.
- The `https://` journeys go through an nginx proxy in front of ClickHouse with a private CA. `--clickhouse-ca-file` passes, no CA file fails with `UnknownIssuer`, and `--imbh-ca-file` does not make ClickHouse trusted.

### Limits

- The queries have no time range, as for `imbhd`. On a large table, `compare`, `revisions`, and `doctor` read every span that matches their filters. The TTL of the exporter bounds the table.
- A server whose profile sets `output_format_json_quote_64bit_integers` to 1 sends `start_ns` and `duration_ns` as strings. A `readonly = 1` user cannot change that setting per query, so the command fails with `query_failed` and does not guess.
- The schema with the `JSON` type, and tables that the exporter did not create, are not read.
- The routes travel in the URL. A proxy in front of ClickHouse with a smaller limit on the request line, such as the 8 KiB of the nginx default `large_client_header_buffers`, can reject a long list of long routes, and the command fails with `query_failed`.

## Tempo

`compare`, `revisions`, `doctor`, and `trace` can read the spans from Grafana Tempo with `--store tempo`. The four commands keep their output, their schemas, their verdicts, and their exit codes. Only the store changes.

```sh
revgate compare --store tempo --tempo-url http://tempo:3200 \
	--namespace demo --deployment checkout --run-id smoke-42 --route 'GET /checkout' \
	--baseline 64b8d95f77 --candidate 75bc9649b6 --expected-per-revision 100
```

| Flag | Variable | Default | Meaning |
| --- | --- | --- | --- |
| `--tempo-url` | `REVGATE_TEMPO_URL` | `http://127.0.0.1:3200` | The HTTP API, `http://` or `https://`, without a user, a password, a query, or a fragment. |
| `--tempo-ca-file` | `REVGATE_TEMPO_CA_FILE` | none | The CA file for an `https://` Tempo, with the rules of `--imbh-ca-file`. |
| `--tempo-window` | `REVGATE_TEMPO_WINDOW` | `1h` | How far back each search looks from now, `1s` to `168h`. |

### Decisions

- **The search API, not SQL.** `compare`, `revisions`, and `doctor` send one TraceQL query to `GET /api/search` with `| select(...)`, which returns the selected attributes of each matching span. `trace` reads `GET /api/v2/traces/<id>`. Tempo support adds no dependency and no cargo feature. Without `--store tempo`, no code path reaches it.
- **Every value is a quoted TraceQL string.** `tempo::string` puts each value in double quotes and a backslash before each backslash and each quote. The attribute names are quoted the same way, as in `span."revgate.run_id"`. A route of `GET /a"b\c` selects its spans.
- **A window that ends now.** A search covers `--tempo-window` back from the second after now. Tempo rejects a search longer than 168 hours, so the flag takes no more. The run of a rollout check is minutes old, and one hour keeps the search small.
- **A cut answer is an error.** A search returns at most `limit` traces and at most `spss` matching spans of each trace, and Tempo says nothing when it cuts. `revgate` asks for 100000 traces and 100 spans, and fails with `query_failed` when the answer holds 100000 traces or a trace whose `matched` is more than the spans it shows. `doctor` reads the 10001 latest traces and marks such an answer `truncated`, as it does past 10000 spans.
- **The trace ID gets its leading zeros back.** A search answer leaves out the leading zeros of a trace ID. `revgate` pads it to 32 digits. A span ID keeps its zeros.
- **No credential.** `revgate` sends no header to Tempo. A Tempo behind a proxy that asks for a token or a tenant header rejects it.

### The query

| Filter or field | TraceQL or answer |
| --- | --- |
| SERVER spans | `kind = server` |
| `--namespace`, `--deployment` | `resource."k8s.namespace.name" = "demo"`, `resource."k8s.deployment.name" = "checkout"` |
| `--route`, `name` | `(name = "a" \|\| name = "b")`, and the `name` of each span |
| `revision`, `--baseline`, `--candidate` | `resource."k8s.pod.label.pod-template-hash"`, selected |
| A span with a revision, in `revisions` | `resource."k8s.pod.label.pod-template-hash" != nil` |
| `--run-id` | `span."revgate.run_id" = "smoke-42"` |
| Spans without a run ID or of the run, in `doctor` | `(span."revgate.run_id" = "smoke-42" \|\| span."revgate.run_id" = nil)` |
| `has_run_id`, in `doctor` | The run ID attribute is in the answer |
| `http_status` | `span."http.response.status_code"`, selected: an `intValue`, or `"nil"` |
| `trace_id`, `span_id` | `traceID` padded to 32 digits, `spanID` |
| `start_ns`, `duration_ns` | `startTimeUnixNano`, `durationNanos` |
| `name` and `revision`, in `doctor` | The first 513 and 64 characters |
| The latest spans, in `doctor` | The traces of the answer, newest first, up to 10001 |
| One trace | `GET /api/v2/traces/<id>`, a 404 for a trace that Tempo does not hold |
| `trace_id`, `span_id`, `parent_span_id` of a trace | Base64 of the bytes, decoded to hexadecimal |
| `kind`, `status_code` of a trace | `SPAN_KIND_SERVER`, `STATUS_CODE_ERROR`, without the prefix, `UNSPECIFIED` and `UNSET` when missing |
| `duration_ns` of a trace | `endTimeUnixNano - startTimeUnixNano`, 0 for a span that ends before it starts |

The three attribute flags replace the default names.

### Where the stores differ

- **A status that is not an integer has no value in a search.** `select` shows the string `"500"` and the double `500.0` as `{"stringValue": "nil"}`, as it shows a missing attribute. `compare` and `revisions` fail with `query_failed`, as for a missing status, and `doctor` counts the span under `status_code`. `imbhd` and ClickHouse read the string `"500"` as 500. Record the status as an integer, as the OpenTelemetry semantic conventions say.
- **A run ID of `doctor` that Tempo shows as `"nil"` is missing.** `doctor --run-id` asks for the spans of the run or without a run ID, and Tempo then shows a missing run ID as the string `"nil"`. A run ID that is the word `nil` reads as missing on Tempo.
- **`doctor` past 10000 spans reads other spans.** `imbhd` and ClickHouse read the 10001 latest spans. Tempo answers with the 10001 traces that it found first, so the spans differ and a resent span can take two of the places. The checks still read only spans of the Deployment, and the report is `truncated`.
- **Errors name Tempo and the URL.** A Tempo error is `Tempo answered <code> at <url>/api/search: ` and the first 200 characters of the body, cleaned as for the other stores.

### What `scripts/verify all` confirms against a real Tempo

The script starts `grafana/tempo:3.1.1` with local storage and `max_traces_per_user: 0`, and the Collector exports every span to it over OTLP/HTTP as well as to ClickHouse. It waits until `{ } | count_over_time()` on `/api/metrics/query` counts as many spans as `imbhd` holds, and runs each journey of `compare`, `revisions`, `doctor`, `trace`, and the MCP server against Tempo. A `tempo-` journey passes as a `clickhouse-` journey does. `tempo_differs` in the script names the two journeys where Tempo gives another result, and what it must give. It confirmed these facts on 2026-12-02, and queries sent by hand with `curl` to the same image showed the rest:

- `GET /api/search` takes `q`, `limit`, `spss`, `start`, and `end` in seconds, and answers `{"traces": [...]}`. Each trace has `traceID`, `spanSet`, and `spanSets`, and each span set has `spans` and `matched`. A span has `spanID`, `name`, `startTimeUnixNano`, `durationNanos`, and `attributes`, which hold `kind`, the attributes of the filter, and the selected attributes, by their names without `span.` or `resource.`.
- `select` shows an integer attribute as `{"intValue": "503"}`, and the string `"503"` and the double `200.5` as `{"stringValue": "nil"}`. A missing `http.response.status_code`, and a missing attribute that the filter compared with `nil`, also show as `"nil"`. Another missing attribute, such as the run ID or the revision, is left out. A filter `= "503"` still finds the string.
- The counts are exact. A search of 600 spans returned 600, and spans of another run, another route, and another Deployment were left out.
- The answer has no sign that it was cut. With more traces than `limit`, it holds `limit` traces, and `completedJobs` equals `totalJobs`. A trace of 101 matching spans with `spss` 100 shows 100 spans and `matched` 101. With more traces than `limit`, the answer holds the traces that Tempo found first, which are not the latest: `doctor-truncated` read 10001 traces among which resent spans repeat, and counted 9990 spans where `imbhd` counts 10000.
- `limit` takes at most 262144, and 0 is rejected. A search of more than 168 hours is rejected.
- A search answer leaves out the leading zeros of `traceID`: `000a8df0…` comes back as `a8df0…`. `spanID` keeps them.
- A route of `GET /a"b\c` with a backslash before the quote and the backslash selects its spans.
- A new span shows in a search some seconds after Tempo receives it, and up to tens of seconds under load. The polling of `compare` covers it.
- A search answer is large. The search of `compare-ten-thousand-requests-resolve`, 20000 traces with one span each, answered 12.5 MB in 1.4 seconds on a laptop, and the debug build of `compare` took 2.5 seconds in all. On a CI runner it passed the `--timeout 3s` of the other journeys and was `query_failed`, so the two journeys of 10000 requests use `--timeout 30s` for every store.
- `GET /api/v2/traces/<id>` answers `{"trace": {"resourceSpans": [...]}}` in OTLP JSON. `traceId`, `spanId`, and `parentSpanId` are base64 of the bytes, `kind` is a name such as `SPAN_KIND_SERVER`, and `status` is `{}` for an unset status or `{"code": "STATUS_CODE_ERROR", "message": "boom"}`. The `exception` event keeps its attributes. A trace that Tempo does not hold answers 404.
- With the default overrides, Tempo keeps 10000 live traces and counts the spans of the others in `tempo_discarded_spans_total{reason="live_traces_exceeded"}`. The journeys send more than 35000 spans, and 25148 were dropped before the script raised the limit.
- `{ } | count_over_time()` on `/api/metrics/query` counts every span that the search reads, 15000 of 15000 traces sent at once.

### Limits

- Tempo keeps at most `max_traces_per_user` live traces per tenant, 10000 by default, and drops the spans of other traces with the reason `live_traces_exceeded` in `tempo_discarded_spans_total`. A run that sends more requests in the ingestion window than that loses spans, and `compare` reports `inconclusive`. Raise the limit for a run of that size.
- A new span shows in a search some seconds after Tempo receives it. `compare` polls until `--timeout`, so give it a timeout of 30 seconds or more.
- Each search reads every span in the window that matches its filters.
- The status must be an integer attribute.

## TLS

`--imbh-url` and `--clickhouse-url` accept `https://` in the default build, because `imbhd` has no TLS of its own and is often reached through a proxy that terminates TLS. The default feature `tls` turns on the `rustls` feature of ureq 3.6.0: rustls 0.23 with the AWS-LC cryptography provider and the Mozilla root certificates of `webpki-roots` 1.0, compiled into the binary.

- The CLI verifies the certificate chain and the host name. There is no option to turn the check off.
- `--imbh-ca-file` and `--clickhouse-ca-file` name a PEM file of CA certificates, at most 1 MiB, that replaces the built-in roots for that store. `store::CaCertificates::read` reads it while the arguments are parsed, so a file that cannot be read, is larger, does not parse as PEM, or holds no certificate is an argument error with exit code 2. The limit keeps a path such as `/dev/zero` from filling memory.
- ureq 3.6.0 takes one `RootCerts` value per agent: specific certificates, the platform verifier, or the Mozilla roots. It cannot add certificates to the Mozilla roots or to the platform verifier. The CLI could merge the two only by building the Mozilla certificates from the `webpki-root-certs` crate into one specific list. It does not, because one proxy in front of one `imbhd` has one issuer. `curl --cacert` also replaces its roots.
- `timeout_global` of ureq covers the TCP connect and the TLS handshake. A contract test holds a server that accepts the connection and never answers the handshake, and `compare --timeout 1s` ends with exit code 4 within 1.8 seconds.
- A failed check is `query_failed` with exit code 4. `error` carries the message of rustls, such as `invalid peer certificate: UnknownIssuer`, `invalid peer certificate: BadSignature`, or a message with `not valid for name`.
- A build with `--no-default-features` has no TLS crate in its dependency tree. It rejects `https://` and both CA files with exit code 2, and the message says that the build has no TLS support.

### Why rustls with ring

The measurements below describe the original 0.6.0 choice. Starting in 0.7.0, ureq 3.6 selects AWS-LC with its rustls feature. The Kubernetes client and TLS test server use the same provider to keep selection unambiguous. This increases the build cost shown by the earlier comparison. AWS-LC runs locally and requires no cloud access. The TLS-free CLI remains available with `--no-default-features`.

The candidates were measured on 2026-11-29 in copies of the crate that differed only in the TLS setup, on macOS 26.6 on an Apple M3 Max with rustc 1.100.0. A crate count is the number of distinct packages in `cargo tree -e normal,build` for the target. The size is the `cargo build --release` binary for `aarch64-apple-darwin`, unstripped and stripped. The build time is a clean `cargo build --release --locked` with a new target directory and a warm crate cache, as CPU time (user plus system) and wall time, the median of 3 runs on a machine that other jobs shared, with a 1-minute load average between 28 and 38. The wall time varies by a few seconds between runs, and the CPU time by about one second. TLS adds about 22 s of CPU time and 4 s of wall time to a clean release build.

| Setup | ureq features | Crates, macOS / Linux | `Cargo.lock` entries | Binary, unstripped / stripped | Clean build, CPU / wall | Licenses to add to `deny.toml` | Needs at build time |
| --- | --- | --- | --- | --- | --- | --- | --- |
| No TLS, before this change | none | 34 / 34 | 112 | 1.92 MB / 1.51 MB | 30.1 s / 9.5 s | none | Rust |
| rustls, ring, Mozilla roots (chosen) | `rustls` | 49 / 49 | 135 | 3.54 MB / 2.82 MB | 52.5 s / 13.6 s | ISC, BSD-3-Clause, CDLA-Permissive-2.0 | Rust and the C compiler that links it |
| rustls, ring, platform verifier | `rustls-no-provider`, `_ring`, `platform-verifier` | 54 / 51 | 158 | 3.54 MB / 2.80 MB | 54.1 s / 11.8 s | ISC, BSD-3-Clause | Rust and the C compiler that links it |
| rustls, aws-lc-rs, Mozilla roots | `rustls-no-provider`, `rustls-webpki-roots`, and rustls with `aws_lc_rs` | 53 / 53 | 142 | 5.07 MB / 4.27 MB | 89.9 s / 26.1 s | ISC, BSD-3-Clause, CDLA-Permissive-2.0 | a C compiler, and CMake on some targets |
| native-tls | `native-tls` | 54 / 56 | 140 | 2.24 MB / 1.77 MB | 39.5 s / 8.7 s | CDLA-Permissive-2.0 | OpenSSL headers and `pkg-config` on Linux |

- **native-tls** links OpenSSL on Linux through `openssl-sys`. The release runners would need `libssl-dev` and `pkg-config`, and the binary would depend on the `libssl` of the machine that runs it. Its macOS binary is small because Security.framework is a system library.
- **aws-lc-rs** compiles the C sources of AWS-LC. Its binary is 1.5 MB larger than ring, and its clean build took 1.7 times the CPU time and 1.9 times the wall time.
- **The platform verifier** trusts the store of the system: the keychain on macOS and the files of `openssl-probe` on Linux. A verdict would then depend on the machine, and a CA in the system store would still be a separate setting from `--imbh-ca-file`, because ureq cannot combine them. Its `Cargo.lock` has 23 more entries than the chosen setup, among them `jni` for Android, `schannel` for Windows, and `security-framework` for macOS.
- **ring** compiles C and assembly with the `cc` crate. On the three release targets that is the C compiler that already links Rust: `cc` from the GNU toolchain on Linux, and clang from the Xcode command line tools on macOS. It needs no CMake, Perl, NASM, or Go. In `rust:1.100.0-slim-trixie`, which has `cc` and no CMake or `pkg-config`, a release build succeeded for Linux ARM64 on an ARM64 host, and for Linux x86-64 with the cross compiler `gcc-x86-64-linux-gnu`.

Every candidate built with Rust 1.85. The licenses that `deny.toml` adds for the chosen setup:

- `ISC`: ring (`Apache-2.0 AND ISC`), `untrusted`, and `rustls-webpki`.
- `BSD-3-Clause`: `subtle`, which rustls uses for constant-time comparison.
- `CDLA-Permissive-2.0`: `webpki-roots`, the Mozilla root certificates as data.

## Reproduction test

`scripts/verify-kind all` runs the Rust rollout tests on kind. The PR and Action jobs use the Rust checkout service. The separate `scripts/verify-kind collector` run verifies Spring Boot auto-instrumentation and Collector enrichment, so a failure to fetch the Java agent cannot block Rust rollout checks. It creates a cluster from a pinned kind v0.33.0 node image, deploys `imbhd` 0.9.0 and the sample app from `deploy/kind/demo.yaml`, and runs the built CLI on the host against `imbhd` through a NodePort. The checkout Deployment has two replicas and a RollingUpdate with `maxSurge: 1` and `maxUnavailable: 0`.

Every revision differs from the one before only in an environment variable, `FAIL_PERCENT`, `ROLLOUT`, or `DELAY_MS`, which `kubectl set env` changes. The image and `service.version` stay the same. The test confirms each rollout with `kubectl rollout status`, waits until the Pods of every other revision are deleted, and reads the revision from the `pod-template-hash` label of the ReplicaSet. The sender sends `GET /checkout?i=<n>` with the run ID and a `traceparent`, and records the real status, the `x-revgate-revision` response header, and the trace ID of every request. The test fails when a tally, the status, the exit code, `delta_pp`, or an `evidence` trace ID differs from what the sender recorded.

| Situation | Expected result | How the test makes it |
| --- | --- | --- |
| 100 requests each, zero 5xx on both | `pass`, exit code 0 | Two rollouts with `FAIL_PERCENT=0` and different `ROLLOUT` values. |
| 100 requests each, 5xx rises from 0 to 10 | `regression`, +10 percentage points, candidate failure trace IDs, exit code 1 | The candidate rollout sets `FAIL_PERCENT=10`, so indexes 0 to 9 of 100 answer 500. |
| Only 80 candidate traces arrive before the timeout | `inconclusive`, expected 100 and observed 80, exit code 3 | The sender sends 80 requests to the candidate, and `--timeout 15s` must hold for the wall time of the command. |
| 100 requests each, the candidate waits 50 ms on each | `regression` of `p95_latency` with `--max-p95-increase-pct 20`, `delta_pp` 0, exit code 1 | The candidate rollout sets `DELAY_MS=50`, and the sample app sleeps that long inside the span of every `/checkout` request. |
| Both revisions serve requests at once and a span is sent twice | Counts are per serving revision. The repeated span counts once. | See below. |

The last row needs two revisions behind one Service at a known moment. The test sets `minReadySeconds: 3600` and `progressDeadlineSeconds: 3700`, then changes the template. With `maxSurge: 1` and `maxUnavailable: 0`, the controller starts one new Pod and keeps both old Pods until the new Pod has been ready for an hour. The test waits until the new Pod is ready, pauses the rollout with `kubectl rollout pause`, and probes `/healthz` through the Service until both revisions have answered. It then sends 200 requests, and kube-proxy splits them between the revisions. The OpenTelemetry SDK does not resend a span on request, so `scripts/kind-traffic.py resend` reads 20 stored spans of the run from `imbhd` and posts them again with the same trace ID, span ID, resource, and attributes. The test checks that `imbhd` holds 220 rows and that `compare` counts the 200 requests of the sender. A fifth journey checks the attributes of every span that the app stored for the first row.

A sixth journey, `kind-revisions`, runs `revisions` on the paused rollout. It sends 20 requests of its own run before the template changes, while only the baseline serves, and 40 more while both revisions serve. `revisions` must list the baseline and then the candidate, with the tallies that the sender saw, and in the order of the `deployment.kubernetes.io/revision` annotations of the ReplicaSets that have ready Pods.

A seventh journey, `kind-doctor`, runs `doctor` with the run ID and the route of a test run on the sample app, and every check must pass. The journey passes `--route`, because the readiness probe requests `/healthz` every second without `x-revgate-run-id`, so the app records those SERVER spans without a run ID, and the `run_id` check would count them.

An eighth journey, `kind-trace`, runs `trace` on the first `evidence` trace ID of the regression row. The sample app records an `exception` event and the status `Error` on every request that it fails on purpose, with a message that names the request index. The SERVER span of the trace must hold that message for the index that the sender logged with the trace ID. On 2026-11-29 on Kubernetes 1.37.0 it did, and the trace held that one span: its parent is the span ID of the `traceparent` that the sender made up, which no exporter sent.

A ninth journey, `kind-revisions-cluster`, runs `revisions --cluster` on the same paused rollout with the build that has the `kubernetes` feature, the kubeconfig that kind wrote, and `--kube-context kind-<name>`. The span fields of every revision must equal the report of `kind-revisions`. The `replica_set` of every revision and the `without_spans` list must equal what `kubectl get replicasets --output json` shows for the ReplicaSets that the Deployment controls, read before and after the command, and both revisions of the rollout must have ready replicas. The ReplicaSets of the earlier journeys served no span of the run, so `without_spans` is not empty.

The journey `kind-compare-cluster` runs `compare --cluster` without `--baseline` and `--candidate` on the paused rollout of `kind-send`. The cluster must choose the two revisions of that rollout, the candidate must carry the revision of the Deployment, the baseline must be the highest lower revision with replicas in `kubectl get replicasets`, `cluster` must equal the ReplicaSets that `kubectl` reads, and the counts must equal those of the `compare` of `kind-send` with both revisions given. After the rollout resumes and finishes, `kind-compare-cluster-finished` must give `cluster_failed`, exit code 7, and `no rollout is in progress`, while `kubectl` shows no lower ReplicaSet with replicas.

A tenth journey, `kind-send`, uses `revgate send` and no other sender on the same paused rollout. It sends 100 requests of `GET /checkout?i=50`, which both revisions answer with 200, and 100 of `GET /checkout?i=5` with `--concurrency 4`, which the candidate with `FAIL_PERCENT=10` answers with 500. `compare` with the smaller `answered` of the two revisions as `--expected-per-revision` must report `regression`. The journey checks that `imbhd` stores one span per answered request of each revision with the 5xx count of `send`, that `compare` counts the same, and that the `evidence` of `compare` is the first three candidate trace IDs that `send` printed. On 2026-11-29 on Kubernetes 1.37.0, kube-proxy sent 135 of the 200 requests to the baseline and 65 to the candidate, `imbhd` stored exactly those spans with the 36 failures that `send` counted, and `compare` reported `regression` with `--expected-per-revision 65`.

The gate journeys run after the example journeys, with the build that has the `kubernetes` feature and a kubeconfig that holds only the token of the ServiceAccount of `examples/rollout/gate-rbac.yaml`. `kind-gate-rbac` applies that file and checks with `kubectl auth can-i` that the ServiceAccount can `get` and `update` Deployments and `list` ReplicaSets, and cannot `patch`, `delete`, or `create` Deployments, `get` or `update` ReplicaSets, `get` Pods, or `list` Secrets. The journeys hold a rollout of `FAIL_PERCENT=10` with `minReadySeconds` 3600, pause it once a candidate Pod is ready, set `minReadySeconds` back to 0 while it stays paused, and probe until both revisions answer. `kind-gate-dry-run` runs `gate --dry-run` with 200 requests of `GET /checkout?i=5`, which the candidate fails: it must exit 1 with `action` `undo` and `applied` false, and the generation, the spec, and the pause of the Deployment must not change. `kind-gate-undo` runs the same `gate` without `--dry-run`: it must exit 1 with `applied` true, and once `kubectl rollout status` ends, the revision of the Deployment must be the baseline ReplicaSet, which runs 2 of 2 Pods, with the template of the baseline and no pause. `kind-gate-resume` holds a second rollout and runs `gate` with `GET /checkout?i=50`, which both revisions answer with 200: it must exit 0 with `action` `resume`, and the candidate must run 2 of 2 Pods and the baseline none. On 2026-12-02 on Kubernetes 1.37.0, all four passed on the first run, and the undo brought back ReplicaSet `544595747f` under revision 16.

The `kind-example-` journeys run `examples/rollout/deployment.sh` as it is written, with the `kubectl` and the `jq` of the host and the kubeconfig that kind writes. The script holds the rollout with the same `minReadySeconds` of 3600 and `kubectl rollout pause`, and `examples/rollout/judge.sh` probes, sends with `revgate send`, and judges with `compare`. `kind-example-continued` must end with exit code 0 and the candidate on every Pod, `kind-example-undone` with exit code 1 and the baseline on every Pod after `kubectl rollout undo`, and `kind-example-held` with exit code 3 and the rollout still paused with both revisions, because `compare` reports `query_failed` for an `imbhd` URL at a closed port. Each must set `minReadySeconds` and `progressDeadlineSeconds` back to 0 and 600. [Gate a rollout](rollouts.md) explains the script.

The `kind-argo-rollouts-` journeys install Argo Rollouts v1.10.2 and run the Rollout `checkout-canary` of `deploy/kind/argo-rollouts.yaml`, whose analysis step runs `judge.sh` as a Job from an image built from `examples/rollout/argo-rollouts/Dockerfile`. A pass must promote the canary, and a regression and a `query_failed` must abort the Rollout and keep the stable revision.

`tests/` runs these five rows against a fake `imbhd`, and `scripts/verify all` runs the first four against a real `imbhd` with spans that a script sends. `scripts/verify all` also runs `send` against a stand-in app that answers as two revisions and posts the SERVER span of each request to `imbhd`, then judges the run with `compare` and checks the same counts as `kind-send`.

### What `scripts/verify-kind all` confirmed

On 2026-11-29 the test passed on Kubernetes 1.37.0 (`kindest/node:v1.37.0@sha256:a1ed56cf...`) and 1.35.8 (`kindest/node:v1.35.8@sha256:07b2536e...`), with one cluster of each version running at the same time. The Kubernetes project maintained versions 1.35 to 1.37 on 2026-11-28.

- The Downward API value `metadata.labels['pod-template-hash']` equals the label of the ReplicaSet, and every span of a Pod carries it.
- A change of one environment variable gives a new `pod-template-hash`. A change back to an earlier template scales up the earlier ReplicaSet, and the hash returns.
- The hash of one template differs between the two versions, and is the same in two clusters of one version. With `FAIL_PERCENT=0` and `ROLLOUT=1` it was `85c9496494` on 1.37.0 and `86c4789f4b` on 1.35.8. A hash is not portable between clusters of different versions, so read it from the cluster under test.
- The OpenTelemetry Rust SDK 0.33 with the OTLP/HTTP protobuf exporter, the always-on sampler, and a batch processor delivered one SERVER span per request. `imbhd` stored the integer `http.response.status_code` as a JSON number and the trace ID of the incoming `traceparent`.
- In the spans that `revisions` and `trace` read back on 2026-11-29, `start_time` had nanosecond precision, such as `2026-11-29T04:52:57.706568612Z`. The resent spans carry that value.
- `kubectl rollout status` on both versions also waits while old Pods terminate. It still finishes before kube-proxy stops routing to them. Without the `preStop` sleep, a request sent right after it hung for 10 seconds.
- On 1.35.8, 200 requests sent right after the EndpointSlice listed the new Pod as ready all reached the old Pods. kube-proxy routes to a new endpoint some time after the EndpointSlice lists it.
- A Deployment rejects `minReadySeconds` that is not smaller than `progressDeadlineSeconds`.
- During the paused rollout the sender saw splits such as 138 and 62 requests, and `compare` reported the same tallies with the resent spans counted once.

On 2026-11-29 on Kubernetes 1.37.0, with `kubectl` 1.32.1 on the host, the example journeys confirmed these facts about `kubectl`:

- `kubectl rollout undo` of a paused Deployment exits 1 with `you cannot rollback a paused deployment; resume it first with 'kubectl rollout resume' and try again`.
- `kubectl rollout pause` of a paused Deployment exits 1 with `is already paused`, and `kubectl rollout resume` of a Deployment that is not paused exits 1 with `is not paused`.
- `kubectl rollout status` of a paused Deployment whose rollout has finished exits 0.
- A change of the template of a paused Deployment creates no ReplicaSet. Ten seconds after `kubectl set env`, the Deployment still had no ReplicaSet for the new template.
- With `minReadySeconds` raised to 3600 and a baseline whose Pods were a few minutes old, the change gave 3 ready and 0 available replicas and the condition `Available=False` with the reason `MinimumReplicasUnavailable`. The probes of the example journeys still reached both revisions through the Service during such a hold, because an endpoint follows the readiness of a Pod and not `minReadySeconds`.
- `.spec.minReadySeconds` of 0 is absent from the object, so `--output jsonpath='{.spec.minReadySeconds}'` prints nothing.
- With `minReadySeconds` at 3600, `kubectl rollout resume` and then `kubectl rollout undo --to-revision` of the baseline brought back the baseline on both Pods and scaled the candidate to 0 once the fields were set back.
- On macOS, `/bin/sh` is bash 3.2. With `set -e`, `VAR=value ./script && status=0 || status=$?` gave `status` 1, not 126, for a script without its execute bit. dash gave 126. The example therefore acts only when the exit code and the `status` of the report agree.

On the same cluster, Argo Rollouts v1.10.2 confirmed these:

- `kubectl apply` of its `install.yaml` fails for the CRDs `rollouts.argoproj.io` and `analysisruns.argoproj.io` with `metadata.annotations: Too long: may not be more than 262144 bytes`. `kubectl apply --server-side` installs them.
- A Pod of a Rollout carries `rollouts-pod-template-hash` and no `pod-template-hash`. The Downward API value `metadata.labels['rollouts-pod-template-hash']` equals the `podTemplateHashValue` of `Stable` and `Latest` that the analysis arguments receive.
- A `setWeight: 50` step on 2 replicas with `maxSurge: 1` and `maxUnavailable: 0` and no traffic routing ran 1 stable and 1 canary Pod behind one Service. 200 requests split 100 to 100 on one run and 89 to 111 on another.
- A Job that exits 1 makes the metric `Failed`, and with `failureLimit: 0` the Rollout aborts: the canary ReplicaSet goes to 0, the stable one back to 2, the phase is `Degraded`, `status.abort` is true, and `status.currentPodHash` stays the hash of the canary template.
- The phase is `Degraded` before the abort has finished. On Kubernetes 1.35.8, a Rollout that was `Degraded` with 2 ready replicas still had 1 Pod of the canary, while the stable ReplicaSet scaled from 1 to 2. The journeys wait until `status.updatedReplicas` is 0 as well.
- A Job that exits 3, after `compare` reported `query_failed`, makes the metric `Failed` as well, and the Rollout aborts the same way. No run of these journeys gave a metric that was `Inconclusive`.

## The GitHub Action

`action.yml` at the root of the repository is a composite action. It installs revgate, runs `compare`, and sets the verdict as step outputs, so a workflow does not download a binary, check its hash, or read the exit code by hand. It judges and changes nothing: like `compare`, it does not pause, resume, or undo a rollout. [Gate a rollout](rollouts.md) shows where it fits.

The action has two steps. `action/install.sh` installs a release, or takes the path of the `binary` input, and `action/compare.py` runs `compare --output json` and writes the outputs. Every input reaches the steps as an environment variable, never as text inside a `run:` script.

| Output | Value |
| --- | --- |
| `status` | The `status` of the report: `pass`, `regression`, `inconclusive`, or `query_failed`. Empty when `compare` wrote no report, as for an argument error. |
| `exit-code` | The exit code of `compare`. |
| `delta-pp` | The largest `delta_pp` of the judged routes. Empty when no route was judged. |
| `report` | The path of the JSON report in `RUNNER_TEMP`. |
| `binary` | The path of the binary that ran. |

### Decisions

| Question | Choice | Rejected |
| --- | --- | --- |
| Where the SHA-256 comes from | A table in `action/install.sh` holds the SHA-256 of each archive of each version that the action knows. A caller who pins the action to a commit SHA also pins the hashes, and a changed archive fails the step. A version that the table does not hold needs the `sha256` input. For a version that the table holds, the input must equal the table, so it cannot replace a hash. The hashes of 0.3.0, 0.4.0, 0.5.0, and 0.6.0 equal the `.sha256` files of the release, the `digest` that the GitHub API gives for each asset, and the hash of the downloaded archive. | The `.sha256` file of the release, which comes from the same place as the archive, so whoever can replace the archive can replace its hash. The `sha256` input alone, which makes every caller look up and copy three hashes. `cargo install` in the step, which takes minutes and trusts crates.io instead. A build attestation, which the releases do not have. |
| When the step fails | On every result but `pass`: the step exits with the exit code of `compare`. The outputs are written first, so `continue-on-error: true` and the outputs let a caller act on a `regression` or an `inconclusive` result. | A `fail-on` input, which repeats in YAML what `continue-on-error` and `steps.<id>.outputs.status` already say. Failing only on `regression`, which turns a run with too few spans or a store that did not answer into a green check. |
| `delta-pp` of several routes | The largest `delta_pp` of the routes that have one, which is the route nearest to `--max-delta-pp`, or past it. An `inconclusive` route has no `delta_pp` and does not count. The report keeps each route. | Leaving it empty for several routes, which takes the value away when it matters most. A JSON list, which a workflow expression cannot compare with a number. A sum of the routes, which is no rate. |
| Runners | Linux on x86-64 and ARM64 and macOS on Apple silicon, the targets of the release archives. The Linux binaries need glibc 2.34 or later, so `ubuntu-22.04` and later work. Any other runner, such as Windows or macOS on Intel, fails before the download with a message that names the platform and the supported ones. A binary that does not run, such as a Linux binary on glibc 2.31, fails with its error and a message that names glibc 2.34. | Building from source on other runners, which a `binary` input already allows: a caller builds revgate and passes its path. |
| Store settings and the ClickHouse password | The caller sets the `REVGATE_*` variables of `compare` in the `env:` of the step, such as `REVGATE_IMBH_URL` or `REVGATE_STORE`, `REVGATE_CLICKHOUSE_URL`, and `REVGATE_CLICKHOUSE_PASSWORD` from a secret. The action has no input for them. | A `password` input, which the action would have to move into the environment itself and which shows in the inputs of the step. An input for each store flag, which repeats the variables that `compare` already reads. |
| Which version | `0.6.0` by default, the latest release that the table holds. It takes up to 32 lines in `routes`. A caller who wants an earlier release sets `version`, and 0.3.0 rejects two or more routes with exit code 2, which the action reports as `compare exited 2 without a report`. | The latest release, which changes the binary of a caller who pinned the action. |
| How CI uses the action | The `action` job of `ci.yml` runs it with `uses: ./`. zizmor 1.33.1 asks for the `$/` syntax for an action of the same repository in its `self-repository` rule, and actionlint 1.7.12 rejects `$/` as an invalid action. `.github/zizmor.yml` disables that one rule, which is a style advice and no vulnerability, until actionlint accepts `$/`. Every other rule of zizmor runs. | Using `$/` and silencing actionlint; leaving the action out of CI, which would not prove that the inputs of `action.yml` reach the scripts on a real runner. |

### Text from the app and the store

The report holds text that the app under test or the store wrote: a route, a revision, the error of a store that quotes its answer. GitHub reads every line of the log of a step as a possible workflow command. A line that starts with `::`, after spaces, or that holds `##[` anywhere, can set an output, add a mask, or print an annotation, and the runner also splits lines at a carriage return.

`action/compare.py` prints `::stop-commands::<token>` with a token from `secrets.token_hex(16)` before it prints the command line, the stderr of `compare`, and the report, and prints `::<token>::` after them, so the runner processes no command in between. The report is printed with `ensure_ascii`, so a line separator from a span prints as ` `. `compare` writes the error of a store to stderr as it is, so its stderr goes to the same stream and stays inside the stop. Only three outputs come from the report: `status` when it matches `[a-z_]{1,32}`, `delta-pp` as a finite number that Python prints, and `exit-code`. The action refuses to write an output with a line break. `action/install.sh` writes only a path that it built or that has no line break.

### What the tests prove

`scripts/check-action.py`, which `scripts/check.sh` runs, runs both steps against a fake `imbhd` and fake release archives on `file://` URLs, with a fake `uname` for each platform. It reads the log as the runner does: it splits lines at `\r\n`, `\r`, and `\n`, follows `::stop-commands::`, and fails when a line outside the stop is a command other than the ones the action prints. A store that answers 500 with a `::set-output` line, a carriage return, `##[set-output`, `::add-mask::`, and a line separator must leave `delta-pp` empty and add no command. The tests also cover a pass, a regression, an inconclusive run, several routes, a route with a command in its name, a hash mismatch that leaves no file, the table of each target, a version without a hash, a binary that reports another version, an unsupported runner, and the `binary` input.

The `action` job of CI uses the action with `uses: ./` against the kind reproduction. `scripts/verify-kind action-runs` rolls the sample app to a baseline and two candidates and sends 100 requests of a run to each side. The job then uses the action with the pinned 0.6.0 release for a pass, a regression, an inconclusive run, and two routes, with a wrong SHA-256 of the real 0.2.0 archive, and against `scripts/check-action.py hostile-store`, a store that answers with workflow commands. A last step checks the outcome and the outputs of each use. A control step prints a `::set-output` line without a stop and checks that the runner set it, so the hostile check fails if the runner stops reading the command. The job launches its own cluster and runs beside the `kind` jobs, so it adds about six minutes of runner time and no wall time to CI, which waits for the mutation shards.

## Production sampling

A production collector often keeps error traces and drops most successful ones. A span count is then not a request count. In that setup, compute the 5xx rate from HTTP request metrics and use traces only as evidence of failure. This version assumes every trace is kept.

## References

- Deployment and compatibility: [Deployment](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/), [Downward API](https://kubernetes.io/docs/concepts/workloads/pods/downward-api/), [Kubernetes releases](https://kubernetes.io/releases/), [kind v0.33.0](https://github.com/kubernetes-sigs/kind/releases/tag/v0.33.0)
- Collection and query: [OpenTelemetry Rust examples](https://github.com/open-telemetry/opentelemetry-rust/blob/main/examples/README.md), [HTTP span conventions](https://opentelemetry.io/docs/specs/semconv/http/http-spans/), [IMBH server](https://docs.rs/crate/imbh-server/0.9.0)
- Intervals: M. W. Fagerland, S. Lydersen, and P. Laake, [Recommended confidence intervals for two independent binomial proportions](https://doi.org/10.1177/0962280211415469), Statistical Methods in Medical Research 24(2), 2015, pages 224 to 254. A. Agresti and B. Caffo, [Simple and effective confidence intervals for proportions and differences of proportions result from adding two successes and two failures](https://doi.org/10.1080/00031305.2000.10474560), The American Statistician 54(4), 2000, pages 280 to 288. R. G. Newcombe, [Interval estimation for the difference between independent proportions: comparison of eleven methods](https://doi.org/10.1002/(SICI)1097-0258(19980430)17:8%3C873::AID-SIM779%3E3.0.CO;2-I), Statistics in Medicine 17(8), 1998, pages 873 to 890.
- Tests and agent use: [trace-diff](https://github.com/ahmed-hashim-pro/trace-diff) compares OTLP files and has pass and regression CI examples. The [Google Workspace CLI agent guide](https://github.com/googleworkspace/cli/blob/main/CONTEXT.md) is the model for call examples, schema lookup, and output limits.

## Absolute HTTP 5xx ceiling

Each route independently compares integer cross products against an inclusive decimal percentage (0 through 100, up to nine fractional digits). Both revisions need the sample floor for a decision. The optional v1 policy object records the relative verdict and each side's ceiling outcome beside its revision and counts. Update strict schema validators before enabling the option. Omission preserves the v0.6.0 output for complete evidence. A safety correction also applies without flags when IMBH times out with unsettled metrics.

A candidate breach or delta regression takes precedence across routes (exit 1). A bad control in both mode or a short sample otherwise holds (3). Only all passes allow promotion (0). A regression supplies no rollback recommendation. Inspect all controls before choosing a rollback target. Gate and tagged p95 reject this combination.

## Fixed-look confidence policy

--strict requires one preselected look at independent Bernoulli trials with constant rates. Apply the floor and observed checks first. Keep every measured regression. Otherwise require each upper bound to meet its own inclusive margin, or hold with unresolved (exit 3). Gate makes no change on a hold, including dry runs. In every mode, if any requested probe went unanswered, probes_complete=false vetoes a pass and all Deployment writes. The measured rate and confidence describe only observed requests. Tagged p95 is incompatible.

For candidate minus baseline use a one-sided 95% Hoeffding bound in percentage points. Add 100 sqrt(ln(20) (1/nc + 1/nb) / 2) to the observed difference and cap at 100. For each selected absolute limit use a one-sided 95% Clopper-Pearson upper percentage through 64 failures, inverting the binomial lower tail. At zero it is 100 (1 − 0.05^(1/n)). Above 64 failures use the one-sided Hoeffding upper percentage to bound computation. Report the method for each side. These are individual bounds. Route and check multiplicity changes simultaneous coverage. Correlated retries, shared incidents and reused cohorts can invalidate independence. Repeatedly looking until pass inflates false promotion risk. Predeclare the window and routes or use a separate sequential design.

## Aligned Prometheus counters

Use one read-only [instant query](https://prometheus.io/docs/prometheus/latest/querying/api/) with a matrix at the explicit --until. The [range selector or subquery](https://prometheus.io/docs/prometheus/latest/querying/basics/) adds one second to include the left boundary. The contract requires actual fresh cumulative snapshots at every UTC minute boundary, including both endpoints. Do not forward-fill stale data. The result covers increments after start through end. The selector binds the namespace and Deployment, both revisions, and the distinct methods and paths. The [fully anchored matchers](https://prometheus.io/docs/prometheus/latest/querying/basics/#regular-expressions) use only ASCII letters, digits, slash, underscore and hyphen literally. Encode every other character as a hexadecimal RE2 code point with the backslash escaped for the PromQL string. A single raw selector is exact when all methods share the same path set. Otherwise use one selector per method in a single subquery. The shared validator checks the returned pairs again. ClickHouse filters exact pairs in SQL. Keep all Pod UIDs visible to detect unexpected replicas. Use GET for selectors up to 1,024 bytes and form POST to the same read-only endpoint for longer selectors. One global timeout covers all routes. Responses are limited to 16 MiB and 4,096 series. Use HTTPS with verified certificates or loopback HTTP. Redirects are disabled. The optional bearer token comes only from REVGATE_PROMETHEUS_TOKEN.

For different path sets, union the disjoint method groups with [or](https://prometheus.io/docs/prometheus/latest/querying/operators/#logical-set-binary-operators) on instant vectors. A regular instant selector can carry an earlier value forward. Instead, evaluate a 30-second subquery with two disjoint branches on the Prometheus millisecond grid.

- At each UTC minute T, [last_over_time](https://prometheus.io/docs/prometheus/latest/querying/functions/) over 1 ms selects only the sample at T. No earlier scrape can stand in for it.
- At T + 30 seconds, a 59,999 ms range with offset −29,999 ms examines (T, T + 59,999 ms]. Any sample emits a point at the half minute. The existing timestamp and count checks reject this series as a scrape gap. The marker retains all labels so an unexpected Pod remains visible. It contributes no count. There is no marker outside the window.

One query carries all counters, counts and buckets. A backend that rejects this syntax fails the read. Confirm [compatibility and cost](testing.md#mixed-route-snapshot-measurement) before enabling it.

A caller supplies the complete expected pod UID sets from trusted rollout inventory for the entire window. Each pod exports separate preinitialized 5xx and other counters for every route. Missing series, a gap, an empty denominator or any observed reset holds that side at zero usable requests and explains the gap in coverage. A reset and recovery between scrapes is undetectable, so change identity on restart or discard such windows. Reject duplicates, unsupported labels, malformed samples, partial responses and unexpected pods. Sum integer increments per series before combining replicas. No extrapolation, interpolation or fractional rounding. A service-level scrape cannot attribute traffic to revisions. Only use populations with complete instrumentation.

## Live percentile bounds

One aligned read supplies request counters, optional deadline and all selected relative checks. The shared validator compares each cumulative histogram with its request series at every scrape. All selected populations of a route must have matching boundaries. A missing boundary on every replica is indistinguishable from a coarser configuration. Judge only the range supported by the returned boundaries. A changed bucket layout within a window must use a new series identity.

Sum the non-5xx increments for each boundary across the expected Pod inventory. For each side independently, locate the first cumulative count at or above `ceil(p n / 100)` with integer arithmetic. Enclose that bucket between the preceding boundary (zero for the first bucket) and its upper boundary. Keep the lower endpoint in the enclosure to avoid assuming a clock resolution. Never interpolate or average individual Pod quantiles. An infinite upper endpoint holds the check.

The candidate upper bound must be within the allowed increase over the baseline lower bound to pass. Regression requires the candidate lower bound to exceed the allowance on the baseline upper bound. Otherwise hold. Both comparisons reuse the exact tagged arithmetic. A baseline known to be zero admits only a candidate known to be zero. Percentage changes are display values only. Optional bounds extend schema v1. The deadline retains its separate rate status and all-response population.

## Live deadline buckets

The CLI accepts a positive integer deadline in milliseconds and an inclusive minimum candidate percentage. Both populations must be complete and reach the floor. The baseline is contextual. The relative error decision and any absolute error policy remain in force. A known regression dominates a hold on another route. This check is compare-only. Strict confidence cannot be combined with a deadline. Live relative percentile checks can share a deadline snapshot. A bucket fraction cannot recover an exact p95, and a zero baseline duration needs no division here. Tagged p95 retains its existing rule.

Use [classic cumulative histograms](https://prometheus.io/docs/practices/histograms/) in seconds with the same pod, route, revision and status labels and minute boundaries as the counters. Supply http_request_duration_seconds_bucket with le and http_request_duration_seconds_count. Each finite boundary must convert exactly to whole milliseconds. Every required deadline and +Inf bucket must be present on each series. Extra boundaries may differ because only the shared deadline is summed. Reject native histograms, duplicate buckets, decreasing counts across boundaries, inconsistent increments and a mismatch between +Inf, count and the request counter at any scrape. A missing boundary or observed restart holds the measurement. Merge per-pod increments before exact ratio comparison.

Count all observed responses, including 5xx. A cancellation recorded by the server belongs in both the counter and histogram under its response class. Neither unobserved timeouts nor requests lost before reaching the server are measurable here. Check upstream failures separately before promotion.

## Aligned ClickHouse counters

One parameterized SELECT reads both revisions for all requested routes from a dedicated snapshot table or view. The operator supplies an authoritative Pod UID inventory and a stable, fully ingested window. The source must preserve one fresh cumulative sample per UTC minute including both endpoints. A table of sampled spans cannot establish request coverage. Late backfills can change a repeated result. Neither aligned source can detect a reset that recovers between two samples.

ClickHouse sorts the raw points for each series and retains duplicate timestamps. It must fail on overflow and unavailable shards. The client waits for query completion, rejects redirects, exception headers, incomplete JSON and row-count mismatches, and enforces the same 16 MiB and 4,096 series limits as Prometheus. Both sources share replica, counter and coverage checks. The optional v1 rate_from and coverage.source fields identify clickhouse. Only CLI compare exposes this source.

With a deadline, the ClickHouse SELECT includes the cumulative count and all classic buckets in the same query as the request counters. The shared validator compares all three populations at each timestamp before summing replica increments. Without a deadline, the query reads only request counters.

### Pipeline evidence

The [v2 producer contract](../schema/pipeline.v2.json) separates trusted expectations from observed records. A closed window, explicit completion and exact source counts prevent a partial stream from passing at EOF. Replayed baselines use the same validation as current evidence and require a pinned, non-overlapping window. The [pipeline command](usage.md#evaluate-a-finite-pipeline-run) emits a separate v2 result and leaves the compare v1 contract unchanged.

### Rust comparison boundaries

A comparison requires at least one observed route and distinct revisions with at most one HTTP 5xx per request. Invalid evidence returns the existing v1 query failure with no rollout action. The empty set of optional checks still contributes no veto. The report builder combines a legacy p95 with a selected p99 as a required p95. Two independent p95 settings are ambiguous and fail closed.
