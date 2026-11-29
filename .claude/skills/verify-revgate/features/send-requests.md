# Send the test requests

`revgate send --url <url> --run-id <id> --count <n>` sends the requests of a test run to the app under test and prints one JSON object with the responses of each revision of the `x-revgate-revision` response header. Each request carries `x-revgate-run-id` and a `traceparent` of its own and opens its own connection. A caller then runs `compare` on the same run ID with no other sender.

## Sub-features

- `send-then-compare` sends 100 requests one at a time and 100 with `--concurrency 8` to `scripts/kind-traffic.py app`, a stand-in app that answers as `aaaaaaaaaa` and `bbbbbbbbbb` and posts one SERVER span per request to `imbhd`. `compare` with the smaller `answered` of the two revisions reports `regression`, and `scripts/kind-traffic.py sent` checks that `imbhd` stores one span per answered request of each revision with the 5xx count of `send`, that `compare` counts the same, and that its `evidence` is the first three candidate trace IDs of `send`.
- `send-unreachable` exits 8 with `incomplete`, `sent` 3, and `answered` 0 for a closed port, and the `authorization` header value is in neither stdout nor stderr.
- `tls-send-untrusted-ca` exits 8 with `invalid peer certificate: UnknownIssuer` for the TLS proxy of `scripts/verify`, whose CA is not a built-in root, and the header value stays out of the output.
- `send-reject-header` exits 2 with empty stdout for `--header x-revgate-run-id=other`, and `imbhd` holds no span of the run.
- `schema-send` prints the bytes of `schema/send.v1.json`.
- `kind-send` on kind sends 100 requests that both revisions of a paused rollout answer with 200 and 100 with `--concurrency 4` that the candidate fails, and `compare` reports `regression` with the counts and the evidence of `send`. See [Judge a rollout on a real cluster](./judge-a-rollout.md).

## How to get to it (user POV)

- Run `revgate send --url 'http://<service>/checkout' --run-id <id> --count 100 --timeout 60s`, read `answered` of each revision, and pass the smaller one as `--expected-per-revision` to `revgate compare --run-id <id>`.
- Run `revgate schema send`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed `launch: imbhd (...) answers at ...`.
- The port of the stand-in app, `REVGATE_VERIFY_APP_PORT`, two above `REVGATE_VERIFY_PORT` by default, is free.

- **Every journey.** Run `scripts/verify journeys`. The lines `PASS  send-then-compare` through `PASS  schema-send` appear. `send-then-compare` holds `sequential/`, `concurrent/`, and `compare/` with the files of each command, and `check.txt` with one `ok` line per comparison with `imbhd`.
- **By hand.** Run `python3 -I scripts/kind-traffic.py app --port 14321 --imbh-url http://127.0.0.1:14319 --baseline aaaaaaaaaa --candidate bbbbbbbbbb &`, then `target/debug/revgate send --url 'http://127.0.0.1:14321/checkout' --run-id by-hand --count 20 --timeout 10s`. Each revision answers 10 requests, and the candidate answers one with 500.
- **On kind.** Run `scripts/verify-kind journeys`. The line `PASS  kind-send` appears, and `kind-send` holds `passing/` and `failing/` with the output of each `send`.

## Gotchas

- `answered` of a revision is the count of spans that `compare` observes only once the app has exported every span. Wait for the spans, or let `compare` poll with `--expected-per-revision` and a long enough `--timeout`.
- `send` again with the same run ID adds requests to the run. After an `incomplete`, use a new run ID.
- The stand-in app splits the requests by arrival order, even to `aaaaaaaaaa` and odd to `bbbbbbbbbb`, and fails every tenth candidate request. On kind, kube-proxy chooses the revision, so the split changes from run to run.
- `send` reads the status line and the headers, never the body, so a check on a response body needs `curl`.
