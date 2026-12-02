import argparse, datetime, http.server, importlib.util, json, os, pathlib, subprocess, sys, threading, time, unicodedata, urllib.error, urllib.request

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
    if args.regressions is not None:
        want = [name for name in args.regressions.split(",") if name]
        checks.expect(report.get("regressions") == want, f"regressions is {report.get('regressions')}, want {want}")
    if args.candidate_p95_at_least_ns is not None:
        latency = report.get("latency") or {}
        candidate_p95 = latency.get("candidate_p95_ns") or 0
        baseline_p95 = latency.get("baseline_p95_ns")
        checks.expect(candidate_p95 >= args.candidate_p95_at_least_ns,
                      f"candidate p95 is {candidate_p95} ns, the delay makes it at least {args.candidate_p95_at_least_ns} ns")
        checks.expect(isinstance(baseline_p95, int) and baseline_p95 < args.candidate_p95_at_least_ns,
                      f"baseline p95 is {baseline_p95} ns, want below {args.candidate_p95_at_least_ns} ns without the delay")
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


def owned_replica_sets(deployment_path, replica_sets_path):
    uid = json.load(open(deployment_path))["metadata"]["uid"]
    owned = {}
    for item in json.load(open(replica_sets_path))["items"]:
        metadata = item["metadata"]
        owners = [ref for ref in metadata.get("ownerReferences", []) if ref.get("controller") and ref.get("uid") == uid]
        if owners:
            owned[metadata["labels"]["pod-template-hash"]] = {
                "revision": int(metadata["annotations"]["deployment.kubernetes.io/revision"]),
                "replicas": item["spec"]["replicas"],
                "ready_replicas": item.get("status", {}).get("readyReplicas", 0),
            }
    return owned


def cluster_revisions(args):
    checks = Checks()
    report = json.load(open(args.report))
    plain = json.load(open(args.plain))
    exit_code = int(open(args.exit_code).read())
    checks.expect(report.get("status") == "ok", f"status is {report.get('status')}, want ok")
    checks.expect(exit_code == 0, f"exit code is {exit_code}, want 0")
    before = owned_replica_sets(args.deployment, args.before)
    after = owned_replica_sets(args.deployment, args.after)
    checks.expect(before == after, f"kubectl read the same ReplicaSets before and after revgate: {before} and {after}")
    listed = report.get("revisions", [])
    spans = [{key: value for key, value in entry.items() if key != "replica_set"} for entry in listed]
    checks.expect(spans == plain.get("revisions"), "the span fields of each revision equal the revisions report without --cluster")
    for entry in listed:
        hash_ = entry.get("revision")
        checks.expect(entry.get("replica_set") == after.get(hash_),
                      f"{hash_}: revgate reports the ReplicaSet {json.dumps(entry.get('replica_set'))}, "
                      f"kubectl reads {json.dumps(after.get(hash_))}")
    for hash_ in args.ready:
        state = next((e.get("replica_set") for e in listed if e.get("revision") == hash_), None) or {}
        checks.expect(state.get("ready_replicas", 0) > 0, f"{hash_}: revgate reports {state.get('ready_replicas')} ready replicas, want at least 1")
    spanned = {entry.get("revision") for entry in listed}
    want = sorted(({"revision": hash_, "replica_set": state} for hash_, state in after.items() if hash_ not in spanned),
                  key=lambda e: (e["replica_set"]["revision"], e["revision"]))
    checks.expect(report.get("without_spans") == want,
                  f"without_spans is {json.dumps(report.get('without_spans'))}, kubectl reads {json.dumps(want)}")
    checks.expect(len(want) > 0, f"kubectl reads {len(want)} ReplicaSets of earlier revisions, want at least 1")
    return checks.finish()


DEFAULT_ATTRIBUTES = {
    "revision_hash": "k8s.pod.label.pod-template-hash",
    "run_id": "revgate.run_id",
    "status_code": "http.response.status_code",
}


def broken(name, attribute):
    if name == "revision_hash":
        return f"json_get_str(resource, {sql_literal(attribute)}) IS NULL"
    if name == "run_id":
        return f"json_get_str(attributes, {sql_literal(attribute)}) IS NULL"
    if name == "status_code":
        number = f"json_get_num(attributes, {sql_literal(attribute)})"
        return f"coalesce(CASE WHEN abs({number}) < 1e300 THEN {number} END NOT BETWEEN 100 AND 599, true)"
    return "NOT (name ~ '^[A-Z]+ /')"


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
    want_attributes = dict(DEFAULT_ATTRIBUTES, **dict(a.split("=", 1) for a in args.attribute))
    for entry in listed[1:]:
        want_attribute = want_attributes.get(entry.get("name"))
        checks.expect(entry.get("attribute") == want_attribute,
                      f"{entry.get('name')}: attribute is {entry.get('attribute')}, want {want_attribute}")
        traces = entry.get("trace_ids", [])
        failing = entry.get("failing", 0)
        checks.expect(len(traces) == min(3, failing) and traces == sorted(set(traces)),
                      f"{entry.get('name')}: trace_ids {traces} are min(3, {failing}) distinct IDs in order")
        for trace_id in traces:
            rows = query(args.imbh_url, f"SELECT count(*) AS n FROM spans WHERE {scope} "
                                        f"AND hex(trace_id) = {sql_literal(trace_id)} AND {broken(entry.get('name'), want_attribute)}")
            checks.expect(rows[0]["n"] >= 1, f"{entry.get('name')}: imbhd holds a span of trace {trace_id} that breaks the rule")
    return checks.finish()


def app(args):
    encoder = load_encoder()
    lock = threading.Lock()
    counts = {"requests": 0, "candidate": 0}

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def answer(self, status, revision):
            self.send_response(status)
            if revision:
                self.send_header("x-revgate-revision", revision)
            self.send_header("Content-Length", "2")
            self.end_headers()
            self.wfile.write(b"ok")

        def do_GET(self):
            if self.path == "/healthz":
                return self.answer(200, None)
            with lock:
                index = counts["requests"]
                counts["requests"] += 1
                if index % 2 == 0:
                    revision, status = args.baseline, 200
                else:
                    revision = args.candidate
                    status = 500 if counts["candidate"] % 10 == 0 else 200
                    counts["candidate"] += 1
            _, trace_id, parent, _ = self.headers.get("traceparent", "").split("-")
            attrs = {"http.request.method": "GET", "http.route": "/checkout", "http.response.status_code": status}
            if self.headers.get("x-revgate-run-id"):
                attrs["revgate.run_id"] = self.headers["x-revgate-run-id"]
            now = time.time_ns()
            span = encoder.encode_span(bytes.fromhex(trace_id), os.urandom(8), bytes.fromhex(parent), ROUTE, KINDS["SERVER"],
                                       attrs, now, now + 1_000_000)
            resource = {"service.name": "checkout", "k8s.namespace.name": "demo", "k8s.deployment.name": "checkout",
                        "k8s.pod.label.pod-template-hash": revision}
            encoder.post(args.imbh_url, encoder.request(resource, [span], "checkout"))
            self.answer(status, revision)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"app: answers at http://127.0.0.1:{args.port}, alternating {args.baseline} and {args.candidate}, "
          f"every tenth {args.candidate} response 500, spans to {args.imbh_url}", flush=True)
    server.serve_forever()


def sent(args):
    checks = Checks()
    totals, evidence = {}, []
    for item in args.sent:
        path, exit_path = item.split(",")
        report = json.load(open(path))
        exit_code = int(open(exit_path).read())
        checks.expect(report.get("status") == "ok" and exit_code == 0,
                      f"{path}: status {report.get('status')}, exit code {exit_code}, want ok and 0")
        checks.expect(report.get("run_id") == args.run_id, f"{path}: run_id is {report.get('run_id')}, want {args.run_id}")
        checks.expect(report.get("requested") == report.get("sent") == report.get("answered"),
                      f"{path}: requested {report.get('requested')}, sent {report.get('sent')}, answered {report.get('answered')}")
        listed = report.get("revisions", [])
        checks.expect(sum(e.get("answered", 0) for e in listed) == report.get("answered") and report.get("truncated") is False,
                      f"{path}: the revisions add up to answered {report.get('answered')} and nothing is left out")
        for entry in listed:
            revision = entry.get("revision")
            checks.expect(revision in (args.baseline, args.candidate),
                          f"{path}: revision {revision} answered, want {args.baseline} or {args.candidate}")
            statuses = entry.get("statuses", {})
            checks.expect(sum(statuses.values()) == entry.get("answered"), f"{path}: the statuses of {revision} add up to its answered")
            total = totals.setdefault(revision, {"observed": 0, "http_5xx": 0})
            total["observed"] += entry.get("answered", 0)
            total["http_5xx"] += sum(n for code, n in statuses.items() if code.startswith("5"))
            if revision == args.candidate:
                evidence.extend(entry.get("evidence", []))
    for revision in (args.baseline, args.candidate):
        seen = totals.get(revision, {"observed": 0})["observed"]
        checks.expect(seen >= args.min_observed, f"{revision} answered {seen} requests, the journey needs at least {args.min_observed}")
    stored = stored_revisions(args.imbh_url, args.run_id, ROUTE)
    checks.expect(sorted(stored) == sorted(totals), f"imbhd holds spans of {sorted(stored)}, send saw {sorted(totals)}")
    for revision, total in sorted(totals.items()):
        row = stored.get(revision, {})
        checks.expect(row.get("stored") == row.get("observed") == total["observed"] and row.get("http_5xx") == total["http_5xx"],
                      f"{revision}: imbhd stores {row.get('stored')} rows of {row.get('observed')} spans with http_5xx "
                      f"{row.get('http_5xx')}; send counted {total['observed']} responses with http_5xx {total['http_5xx']}")
    report = json.load(open(args.report))
    exit_code = int(open(args.exit_code).read())
    checks.expect(report.get("status") == args.status, f"compare status is {report.get('status')}, want {args.status}")
    checks.expect(exit_code == EXIT_CODES[args.status], f"compare exit code is {exit_code}, want {EXIT_CODES[args.status]}")
    for side, revision in (("baseline", args.baseline), ("candidate", args.candidate)):
        got = report.get(side, {})
        total = totals.get(revision, {"observed": 0, "http_5xx": 0})
        checks.expect(got.get("revision") == revision and got.get("observed") == total["observed"]
                      and got.get("http_5xx") == total["http_5xx"],
                      f"{side} {revision}: compare observed {got.get('observed')}, http_5xx {got.get('http_5xx')}; "
                      f"send counted {total['observed']}, http_5xx {total['http_5xx']}")
    want = sorted(evidence, key=lambda e: e["trace_id"])[:3]
    checks.expect(report.get("evidence") == want, f"compare evidence {report.get('evidence')} is the first three "
                                                   f"candidate 5xx trace IDs that send printed: {want}")
    return checks.finish()


def expected(args):
    totals = {}
    for path in args.reports:
        for entry in json.load(open(path)).get("revisions", []):
            totals[entry.get("revision")] = totals.get(entry.get("revision"), 0) + entry.get("answered", 0)
    print(min(totals.get(revision, 0) for revision in args.revisions))


TRACE_EXIT_CODES = {"ok": 0, "not_found": 6}
MAX_SPANS, MAX_EXCEPTIONS, NAME_LIMIT, MESSAGE_LIMIT = 64, 4, 256, 1024
HIDDEN = {"\u061c", "\u200e", "\u200f", "\u2028", "\u2029"} | {chr(c) for c in range(0x202A, 0x202F)} | {chr(c) for c in range(0x2066, 0x206A)}


def shown(text, limit):
    if text is None:
        return None, False
    kept = ""
    for c in text:
        c = "\ufffd" if unicodedata.category(c) == "Cc" or c in HIDDEN else c
        if len((kept + c).encode()) > limit:
            return kept, True
        kept += c
    return kept, False


def attribute_text(value):
    return value if value is None or isinstance(value, str) else json.dumps(value, separators=(",", ":"))


def stored_trace(imbh_url, trace_id):
    rows = query(imbh_url, "SELECT hex(span_id) AS span_id, hex(parent_span_id) AS parent_span_id, name, kind, service, "
                           "arrow_cast(start_time, 'Int64') AS start_ns, duration_ns, status_code, status_message, "
                           f"attributes, resource, events FROM spans WHERE hex(trace_id) = {sql_literal(trace_id)}")
    spans = {}
    for row in rows:
        events = json.loads(row["events"]) if row["events"] else []
        spans[row["span_id"].lower()] = {
            "span_id": row["span_id"].lower(),
            "parent_span_id": row["parent_span_id"].lower() if row["parent_span_id"] else None,
            "name": row["name"], "kind": row["kind"].lower(), "service": row["service"], "start_ns": row["start_ns"],
            "duration_ns": row["duration_ns"], "status_code": row["status_code"].lower(), "status_message": row["status_message"],
            "http_status": json.loads(row["attributes"]).get("http.response.status_code"),
            "revision": json.loads(row["resource"]).get("k8s.pod.label.pod-template-hash"),
            "exceptions": [[attribute_text(e.get("attributes", {}).get("exception.type")),
                            attribute_text(e.get("attributes", {}).get("exception.message"))]
                           for e in events if e.get("name") == "exception"],
        }
    return len(rows), spans


def expected_view(spans):
    failure = lambda s: s["status_code"] == "error" or s["exceptions"] or 500 <= (s["http_status"] or 0) <= 599
    ordered = sorted(spans.values(), key=lambda s: (s["start_ns"], s["span_id"]))
    truncated = len(ordered) > MAX_SPANS
    if truncated:
        ordered = sorted(sorted(ordered, key=lambda s: not failure(s))[:MAX_SPANS], key=lambda s: (s["start_ns"], s["span_id"]))
    view = []
    for s in ordered:
        texts = []
        def cut(text, limit):
            kept, was_cut = shown(text, limit)
            texts.append(was_cut)
            return kept
        view.append({
            "span_id": s["span_id"], "parent_span_id": s["parent_span_id"], "name": cut(s["name"], NAME_LIMIT),
            "kind": s["kind"], "service": cut(s["service"], NAME_LIMIT), "start_time": rfc_3339(s["start_ns"]),
            "duration_ns": s["duration_ns"], "status_code": s["status_code"],
            "status_message": cut(s["status_message"], MESSAGE_LIMIT), "http_status": s["http_status"],
            "revision": s["revision"],
            "exceptions": [{"type": cut(t, NAME_LIMIT), "message": cut(m, MESSAGE_LIMIT)} for t, m in s["exceptions"][:MAX_EXCEPTIONS]],
        })
        truncated = truncated or any(texts) or len(s["exceptions"]) > MAX_EXCEPTIONS
    return truncated, view


def trace(args):
    checks = Checks()
    report = json.load(open(args.report))
    exit_code = int(open(args.exit_code).read())
    stored, spans = stored_trace(args.imbh_url, args.trace_id)
    status = "ok" if spans else "not_found"
    checks.expect(report.get("status") == args.status, f"status is {report.get('status')}, want {args.status}")
    checks.expect(status == args.status, f"imbhd holds {len(spans)} spans of {args.trace_id}, so the status is {status}")
    checks.expect(exit_code == TRACE_EXIT_CODES[args.status], f"exit code is {exit_code}, want {TRACE_EXIT_CODES[args.status]}")
    checks.expect(report.get("trace_id") == args.trace_id, f"trace_id is {report.get('trace_id')}, want {args.trace_id}")
    checks.expect("stacktrace" not in open(args.report).read(), "the report holds no stack trace")
    if args.status == "not_found":
        checks.expect(sorted(report) == ["schema_version", "status", "trace_id"], f"the not_found object has the keys {sorted(report)}")
        return checks.finish()
    truncated, view = expected_view(spans)
    checks.expect(report.get("span_count") == len(spans), f"span_count is {report.get('span_count')}, imbhd holds {len(spans)} distinct spans in {stored} rows")
    checks.expect(report.get("truncated") == truncated, f"truncated is {report.get('truncated')}, want {truncated}")
    got = report.get("spans", [])
    checks.expect(len(got) == len(view), f"the report keeps {len(got)} spans, want {len(view)}")
    differ = [want["span_id"] for g, want in zip(got, view) if g != want]
    checks.expect(not differ and len(got) == len(view),
                  f"every span equals the span that imbhd stores, with its text shown and cut: {len(differ)} differ, first {differ[:1]}")
    if args.span_count is not None:
        checks.expect(len(spans) == args.span_count, f"imbhd holds {len(spans)} distinct spans, the journey sent {args.span_count}")
    if args.resent is not None:
        checks.expect(stored - len(spans) == args.resent, f"imbhd holds {stored - len(spans)} resent rows, want {args.resent}")
    if args.kept is not None:
        checks.expect(len(got) == args.kept and report.get("truncated") is True,
                      f"the report keeps {len(got)} spans with truncated {report.get('truncated')}, want {args.kept} and true")
    if args.sent:
        sent = json.load(open(args.sent))
        for span_id, exceptions in sent["exceptions"].items():
            checks.expect(spans.get(span_id, {}).get("exceptions") == exceptions,
                          f"imbhd stores the exceptions of span {span_id} as they were sent")
        kept = {s.get("span_id") for s in got}
        checks.expect(set(sent["failures"]) <= kept, f"the report keeps every failing span {sent['failures']}")
    if args.log:
        request = next((r for r in read_log([args.log]) if r["trace_id"] == args.trace_id), None)
        checks.expect(request is not None and request["status"] == 500, f"the sender saw {args.trace_id} fail: {request}")
        want = [{"type": "InjectedFailure", "message": f"injected failure for request {request and request['i']}: FAIL_PERCENT is {args.fail_percent}"}]
        server = [s for s in got if s.get("kind") == "server" and s.get("name") == ROUTE]
        checks.expect(len(server) == 1 and server[0].get("exceptions") == want and server[0].get("status_code") == "error"
                      and server[0].get("http_status") == 500,
                      f"the SERVER span holds the exception {json.dumps(want)}: {json.dumps(server)}")
    if got:
        print("example span: " + json.dumps(got[0])[:2000])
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
    p.add_argument("--regressions")
    p.add_argument("--candidate-p95-at-least-ns", type=int)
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

    p = commands.add_parser("cluster-revisions", help="compare a revgate revisions --cluster report with kubectl and the report without --cluster")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--plain", required=True, help="the revisions report of the same run without --cluster")
    p.add_argument("--deployment", required=True, help="kubectl get deployment checkout --output json")
    p.add_argument("--before", required=True, help="kubectl get replicasets --output json before revgate ran")
    p.add_argument("--after", required=True, help="kubectl get replicasets --output json after revgate ran")
    p.add_argument("--ready", required=True, type=lambda value: value.split(","), help="comma-separated hashes that have ready Pods")
    p.set_defaults(func=cluster_revisions)

    p = commands.add_parser("doctor", help="compare a revgate doctor report with the spans that imbhd holds")
    p.add_argument("imbh_url")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--namespace", default="demo")
    p.add_argument("--deployment", required=True)
    p.add_argument("--status", required=True, choices=["ok", "checks_failed"])
    p.add_argument("--check", action="append", default=[], help="<name>=<ok|failed>:<count>, in the order of the report")
    p.add_argument("--truncated", action="store_true", help="IMBH holds more rows than doctor reads")
    p.add_argument("--attribute", action="append", default=[],
                   help="<check>=<attribute>, the attribute that a check names when it is not the default")
    p.set_defaults(func=doctor)

    p = commands.add_parser("trace", help="compare a revgate trace report with the spans that imbhd stores for the trace")
    p.add_argument("imbh_url")
    p.add_argument("trace_id")
    p.add_argument("--report", required=True)
    p.add_argument("--exit-code", required=True)
    p.add_argument("--status", required=True, choices=sorted(TRACE_EXIT_CODES))
    p.add_argument("--span-count", type=int, help="distinct spans that the journey sent")
    p.add_argument("--resent", type=int, help="rows that imbhd holds twice")
    p.add_argument("--kept", type=int, help="spans that a truncated report keeps")
    p.add_argument("--sent", help="the JSON that send-spans.py --trace printed")
    p.add_argument("--log", help="a sender log of the checkout app that holds the trace")
    p.add_argument("--fail-percent", type=int, help="FAIL_PERCENT of the revision that served the trace")
    p.set_defaults(func=trace)

    p = commands.add_parser("app", help="answer GET requests as two revisions and post the SERVER span of each to imbhd")
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--imbh-url", required=True)
    p.add_argument("--baseline", required=True)
    p.add_argument("--candidate", required=True)
    p.set_defaults(func=app)

    p = commands.add_parser("sent", help="compare revgate send reports with imbhd and with a compare report of the run")
    p.add_argument("imbh_url")
    p.add_argument("run_id")
    p.add_argument("--sent", action="append", required=True, help="<send report>,<exit code file>")
    p.add_argument("--report", required=True, help="the compare report")
    p.add_argument("--exit-code", required=True, help="the exit code file of compare")
    p.add_argument("--baseline", required=True)
    p.add_argument("--candidate", required=True)
    p.add_argument("--status", required=True, choices=sorted(EXIT_CODES))
    p.add_argument("--min-observed", type=int, default=1)
    p.set_defaults(func=sent)

    p = commands.add_parser("expected", help="print the fewest responses that one of the revisions gave across send reports")
    p.add_argument("--revisions", required=True, type=lambda value: value.split(","))
    p.add_argument("reports", nargs="+")
    p.set_defaults(func=expected)

    args = parser.parse_args()
    sys.exit(args.func(args) or 0)


if __name__ == "__main__":
    main()
