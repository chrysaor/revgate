import argparse, datetime, importlib.util, json, os, pathlib, subprocess, sys, time, urllib.error, urllib.request

ROUTE = "GET /checkout"
EXIT_CODES = {"pass": 0, "regression": 1, "inconclusive": 3}
KINDS = {"SERVER": 2}


def load_encoder():
    sys.dont_write_bytecode = True
    path = pathlib.Path(__file__).with_name("send-spans.py")
    spec = importlib.util.spec_from_file_location("send_spans", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sql_literal(value):
    return "'" + value.replace("'", "''") + "'"


def query(imbh_url, sql):
    request = urllib.request.Request(imbh_url + "/api/query", data=json.dumps({"query": sql}).encode(),
                                     headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)


def run_filter(run_id):
    return (f"kind = 'SERVER' AND name = {sql_literal(ROUTE)} "
            f"AND json_get_str(attributes, 'revgate.run_id') = {sql_literal(run_id)}")


def read_log(paths):
    requests = []
    for path in paths:
        with open(path) as log:
            requests.extend(json.loads(line) for line in log if line.strip())
    return requests


def tally(requests):
    tallies = {}
    for request in requests:
        entry = tallies.setdefault(request["revision"], {"observed": 0, "http_5xx": 0, "failed": {}})
        entry["observed"] += 1
        if 500 <= request["status"] <= 599:
            entry["http_5xx"] += 1
            entry["failed"][request["trace_id"]] = request["status"]
    return tallies


def send(args):
    with open(args.log, "a") as log:
        for i in range(args.start, args.start + args.count):
            trace_id = os.urandom(16).hex()
            headers = {"x-revgate-run-id": args.run_id, "traceparent": f"00-{trace_id}-{os.urandom(8).hex()}-01"}
            request = urllib.request.Request(f"{args.url}/checkout?i={i}", headers=headers)
            try:
                with urllib.request.urlopen(request, timeout=10) as response:
                    status, revision = response.status, response.headers.get("x-revgate-revision")
            except urllib.error.HTTPError as error:
                status, revision = error.code, error.headers.get("x-revgate-revision")
            log.write(json.dumps({"i": i, "status": status, "revision": revision, "trace_id": trace_id}) + "\n")
    for revision, entry in sorted(tally(read_log([args.log])).items()):
        print(f"sender: {args.run_id} {revision} observed {entry['observed']}, http_5xx {entry['http_5xx']}")


def wait(args):
    deadline = time.monotonic() + args.timeout
    while True:
        count = query(args.imbh_url, f"SELECT count(*) AS n FROM spans WHERE {run_filter(args.run_id)}")[0]["n"]
        if count == args.count:
            print(f"imbhd holds {count} SERVER spans of {args.run_id}")
            return 0
        if count > args.count or time.monotonic() > deadline:
            print(f"imbhd holds {count} SERVER spans of {args.run_id}, want {args.count}")
            return 1
        time.sleep(0.5)


def resend(args):
    encoder = load_encoder()
    rows = query(args.imbh_url,
                 "SELECT hex(trace_id) AS trace_id, hex(span_id) AS span_id, hex(parent_span_id) AS parent_span_id, "
                 "name, kind, arrow_cast(start_time, 'Int64') AS start_ns, duration_ns, attributes, resource, scope "
                 f"FROM spans WHERE {run_filter(args.run_id)} ORDER BY start_time LIMIT {int(args.count)}")
    by_resource = {}
    for row in rows:
        attributes = json.loads(row["attributes"])
        body = encoder.encode_span(bytes.fromhex(row["trace_id"]), bytes.fromhex(row["span_id"]),
                                   bytes.fromhex(row["parent_span_id"] or ""), row["name"], KINDS[row["kind"]],
                                   attributes, row["start_ns"], row["start_ns"] + row["duration_ns"])
        key = (row["resource"], json.loads(row["scope"])["name"])
        by_resource.setdefault(key, []).append(body)
    for (resource, scope), spans in by_resource.items():
        encoder.post(args.imbh_url, encoder.request(json.loads(resource), spans, scope))
    print(f"resent {len(rows)} SERVER spans of {args.run_id} with their trace and span IDs")
    return 0 if len(rows) == args.count else 1


def timed(args):
    started = time.monotonic_ns()
    status = subprocess.run(args.command).returncode
    elapsed_ms = (time.monotonic_ns() - started) // 1_000_000
    pathlib.Path(args.elapsed_ms).write_text(f"{elapsed_ms}\n")
    return status


class Checks:
    def __init__(self):
        self.lines, self.failed = [], 0

    def expect(self, ok, text):
        self.lines.append(("ok    " if ok else "FAIL  ") + text)
        self.failed += 0 if ok else 1

    def finish(self):
        print("\n".join(self.lines))
        return 1 if self.failed else 0


def check(args):
    checks = Checks()
    report = json.load(open(args.report))
    exit_code = int(open(args.exit_code).read())
    sender = tally(read_log(args.logs))
    revisions = {"baseline": args.baseline, "candidate": args.candidate}
    for revision in sorted(set(sender) - set(revisions.values())):
        checks.expect(False, f"the sender saw responses from revision {revision}, which is neither baseline nor candidate")
    checks.expect(report.get("status") == args.status, f"status is {report.get('status')}, want {args.status}")
    checks.expect(exit_code == EXIT_CODES[args.status], f"exit code is {exit_code}, want {EXIT_CODES[args.status]}")
    if args.expected_per_revision is not None:
        got = report.get("expected_per_revision")
        checks.expect(got == args.expected_per_revision, f"expected_per_revision is {got}, want {args.expected_per_revision}")
    for side, revision in revisions.items():
        seen = sender.get(revision, {"observed": 0, "http_5xx": 0})
        got = report.get(side, {})
        checks.expect(got.get("revision") == revision, f"{side} revision is {got.get('revision')}, want {revision}")
        checks.expect(got.get("observed") == seen["observed"] and got.get("http_5xx") == seen["http_5xx"],
                      f"{side} {revision}: revgate observed {got.get('observed')}, http_5xx {got.get('http_5xx')}; "
                      f"sender observed {seen['observed']}, http_5xx {seen['http_5xx']}")
    for item in args.expect:
        side, counts = item.split("=")
        observed, http_5xx = (int(n) for n in counts.split(":"))
        seen = sender.get(revisions[side], {"observed": 0, "http_5xx": 0})
        checks.expect(seen["observed"] == observed and seen["http_5xx"] == http_5xx,
                      f"the sender saw {side} observed {seen['observed']}, http_5xx {seen['http_5xx']}; "
                      f"the journey needs {observed}, {http_5xx}")
    if args.min_observed is not None:
        for side, revision in revisions.items():
            seen = sender.get(revision, {"observed": 0})["observed"]
            checks.expect(seen >= args.min_observed, f"{side} served {seen} requests, the journey needs at least {args.min_observed}")
    if args.status == "inconclusive":
        checks.expect(report.get("reason") == "insufficient_spans", f"reason is {report.get('reason')}, want insufficient_spans")
        checks.expect("delta_pp" not in report, "the inconclusive object has no delta_pp")
    if args.delta_pp is not None:
        checks.expect(report.get("delta_pp") == args.delta_pp, f"delta_pp is {report.get('delta_pp')}, want {args.delta_pp}")
    failed = sender.get(args.candidate, {"failed": {}})["failed"]
    evidence = report.get("evidence", [])
    checks.expect(len(evidence) == min(3, len(failed)),
                  f"evidence holds {len(evidence)} traces, the sender saw {len(failed)} candidate failures")
    for item in evidence:
        trace_id = item.get("trace_id")
        checks.expect(failed.get(trace_id) == item.get("http_status"),
                      f"evidence trace {trace_id} with status {item.get('http_status')} is a candidate failure that the sender saw")
    if args.within_ms is not None:
        elapsed = int(open(args.elapsed_ms).read())
        checks.expect(elapsed <= args.within_ms, f"compare took {elapsed} ms, the timeout is {args.within_ms} ms")
    return checks.finish()


def attributes(args):
    checks = Checks()
    sent = {request["trace_id"]: request for request in read_log(args.logs)}
    rows = query(args.imbh_url, "SELECT hex(trace_id) AS trace_id, name, kind, attributes, resource "
                                f"FROM spans WHERE {run_filter(args.run_id)}")
    checks.expect(len(rows) == len(sent), f"imbhd holds {len(rows)} SERVER spans named {ROUTE} for the run, the sender sent {len(sent)}")
    checks.expect({row["trace_id"] for row in rows} == set(sent), "every span carries the trace ID of the traceparent that the sender sent")
    want_resource = {"service.name": "checkout", "service.version": args.service_version,
                     "k8s.namespace.name": args.namespace, "k8s.deployment.name": "checkout"}
    bad = {"resource": 0, "revision": 0, "attributes": 0}
    for row in rows:
        request = sent.get(row["trace_id"], {})
        resource = json.loads(row["resource"])
        span_attributes = json.loads(row["attributes"])
        if any(resource.get(key) != value for key, value in want_resource.items()):
            bad["resource"] += 1
        revision = resource.get("k8s.pod.label.pod-template-hash")
        if revision != request.get("revision") or revision not in args.revisions:
            bad["revision"] += 1
        status = span_attributes.get("http.response.status_code")
        if (span_attributes.get("revgate.run_id") != args.run_id or span_attributes.get("http.request.method") != "GET"
                or type(status) is not int or status != request.get("status")):
            bad["attributes"] += 1
    checks.expect(bad["resource"] == 0, f"{bad['resource']} spans lack the resource attributes {json.dumps(want_resource)}")
    checks.expect(bad["revision"] == 0,
                  f"{bad['revision']} spans carry a pod-template-hash other than the x-revgate-revision response header "
                  f"or the ReplicaSet labels {' '.join(args.revisions)}")
    checks.expect(bad["attributes"] == 0,
                  f"{bad['attributes']} spans lack revgate.run_id, http.request.method GET, or the integer http.response.status_code that the sender saw")
    if rows:
        print("example span: " + json.dumps(rows[0]))
    return checks.finish()


def rfc_3339(nanos):
    seconds, fraction = divmod(nanos, 1_000_000_000)
    moment = datetime.datetime(1970, 1, 1) + datetime.timedelta(seconds=seconds)
    return moment.strftime("%Y-%m-%dT%H:%M:%S") + f".{fraction:09d}Z"


def stored_revisions(imbh_url, run_id, route):
    revision = "json_get_str(resource, 'k8s.pod.label.pod-template-hash')"
    span = "concat(hex(trace_id), hex(span_id))"
    status = "json_get_num(attributes, 'http.response.status_code')"
    where = (f"kind = 'SERVER' AND json_get_str(resource, 'k8s.namespace.name') = 'demo' "
             f"AND json_get_str(resource, 'k8s.deployment.name') = 'checkout' "
             f"AND json_get_str(attributes, 'revgate.run_id') = {sql_literal(run_id)}")
    if route is not None:
        where += f" AND name = {sql_literal(route)}"
    rows = query(imbh_url, f"SELECT {revision} AS revision, count(*) AS stored, count(DISTINCT {span}) AS observed, "
                           f"count(DISTINCT CASE WHEN {status} >= 500 AND {status} < 600 THEN {span} END) AS http_5xx, "
                           "min(arrow_cast(start_time, 'Int64')) AS first_ns, max(arrow_cast(start_time, 'Int64')) AS last_ns "
                           f"FROM spans WHERE {where} GROUP BY {revision}")
    return {row["revision"]: row for row in rows}


def revisions(args):
    checks = Checks()
    report = json.load(open(args.report))
    exit_code = int(open(args.exit_code).read())
    listed = report.get("revisions", [])
    order = [entry.get("revision") for entry in listed]
    checks.expect(report.get("status") == "ok", f"status is {report.get('status')}, want ok")
    checks.expect(exit_code == 0, f"exit code is {exit_code}, want 0")
    checks.expect(order == args.order, f"revisions are {order}, want {args.order}, oldest first")
    stored = stored_revisions(args.imbh_url, args.run_id, args.route)
    checks.expect(sorted(stored) == sorted(order), f"imbhd groups the spans into {sorted(stored)}, revgate lists {sorted(order)}")
    for entry in listed:
        row = stored.get(entry.get("revision"), {})
        got = {key: entry.get(key) for key in ("observed", "http_5xx", "first_seen", "last_seen")}
        want = {"observed": row.get("observed"), "http_5xx": row.get("http_5xx"),
                "first_seen": rfc_3339(row["first_ns"]) if "first_ns" in row else None,
                "last_seen": rfc_3339(row["last_ns"]) if "last_ns" in row else None}
        checks.expect(got == want, f"{entry.get('revision')}: revgate reports {json.dumps(got)}, "
                                   f"imbhd computes {json.dumps(want)} from {row.get('stored')} stored rows")
        if args.resent is not None:
            resent = (row.get("stored") or 0) - (row.get("observed") or 0)
            checks.expect(resent == args.resent, f"{entry.get('revision')}: imbhd holds {resent} resent rows, want {args.resent}")
    firsts = [entry.get("first_seen") for entry in listed]
    checks.expect(firsts == sorted(firsts), f"first_seen is in ascending order: {firsts}")
    for item in args.expect:
        revision, counts = item.split("=")
        observed, http_5xx = (int(n) for n in counts.split(":"))
        entry = next((e for e in listed if e.get("revision") == revision), {})
        checks.expect(entry.get("observed") == observed and entry.get("http_5xx") == http_5xx,
                      f"{revision}: revgate observed {entry.get('observed')}, http_5xx {entry.get('http_5xx')}; want {observed}, {http_5xx}")
    if args.logs:
        sender = tally(read_log(args.logs))
        for revision, seen in sorted(sender.items()):
            entry = next((e for e in listed if e.get("revision") == revision), {})
            checks.expect(entry.get("observed") == seen["observed"] and entry.get("http_5xx") == seen["http_5xx"],
                          f"{revision}: revgate observed {entry.get('observed')}, http_5xx {entry.get('http_5xx')}; "
                          f"sender observed {seen['observed']}, http_5xx {seen['http_5xx']}")
    if args.replicasets:
        ready = []
        for line in open(args.replicasets):
            fields = line.split()
            if len(fields) == 3 and fields[2].isdigit() and int(fields[2]) > 0:
                ready.append((int(fields[1]), fields[0]))
        by_revision = [replicaset for _, replicaset in sorted(ready)]
        checks.expect(order == by_revision, f"revgate lists {order}, kubectl lists the ReplicaSets with ready Pods "
                                            f"by deployment.kubernetes.io/revision as {by_revision}")
    return checks.finish()


BROKEN = {
    "revision_hash": "json_get_str(resource, 'k8s.pod.label.pod-template-hash') IS NULL",
    "run_id": "json_get_str(attributes, 'revgate.run_id') IS NULL",
    "status_code": "coalesce(CASE WHEN abs(json_get_num(attributes, 'http.response.status_code')) < 1e300 "
                   "THEN json_get_num(attributes, 'http.response.status_code') END NOT BETWEEN 100 AND 599, true)",
    "span_name": "NOT (name ~ '^[A-Z]+ /')",
}


def doctor(args):
    checks = Checks()
    report = json.load(open(args.report))
    exit_code = int(open(args.exit_code).read())
    want_exit = {"ok": 0, "checks_failed": 1}[args.status]
    checks.expect(report.get("status") == args.status, f"status is {report.get('status')}, want {args.status}")
    checks.expect(exit_code == want_exit, f"exit code is {exit_code}, want {want_exit}")
    listed = report.get("checks", [])
    got = [f"{c.get('name')}={c.get('result')}:{c.get('spans', c.get('failing'))}" for c in listed]
    checks.expect(got == args.check, f"checks are {got}, want {args.check}")
    checks.expect(report.get("truncated") is args.truncated,
                  f"truncated is {report.get('truncated')}, want {str(args.truncated).lower()}")
    scope = (f"kind = 'SERVER' AND json_get_str(resource, 'k8s.namespace.name') = {sql_literal(args.namespace)} "
             f"AND json_get_str(resource, 'k8s.deployment.name') = {sql_literal(args.deployment)}")
    for entry in listed[1:]:
        traces = entry.get("trace_ids", [])
        failing = entry.get("failing", 0)
        checks.expect(len(traces) == min(3, failing) and traces == sorted(set(traces)),
                      f"{entry.get('name')}: trace_ids {traces} are min(3, {failing}) distinct IDs in order")
        for trace_id in traces:
            rows = query(args.imbh_url, f"SELECT count(*) AS n FROM spans WHERE {scope} "
                                        f"AND hex(trace_id) = {sql_literal(trace_id)} AND {BROKEN[entry.get('name')]}")
            checks.expect(rows[0]["n"] >= 1, f"{entry.get('name')}: imbhd holds a span of trace {trace_id} that breaks the rule")
    return checks.finish()


def main():
    parser = argparse.ArgumentParser(description="Drive the checkout app on kind and compare what the sender saw with revgate.")
    commands = parser.add_subparsers(dest="command", required=True)

    p = commands.add_parser("send", help="send GET /checkout?i=<n> requests and log status, revision, and trace ID")
    p.add_argument("url")
    p.add_argument("run_id")
    p.add_argument("count", type=int)
    p.add_argument("log")
    p.add_argument("--start", type=int, default=0)
    p.set_defaults(func=send)

    p = commands.add_parser("wait", help="wait until imbhd holds exactly <count> SERVER spans of the run")
    p.add_argument("imbh_url")
    p.add_argument("run_id")
    p.add_argument("count", type=int)
    p.add_argument("--timeout", type=float, default=60)
    p.set_defaults(func=wait)

    p = commands.add_parser("resend", help="read <count> stored SERVER spans of the run and post them again with the same IDs")
    p.add_argument("imbh_url")
    p.add_argument("run_id")
    p.add_argument("count", type=int)
    p.set_defaults(func=resend)

    p = commands.add_parser("timed", help="run a command and write its wall time in milliseconds to a file")
    p.add_argument("elapsed_ms")
    p.add_argument("command", nargs=argparse.REMAINDER)
    p.set_defaults(func=timed)

    p = commands.add_parser("check", help="compare a revgate report with the sender logs")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--baseline", required=True)
    p.add_argument("--candidate", required=True)
    p.add_argument("--status", required=True, choices=sorted(EXIT_CODES))
    p.add_argument("--expected-per-revision", type=int)
    p.add_argument("--expect", action="append", default=[], help="baseline=<count>:<5xx> or candidate=<count>:<5xx>")
    p.add_argument("--min-observed", type=int)
    p.add_argument("--delta-pp", type=float)
    p.add_argument("--within-ms", type=int)
    p.add_argument("--elapsed-ms")
    p.add_argument("logs", nargs="+")
    p.set_defaults(func=check)

    p = commands.add_parser("attributes", help="check the attributes of the spans that the app stored for a run")
    p.add_argument("imbh_url")
    p.add_argument("run_id")
    p.add_argument("--namespace", required=True)
    p.add_argument("--service-version", required=True)
    p.add_argument("--revisions", required=True, type=lambda value: value.split(","), help="comma-separated pod-template-hash values")
    p.add_argument("logs", nargs="+")
    p.set_defaults(func=attributes)

    p = commands.add_parser("revisions", help="compare a revgate revisions report with imbhd, the sender logs, and the ReplicaSets")
    p.add_argument("imbh_url")
    p.add_argument("run_id")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--route")
    p.add_argument("--order", required=True, type=lambda value: value.split(","), help="comma-separated hashes, oldest first")
    p.add_argument("--expect", action="append", default=[], help="<hash>=<count>:<5xx>")
    p.add_argument("--resent", type=int, help="rows that imbhd holds twice for each revision")
    p.add_argument("--replicasets", help="file of HASH REVISION READY lines from kubectl")
    p.add_argument("logs", nargs="*")
    p.set_defaults(func=revisions)

    p = commands.add_parser("doctor", help="compare a revgate doctor report with the spans that imbhd holds")
    p.add_argument("imbh_url")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--namespace", default="demo")
    p.add_argument("--deployment", required=True)
    p.add_argument("--status", required=True, choices=["ok", "checks_failed"])
    p.add_argument("--check", action="append", default=[], help="<name>=<ok|failed>:<count>, in the order of the report")
    p.add_argument("--truncated", action="store_true", help="IMBH holds more rows than doctor reads")
    p.set_defaults(func=doctor)

    args = parser.parse_args()
    sys.exit(args.func(args) or 0)


if __name__ == "__main__":
    main()
