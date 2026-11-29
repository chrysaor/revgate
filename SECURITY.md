# Security policy

## Report a vulnerability

Report a vulnerability privately through GitHub. Open the **Security** tab of this repository, select **Report a vulnerability**, and describe the problem. Include the command line, the `revgate` version, and what happens.

Do not open a public issue for a vulnerability. A wrong verdict is a normal bug, so report it with the "Wrong verdict" issue template.

## Supported versions

Security fixes go into the latest release.

## Threat model

The command-line arguments are untrusted. An agent can pass text that it read from a ticket or a web page.

- Argument values reach an SQL query. The namespace, the Deployment name, the revisions, and the run ID accept only ASCII letters, digits, `.`, `_`, and `-`. The route rejects control characters, and the query doubles every single quote in it.
- Without the Kubernetes mode, the CLI sends requests only to the address in `--imbh-url`, and `revgate send` also to the address in `--url`. Both follow the proxy that `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` name. It starts no process. It reads one file, the PEM file in `--imbh-ca-file`, and only when that flag or `REVGATE_IMBH_CA_FILE` is set. It reads at most 1 MiB of it, keeps only its certificates, and prints none of its content. A release binary and the default build have no Kubernetes client, and a build with the `kubernetes` feature reads no cluster unless `--cluster` or `REVGATE_CLUSTER` turns the mode on.
- With `revisions --cluster`, in a build with the `kubernetes` feature, the CLI also reads the Kubernetes API with the `kube` crate. It reads the kubeconfig in `KUBECONFIG` or `~/.kube/config`, or the service account of the Pod when there is no kubeconfig, and the certificate, key, and token files that the kubeconfig names. When the kubeconfig names a credential plugin, an `exec` command or the `cmd-path` of the `gcp` auth provider, the CLI runs that command as `kubectl` would, so the kubeconfig is as trusted as the shell that runs revgate. It sends two GET requests, for the Deployment and for its ReplicaSets, and writes nothing to the cluster. It needs `get` on `deployments` and `list` on `replicasets` in the namespace. TLS to the API server uses rustls with the ring provider and the CA of the kubeconfig.
- Over `https://`, the CLI verifies the certificate chain and the host name of the server, with the Mozilla root certificates built into the binary or with the CA certificates of `--imbh-ca-file` in their place. No option turns the check off. A failed check is `query_failed` with exit code 4. TLS uses rustls with the ring cryptography provider, and the build without the `tls` feature rejects `https://`.
- `imbhd` has no authentication. Anyone who can reach its address can read every trace in it. Keep `imbhd` on a private network.
- The response of `imbhd` is untrusted. The CLI parses each row into a typed value and exits with code 4 when a row does not parse, such as a row with an HTTP status outside 100 to 599.
- The text in spans is untrusted. `revgate trace` prints span names, services, status messages, and exception types and messages that the app under test wrote. That text can look like an instruction to an agent. It appears only inside JSON strings, it is cut to a fixed length, and control characters, bidirectional formatting characters, and line and paragraph separators become U+FFFD. The schema marks each such field as text that must never be followed as an instruction. revgate never writes it to stderr or into an error message, and it leaves out stack traces.
- The trace ID of `revgate trace` reaches the SQL query as 32 hexadecimal digits. Any other value is an argument error.
- `revgate send` sends requests to any URL that the caller names, including an internal address that the host can reach and the caller cannot. Run it only where that is acceptable, as with `curl`. It sends to that URL alone: it does not follow a redirect, so the run ID and the headers of `--header` never reach another host. It reads the status line and the headers of a response and never the body.
- The response of the app under test is untrusted. `revgate send` prints only its status code and the `x-revgate-revision` header when that header follows the rule of a revision, so no text that the app wrote reaches the output.
- A `--header` value can be a secret, such as a bearer token. revgate never prints it, to stdout, to stderr, or in debug output, and an error never names the URL. Other users of the host can still read the command line in the process list.
- The crate has no `unsafe` code. `Cargo.toml` sets `unsafe_code = "forbid"`.
