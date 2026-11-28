---
name: verify-revgate
description: "Prove behavior of the revgate CLI by running the built binary against a real imbhd container that holds spans sent over OTLP. Use after changing the SQL, row parsing, verdict rules, arguments, or the JSON output, and before claiming that a change works."
---

# Verify revgate

`revgate` is a command-line tool. Its user is an agent or a CI job that runs `revgate compare` and reads one JSON object and an exit code. This skill runs the built binary against a real `imbhd` and keeps what it printed. Unit tests and the fake `imbhd` in `tests/` do not prove that the SQL runs on IMBH. A journey against the real server does.

Every command below goes through one helper:

```sh
scripts/verify <command>
```

## Launch

```sh
scripts/verify launch
```

Launch builds `target/debug/revgate` and starts `ghcr.io/moriyoshi/imbh:0.9.0` as the container `revgate-verify`, published at `http://127.0.0.1:14319`. Ready means that `imbhd` answered a query on the `spans` table, and the command prints `launch: imbhd (...) answers at ...`. The container starts with no spans. A second `launch` reuses the running container.

Requirements: `cargo`, a running Docker daemon, `curl`, and `python3`.

Two instances can run side by side. Give each its own name and port:

```sh
REVGATE_VERIFY_NAME=revgate-verify-2 REVGATE_VERIFY_PORT=14320 scripts/verify launch
```

Pass the same variables to every later command. `IMBH_IMAGE` selects another `imbhd` version.

## Doctor

```sh
scripts/verify doctor
```

Doctor is read-only. It checks that Docker answers, that the container carries the label that `launch` sets, that `imbhd` is healthy and answers a query, and that the binary is built. It exits 0 only when every line reads `ok`. Run it first whenever a result looks wrong. A `FAIL` on the label line means that another process owns the container name. Do not drive that container.

## Drive

Send spans for one test run. Each item is `<revision>:<span count>:<5xx count>`:

```sh
scripts/verify send smoke-1 aaaaaaaaaa:100:0 bbbbbbbbbb:100:10
```

`send` writes SERVER spans named `GET /checkout` for namespace `demo` and Deployment `checkout`. It also sends a CLIENT span, a span on another route, and a span of another run, all with status 500, and it sends the first 20 spans a second time. A correct `compare` ignores all of them. Span IDs depend only on the run ID, the revision, and the index, so sending the same run again adds no new spans to the count.

Run `compare` the way a user does. The helper adds `--imbh-url`:

```sh
scripts/verify compare -- --namespace demo --deployment checkout \
	--run-id smoke-1 --route 'GET /checkout' \
	--baseline aaaaaaaaaa --candidate bbbbbbbbbb \
	--expected-per-revision 100 --max-delta-pp 5 --timeout 3s
```

The helper prints the JSON object and exits with the exit code of `revgate`.

Run every scripted journey:

```sh
scripts/verify journeys
```

It prints `PASS` or `FAIL` per journey and ends with `journeys: 8, failed: 0, image: ...`. The journeys are the features in `features/`. `scripts/verify all` runs `launch`, `journeys`, and `cleanup` in one step, and CI runs it on every pull request.

## Evidence

Each `compare` and each `journeys` run writes to `.verify/<UTC timestamp>-<command>/` in the repository root. Git ignores the directory.

| File | Content |
| --- | --- |
| `command.txt` | the `revgate` command line |
| `stdout.json` | the JSON object, or nothing for an argument error |
| `stderr.txt` | the progress log and error text |
| `exit-code.txt` | the exit code |
| `summary.txt` | one line per journey and the totals (`journeys` only) |

A `journeys` run has one directory per journey with the first four files.

Proof standards:

- Quote `summary.txt` or `stdout.json` and the evidence path. Do not paraphrase a result that you did not run.
- A claim about a verdict needs the status, both tallies, and the exit code. The status alone is not proof.
- A claim about the SQL or about row parsing needs a run against the real `imbhd`. A passing `cargo test` proves the output contract only.
- A claim about which spans count needs a tally that excludes the noise that `send` adds.
- Drive the built binary. Do not call library functions to prove what the CLI does.
- The spans come from `scripts/send-spans.py`, not from an app in a cluster. A journey proves nothing about the Downward API, the OpenTelemetry SDK, or a rolling update. Say so when a claim touches them.

## Cleanup

```sh
scripts/verify cleanup
```

Cleanup removes the container that `launch` started. It refuses to remove a container without the launch label. It keeps `.verify/`. The image stays cached. Remove it with `docker image rm ghcr.io/moriyoshi/imbh:0.9.0` if you need the space.

## Helpers

- `scripts/verify` is the only entry point. `scripts/verify` with no argument prints its usage.
- `scripts/send-spans.py <url> <run-id> <rev:count:5xx>...` encodes the OTLP protobuf request by hand and posts it to `/v1/traces`. `scripts/verify send` calls it.
- `scripts/check.sh` runs formatting, the comment check, clippy, and the tests. It needs no Docker.

## Rules that bound verification

- The IMBH documentation is not the source of truth. It does not list `json_get_num`, and `imbhd` 0.9.0 has it. Ask the server with `curl http://127.0.0.1:14319/api/query --data "<SQL>"`.
- When a run confirms or refutes a fact about IMBH, update the list in `docs/design.md` in the same change.
- The feature map in `features/` lists what a user can do. A proof that drives one convenient journey is incomplete when the map lists other entry points for the behavior that you changed.
