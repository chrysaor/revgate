# revgate-report

Render a saved revgate comparison offline. Install from the repository with `cargo install --locked --path report`. This local companion is optional. It accepts compare and gate v1 or pipeline v2 verdicts. It has no store client or deployment access.

```sh
revgate-report result.json --html report.html --markdown summary.md --json presentation.json
revgate-report - --html stdin.html < result.json
```

Supply one input up to 8 MiB and at least one new output path. Exit 0 means the export succeeded, even for a regression. Invalid input or arguments exit 2. Publication failure exits 5. Each file appears only after a complete, synced write. Earlier exports can remain if another output fails. Use a private empty directory on a filesystem supporting hard links.

## CI exit codes

Run the following in a fresh job directory with the original compare arguments in `"$@"`. Request the export only in jobs that need it. Keep deployment authorization tied to the original comparison.

```sh
umask 077
gate=0
export_code=0
revgate compare "$@" --output json > result.json || gate=$?
revgate-report result.json --html report.html --markdown summary.md || export_code=$?
printf 'gate=%s export=%s\n' "$gate" "$export_code" >&2
if [ "$gate" -ne 0 ]; then exit "$gate"; fi
exit "$export_code"
```

An export failure remains visible in the job log when both fail. Run the comparison once. Retain the original result and exit status in restricted CI storage for the audit period, then delete them. Keep derivative artifacts private with a short expiry (for example, seven days). Only publish files from successful exports. Error text, trace IDs and unsafe labels are omitted or redacted. Route templates, revision IDs, profiles and run IDs can still be sensitive. Never put credentials or personal data in them.

The reader checks version, structure, required fields, types, limits and duplicate keys. It does not authenticate a file or recompute cross-field verdicts. Accept originals only from a trusted gate job.

The presentation JSON has its own `report_version`, saved `status` and ordered sections of label/value pairs. All formats share these fields. A missing value means the source did not provide it. Older results may omit a route, backend, individual check reason or window. The schema identity and recorded limits describe the policy. Keep an external policy ID beside the original if your audit process uses one.

## Migrate from the source example

Keep using the checkout example for its paired fixed-deadline objectives. Its private snapshot format differs from a CLI verdict. To switch to offline rendering, configure supported checks on `revgate compare`, save the original JSON and pass that file to this tool. A relative increase and a fixed latency deadline measure different things. Rendering cannot add a new check to old evidence.
