# Security policy

## Report a vulnerability

Report a vulnerability privately through GitHub. Open the **Security** tab of this repository, select **Report a vulnerability**, and describe the problem. Include the command line, the `rollout-check` version, and what happens.

Do not open a public issue for a vulnerability. A wrong verdict is a normal bug, so report it with the "Wrong verdict" issue template.

## Supported versions

Security fixes go into the latest release. No version is released yet, so fixes go to `main`.

## Threat model

The command-line arguments are untrusted. An agent can pass text that it read from a ticket or a web page.

- Argument values reach an SQL query. The namespace, the Deployment name, the revisions, and the run ID accept only ASCII letters, digits, `.`, `_`, and `-`. The route rejects control characters, and the query doubles every single quote in it.
- The CLI sends requests only to the address in `--imbh-url`. It reads no file and starts no process.
- `imbhd` has no authentication. Anyone who can reach its address can read every trace in it. Keep `imbhd` on a private network.
- The response of `imbhd` is untrusted. The CLI parses each row into a typed value and exits with code 4 when a row does not parse.
- The crate has no `unsafe` code. `Cargo.toml` sets `unsafe_code = "forbid"`.
