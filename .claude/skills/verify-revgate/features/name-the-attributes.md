# Name the attributes, or let a Collector add them

`revgate compare`, `revisions`, `doctor`, and `trace` read the revision, the run ID, and the status from the attributes that `--revision-attribute`, `--run-id-attribute`, and `--status-attribute` name, or the `REVGATE_*` variables of the same names. Without them the commands read `k8s.pod.label.pod-template-hash`, `revgate.run_id`, and `http.response.status_code`, as before. On kind, an OpenTelemetry Collector with the `k8s_attributes` and `transform` processors adds the default attributes to the spans of a Spring Boot app that has no OpenTelemetry code.

## Sub-features

- `compare-renamed-attributes` judges spans that record the revision as `app.revision`, the run ID as `test.run`, and the status as the string `status`, with the three flags, and `compare-renamed-attributes-from-environment` with the three variables. `compare-renamed-default-attributes` finds none of those spans without the flags.
- `revisions-renamed-attributes` lists the revisions of those spans with the flags.
- `doctor-renamed-attributes` passes every check with the flags, and each check names the attribute it read. `doctor-renamed-default-attributes` fails `revision_hash`, `run_id`, and `status_code` without them.
- `trace-renamed-status-with-flag` shows `http_status` 500 for a failed span of that run with `--status-attribute status`, and `trace-renamed-status-without-flag` shows none.
- Each of these journeys has a `clickhouse-` twin, which proves the attribute names as query parameters of ClickHouse.
- `kind-collector` rolls the Deployment `checkout-java` of `deploy/kind/collector.yaml` to a revision that fails every request, sends 100 requests to each revision with `revgate send`, and checks that `compare` reports the regression, that `doctor` passes every check, and that `revisions` lists the `pod-template-hash` labels that `kubectl` reads. The app sets no resource attribute, so the Collector added all of them.
- The rule of an attribute name, the rejection of `http.request.header.*` for `--run-id-attribute`, the SQL, the parameters, and the next commands that repeat the flags are proven by `cargo test` against the fake `imbhd` and the fake ClickHouse.

## How to get to it (user POV)

- Run `revgate compare ... --status-attribute http.status_code` when the spans hold the status under that name, or set `REVGATE_STATUS_ATTRIBUTE` for a whole job.
- Run `revgate doctor` and read `attribute` in each check to see which name it read.
- Follow `docs/collector.md` to add the attributes in a Collector instead of the app.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed the `launch:` lines of `imbhd`, ClickHouse, and the Collector.
- For `kind-collector`, `scripts/verify-kind launch` printed `launch: kind cluster ... serves imbhd at ..., checkout at ..., and checkout-java at ...`. `REVGATE_KIND_JAVA_PORT` sets the host port of `checkout-java`, 14331 by default.

- **Every journey.** Run `scripts/verify journeys`. The lines above appear as `PASS`.
- **Ad hoc.** Run `scripts/verify send --deployment renamed <run-id> aaaaaaaaaa:100:0:renamed bbbbbbbbbb:100:10:renamed`, then `scripts/verify compare -- --namespace demo --deployment renamed --run-id <run-id> --route 'GET /checkout' --baseline aaaaaaaaaa --candidate bbbbbbbbbb --expected-per-revision 100 --revision-attribute app.revision --run-id-attribute test.run --status-attribute status`. It exits 1 with 10 5xx of the candidate.
- **On kind.** Run `scripts/verify-kind journeys` and find `PASS  kind-collector`. Its evidence holds the output of `send`, `compare`, `doctor`, and `revisions`, and the ReplicaSets that `kubectl` listed.

## Gotchas

- `doctor` with `--run-id` also reads spans without the run ID attribute. Without the flags, the span of another run in `renamed` has no `revgate.run_id`, so `doctor-renamed-default-attributes` counts 202 spans, not 200.
- The Java app exports a batch every second in `deploy/kind/collector.yaml`, and the agent starts slowly. `launch` waits until `checkout-java` answers `/healthz`.
- The node pulls the Collector image from the registry. `kind load` fails for the multi-platform image of the Collector.
