# Connect over TLS

`revgate compare` reaches an `imbhd` behind a TLS proxy when `--imbh-url` starts with `https://`. It verifies the certificate chain and the host name, trusts the Mozilla root certificates built into the binary, and trusts the CA certificates of `--imbh-ca-file` in their place when that flag is set. A certificate that it does not trust is `query_failed` with exit code 4.

## Sub-features

- `tls-private-ca` judges spans through a proxy whose certificate a private CA signs, with `--imbh-ca-file`.
- `tls-untrusted-ca` reports `query_failed` with `invalid peer certificate: UnknownIssuer` when the same proxy is reached without the CA file.
- `tls-revisions-private-ca` and `tls-revisions-untrusted-ca` show the same two results for `revisions`.
- `tls-doctor-private-ca` runs `doctor` through the proxy with the CA file.
- `tls-wrong-host` reports `query_failed` with `not valid for name` when the certificate names another host.
- `tls-stalled-handshake` ends within `--timeout` with `query_failed` when the server never answers the handshake.
- `reject-ca-file` exits with code 2 when the CA file cannot be read, is larger than 1 MiB, or holds no PEM certificate.
- `reject-without-tls` exits with code 2 in a build with `--no-default-features`, for `https://` and for `--imbh-ca-file`.

## How to get to it (user POV)

- Run `revgate compare --imbh-url https://<host> --imbh-ca-file ca.pem ...`, or set `REVGATE_IMBH_CA_FILE`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed both `launch:` lines. The CA is `.verify/revgate-verify-tls/ca.pem`.

- **Private CA.** Run `scripts/verify journeys`. The line `PASS  tls-private-ca` appears, and its `stdout.json` has `"status":"pass"` with 100 spans for each revision, read from `imbhd` through the proxy at `https://localhost:14320`.
- **Untrusted CA.** The same run shows `PASS  tls-untrusted-ca`, with exit code 4 and `invalid peer certificate: UnknownIssuer` in `error`.
- **Ad hoc.** `scripts/verify compare` always uses the plain `http://` address. Run the binary yourself: `target/debug/revgate compare --imbh-url https://localhost:14320 --imbh-ca-file .verify/revgate-verify-tls/ca.pem --namespace demo --deployment checkout --run-id journey-pass --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100; echo $?`.
- **Wrong host, stalled handshake, and bad CA files.** Run `cargo test --test compare over_tls`. The fake `imbhd` behind rustls covers them, with certificates that the test creates.
- **Without TLS.** Run `cargo test --no-default-features --test compare without_tls`. `scripts/check.sh` runs it.

## Gotchas

- `tls-wrong-host`, `tls-stalled-handshake`, and `reject-ca-file` have no journey against the real proxy. Report them as proven by the fake server only.
- The CA file replaces the built-in roots. With `--imbh-ca-file`, a certificate from a public CA is not trusted either.
- revgate does not read the trust store of the system. A CA installed in the macOS keychain or in `/etc/ssl/certs` still needs `--imbh-ca-file`.
- The proxy URL uses `localhost`, and the certificate names `localhost` and `127.0.0.1`. The host name check runs on every journey.
