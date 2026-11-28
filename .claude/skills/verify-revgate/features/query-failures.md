# Query failures

`revgate compare` exits with code 4 and prints `{"schema_version":1,"status":"query_failed","error":"..."}` when it cannot reach `imbhd` or cannot read the answer.

## Sub-features

- `failure-unreachable` reports a refused connection.
- `failure-status` reports an answer with a status other than 2xx.
- `failure-row` reports a row that does not parse.
- `failure-late` judges the last result when a later poll runs out of time after one query succeeded.

## How to get to it (user POV)

- Run `revgate compare` with an `--imbh-url` where no `imbhd` answers.

## Driving it with scripts/verify

Preconditions:

- `target/debug/revgate` is built.

- **Unreachable.** Run `target/debug/revgate compare --imbh-url http://127.0.0.1:9 --namespace demo --deployment checkout --run-id r --route 'GET /' --baseline a --candidate b --expected-per-revision 1 --timeout 2s; echo $?`. stdout has `"status":"query_failed"` and the exit code is 4.
- **Status, row, and late poll.** Run `cargo test --test compare`. The fake `imbhd` in `tests/compare.rs` covers these three, because a real `imbhd` does not produce them on request.

## Gotchas

- `failure-status`, `failure-row`, and `failure-late` have no journey against the real `imbhd`. Report them as proven by the fake server only.
- A real `imbhd` answers a query error with status 400 and `{"error":"..."}`. The CLI puts the first 200 characters of that body in `error`.
