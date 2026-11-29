# Reject bad arguments

`revgate` exits with code 2, prints nothing to stdout, and explains the problem on stderr when an argument is missing or malformed. Values that reach the SQL query accept only a small set of characters.

## Sub-features

- `reject-missing` rejects a `compare` without a required flag.
- `reject-injected-run-id` rejects a run ID with a quote or a space.
- `reject-same-revisions` rejects equal `--baseline` and `--candidate`.
- `reject-zero-expected` rejects `--expected-per-revision 0`.
- `reject-url` rejects an `--imbh-url` that does not start with `http://` or `https://` or names no host.
- `reject-ca-file` rejects an `--imbh-ca-file` that cannot be read, is larger than 1 MiB, or holds no PEM certificate. See [Connect over TLS](./connect-over-tls.md).
- `revisions-reject-injected-run-id` rejects the same run ID in `revisions`.

## How to get to it (user POV)

- Run `revgate compare` or `revgate revisions` with the bad value.

## Driving it with scripts/verify

Preconditions:

- `target/debug/revgate` is built. These journeys need no `imbhd`.

- **Injected run ID.** Run `scripts/verify journeys`. The line `PASS  reject-injected-run-id` appears. Its `stdout.json` is empty and its `stderr.txt` names `--run-id`.
- **Missing flag.** Run `target/debug/revgate compare --namespace demo; echo $?`. stderr lists the missing flags and the exit code is 2.
- **Same revisions.** Run `target/debug/revgate compare --namespace demo --deployment checkout --run-id r --route 'GET /' --baseline a --candidate a --expected-per-revision 1; echo $?`. The exit code is 2.
- **Zero expected.** Run the same command with `--candidate b --expected-per-revision 0`. The exit code is 2.

## Gotchas

- The route may contain a single quote. The query doubles it. See `spans-quoted-route` in [Which spans count](./which-spans-count.md).
- `--help` and `--version` print to stdout and exit 0. That output is not JSON.
