# Security policy

## Report a vulnerability

Report a vulnerability privately through GitHub. Open the **Security** tab of this repository, select **Report a vulnerability**, and describe the problem. Include the command line, the `revgate` version, and what happens.

Do not open a public issue for a vulnerability. A wrong verdict is a normal bug, so report it with the "Wrong verdict" issue template.

## Supported versions

Security fixes go into the latest release.

## Threat model

The command-line arguments are untrusted. An agent can pass text that it read from a ticket or a web page.

- Argument values reach an SQL query. The namespace, the Deployment name, the revisions, and the run ID accept only ASCII letters, digits, `.`, `_`, and `-`. The route rejects control characters. The query for `imbhd` doubles every single quote in it. The query for ClickHouse is constant text, and every value travels as a query parameter that ClickHouse reads as a value, never as SQL, with each backslash doubled so that an escape sequence cannot change it. The ClickHouse database and table accept only ASCII letters, digits, and `_`, and travel as `Identifier` parameters. The search for Tempo puts every value and every attribute name in a TraceQL string, with a backslash before each backslash and each quote.
- Without the Kubernetes mode, the CLI sends requests only to the address in `--imbh-url`, or in `--clickhouse-url` with `--store clickhouse`, or in `--tempo-url` with `--store tempo`, and `revgate send` also to the address in `--url`. Both follow the proxy that `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` name. It starts no process. It reads one file, the PEM file in `--imbh-ca-file`, `--clickhouse-ca-file`, or `--tempo-ca-file`, and only when that flag or its variable is set. It reads at most 1 MiB of it, keeps only its certificates, and prints none of its content. A release binary and the default build have no Kubernetes client, and a build with the `kubernetes` feature reads no cluster unless `--cluster` or `REVGATE_CLUSTER` turns the mode on.
- With `revisions --cluster` or `compare --cluster`, in a build with the `kubernetes` feature, the CLI also reads the Kubernetes API with the `kube` crate. It reads the kubeconfig in `KUBECONFIG` or `~/.kube/config`, or the service account of the Pod when there is no kubeconfig, and the certificate, key, and token files that the kubeconfig names. When the kubeconfig names a credential plugin, an `exec` command or the `cmd-path` of the `gcp` auth provider, the CLI runs that command as `kubectl` would, so the kubeconfig is as trusted as the shell that runs revgate. It sends two GET requests, for the Deployment and for its ReplicaSets, and writes nothing to the cluster. It needs `get` on `deployments` and `list` on `replicasets` in the namespace. TLS to the API server uses rustls with the ring provider and the CA of the kubeconfig.
- Over `https://`, the CLI verifies the certificate chain and the host name of the server, with the Mozilla root certificates built into the binary or with the CA certificates of `--imbh-ca-file`, `--clickhouse-ca-file`, or `--tempo-ca-file` in their place. No option turns the check off. A failed check is `query_failed` with exit code 4. TLS uses rustls with the ring cryptography provider, and the build without the `tls` feature rejects `https://`.
