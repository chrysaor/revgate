# rollout-check

A Rust CLI for agents. It compares the HTTP 5xx rate of two revisions of a Kubernetes Deployment from OpenTelemetry traces stored in IMBH, and prints one JSON verdict. Public, dual-licensed `MIT OR Apache-2.0`. The design is in `docs/design.md`.

## Language

- Everything committed to this repository is English: code, comments, docs, commit messages, PR text.
- Conversation with the maintainer follows the maintainer's global settings.

## No comments

- Code, scripts, and configuration carry no comments. Names and structure say what the code does, and the reasons go in `docs/design.md` or the commit message.
- The one exception is `///` and `//!` documentation in `src/`.
- `scripts/check-no-comments.sh` enforces this. It runs in `scripts/check.sh` and in CI.

## Shape

- `src/cli.rs` is the argument boundary. It parses and validates once and builds the types in `src/domain.rs`. Code past it does not validate again.
- `src/verdict.rs` is pure. It takes tallies and returns a `Verdict`. It does no I/O.
- `src/imbh.rs` is the IMBH boundary. It builds the SQL, calls `POST /api/query`, parses rows, and counts each `(trace_id, span_id)` once.
- `src/report.rs` owns the JSON output and the one mapping from status to exit code.
- `schema/compare.v1.json` is the public contract of the output. Change it with the code, and raise `schema_version` when a field or a status changes meaning.

## The output contract

- stdout carries one JSON object. Progress goes to stderr.
- The command never prompts and ends within `--timeout`.
- Exit codes: 0 `pass`, 1 `regression`, 2 argument error, 3 `inconclusive`, 4 `query_failed`.
- Values from arguments reach SQL. The domain types restrict their characters. Do not build SQL from a raw string.

## IMBH facts are not guesses

- `docs/design.md` lists the IMBH assumptions that no one has checked against a real `imbhd`. Do not add a branch for behavior you have not observed.
- IMBH has no `json_get_num`. Read numeric attributes from the `attributes` JSON text in Rust.
- When you confirm or refute an assumption against a real server, update that list in the same change.

## Verification

- Run `scripts/check.sh` before you claim that a change works.
- A change to a verdict rule starts as a unit test in `src/verdict.rs`.
- A change to the CLI contract starts as a test in `tests/` that runs the built binary against the fake `imbhd`.
- The fake `imbhd` proves the contract of the CLI. It does not prove that the SQL runs on IMBH. Say which of the two you checked.

## Commands

```sh
scripts/check.sh
cargo run -- schema compare
cargo run -- compare --help
```

## What stays out of the repository

- Research notes and working logs.
- Personal names beyond the license files, email addresses, and local paths.
