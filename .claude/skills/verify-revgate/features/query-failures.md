# Query failures

`revgate compare` and `revgate revisions` exit with code 4 and prints `{"schema_version":1,"status":"query_failed","error":"..."}` when it cannot reach `imbhd` or cannot read the answer.

## Sub-features

- `failure-unreachable` reports a refused connection.
- `failure-status` reports an answer with a status other than 2xx.
- `failure-row` reports a row that does not parse.
- `failure-status-not-a-number` reports a status that `json_get_num` cannot read as a number, such as the word `"five hundred"`.
- `failure-conflicting-rows` reports two rows of one span that differ in revision or status, with the trace ID and the span ID.
- `failure-late` judges the last result when a later poll runs out of time after one query succeeded.
- `revisions-failure-any-bad-row` reports a conflicting row among the spans of every run. `revisions` applies the row rules of `compare`, and also fails on rows of one span that differ in start time.

## How to get to it (user POV)

- Run `revgate compare` with an `--imbh-url` where no `imbhd` answers.

## Driving it with scripts/verify

Preconditions:

- `target/debug/revgate` is built.

- **Unreachable.** Run `target/debug/revgate compare --imbh-url http://127.0.0.1:9 --namespace demo --deployment checkout --run-id r --route 'GET /' --baseline a --candidate b --expected-per-revision 1 --timeout 2s; echo $?`. stdout has `"status":"query_failed"` and the exit code is 4.
- **Status that is not a number.** Run `scripts/verify journeys`. The line `PASS  failure-status-not-a-number` appears. `send` with the mode `not-a-number` records the first candidate status as `"five hundred"`, and `error` says that `http.response.status_code is missing, or is neither a number nor a numeric string`.
- **Conflicting rows.** Run `scripts/verify journeys`. The line `PASS  failure-conflicting-rows` appears. `send` with the item `bbbbbbbbbb:100:0:conflict` resends the first candidate span with status 500 in place of 200, and `imbhd` stores both rows. Exit code 0 with `"observed":100` would mean that the CLI kept one of the two rows.
- **Status, row, and late poll.** Run `cargo test --test compare --test revisions`. The fake `imbhd` in `tests/compare.rs` covers these three, because a real `imbhd` does not produce them on request.

## Gotchas

- `failure-status`, `failure-row`, and `failure-late` have no journey against the real `imbhd`. Report them as proven by the fake server only.
- A real `imbhd` answers a query error with status 400 and `{"error":"..."}`. The CLI puts the first 200 characters of that body in `error`.
