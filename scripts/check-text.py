import argparse, itertools, json, os, pathlib, pty, re, select, shlex, subprocess, sys, time

WORDS = {
    "ok": "OK", "pass": "PASS", "regression": "REGRESSION", "inconclusive": "INCONCLUSIVE",
    "query_failed": "QUERY FAILED", "checks_failed": "CHECKS FAILED", "not_found": "NOT FOUND",
    "cluster_failed": "CLUSTER FAILED", "incomplete": "INCOMPLETE",
}
COLORS = ("\x1b[1;32m", "\x1b[1;31m", "\x1b[1;33m", "\x1b[0m")
WARNINGS = {
    "allowance_below_resolution": "the allowance is below the resolution: one failed request decides the verdict",
    "allowance_within_chance": "the allowance is inside the interval: chance alone can decide the verdict at these counts",
}
HIDDEN = set("؜‎‏  ") | {chr(c) for c in range(0x202A, 0x202F)} | {chr(c) for c in range(0x2066, 0x206A)}


class Checks:
    def __init__(self):
        self.lines, self.failed = [], 0

    def expect(self, ok, text):
        self.lines.append(("ok    " if ok else "FAIL  ") + text)
        self.failed += 0 if ok else 1
        return ok

    def finish(self):
        print("\n".join(self.lines))
        return 1 if self.failed else 0


def hidden(c):
    return (c != "\n" and (ord(c) < 0x20 or 0x7F <= ord(c) <= 0x9F)) or c in HIDDEN


def field(text, label):
    for line in text.splitlines():
        if line.strip().startswith(label + "  "):
            return line.strip()[len(label):].strip()
    return None


def row(text, first):
    for line in text.splitlines():
        words = line.split()
        if words and words[0] == first:
            return words
    return None


def next_commands(text):
    lines = text.splitlines()
    return [line.strip() for line in lines[lines.index("next") + 1:]] if "next" in lines else []


def first_words(text, header):
    lines = text.splitlines()
    at = next((i for i, line in enumerate(lines) if line.split()[:len(header)] == header), None)
    if at is None:
        return None
    rows = itertools.takewhile(lambda line: line != "", lines[at + 1:])
    return [line.split()[0] for line in rows]


def headline(text):
    return text.splitlines()[0].split("  ", 1)[-1]


def rate_ok(shown, failed, observed):
    if observed == 0:
        return shown == "-"
    return shown.endswith("%") and abs(float(shown[:-1]) - 100 * failed / observed) <= 0.005


def duration(ns):
    if ns < 1_000:
        return f"{ns} ns"
    if ns < 1_000_000:
        return f"{ns / 1e3:.1f} µs"
    if ns < 1_000_000_000:
        return f"{ns / 1e6:.1f} ms"
    return f"{ns / 1e9:.2f} s"


RANK = {"pass": 0, "inconclusive": 1, "regression": 2}
RUN = ("schema_version", "expected_per_revision", "max_delta_pp")


def route_blocks(text):
    blocks, name = {}, None
    for line in text.splitlines():
        if line.startswith("route  "):
            name = line[len("route  "):]
            blocks[name] = []
        elif line == "next":
            name = None
        elif name is not None:
            blocks[name].append(line[2:] if line.startswith("  ") else line)
    return {name: "\n".join(lines).strip("\n") for name, lines in blocks.items()}


def check_routes(c, report, text):
    routes = report["routes"]
    worst = [r for r in routes if r["status"] == report["status"]]
    if report["status"] == "regression":
        summary = f"the 5xx rate of the candidate rose by more than the allowance on {len(worst)} of {len(routes)} routes"
    elif report["status"] == "inconclusive":
        summary = f"fewer spans than expected on {len(worst)} of {len(routes)} routes"
    else:
        summary = f"the 5xx rate of the candidate stayed within the allowance on all {len(routes)} routes"
    c.expect(headline(text) == summary, f"the headline says {summary!r}")
    order = sorted(routes, key=lambda r: -RANK[r["status"]])
    lines = text.splitlines()
    table = list(itertools.takewhile(lambda line: line != "", lines[3:]))
    c.expect(lines[2].split() == ["status", "difference", "route"], "a table of the routes follows the headline")
    shown = [(line[2:].split("  ")[0], line.rstrip().rsplit("  ", 1)[-1].strip()) for line in table]
    c.expect(shown == [(WORDS[r["status"]], r["route"]) for r in order], "the table has a row for each route of the JSON, worst first")
    blocks = route_blocks(text)
    c.expect(list(blocks) == [r["route"] for r in order], "a block under the name of each route follows, worst first")
    for route in order:
        alone = {**{k: report[k] for k in RUN}, **{k: v for k, v in route.items() if k != "route"}}
        block = blocks.get(route["route"], "")
        c.expect(block.startswith(WORDS[route["status"]] + "  "), f"the block of {route['route']!r} starts with {WORDS[route['status']]}")
        check_compare(c, alone, block)


def check_compare(c, report, text):
    if report["status"] == "query_failed":
        c.expect(field(text, "error") == report["error"], "the error is the error of the JSON")
        return
    if "routes" in report:
        check_routes(c, report, text)
        return
    if report["status"] == "regression":
        summary = "the 5xx rate of the candidate rose by more than the allowance"
    elif report["status"] == "pass":
        summary = f"the 5xx rate of the candidate {'rose within the allowance' if report['delta_pp'] > 0 else 'did not rise'}"
    else:
        short = [f"the {role} has {report[role]['observed']}" for role in ("baseline", "candidate")
                 if report[role]["observed"] < report["expected_per_revision"]]
        summary = f"fewer spans than expected: {' and '.join(short)} of {report['expected_per_revision']}"
    c.expect(headline(text) == summary, f"the headline says {summary!r}")
    c.expect(first_words(text, ["revision", "requests"]) == [report[role]["revision"] for role in ("baseline", "candidate")],
             "the table has the baseline and the candidate and no other row")
    for role in ("baseline", "candidate"):
        tally = report[role]
        words = row(text, tally["revision"]) or []
        c.expect(len(words) == 5 and words[4] == role, f"the {role} row names {tally['revision']} as the {role}")
        if len(words) == 5:
            c.expect(words[1] == str(tally["observed"]) and words[2] == str(tally["http_5xx"]),
                     f"the {role} row shows {tally['observed']} requests and {tally['http_5xx']} 5xx")
            c.expect(rate_ok(words[3], tally["http_5xx"], tally["observed"]), f"the {role} rate {words[3]} is the rate of its counts")
    shown = field(text, "difference")
    if "delta_pp" in report:
        value = float(shown.removesuffix(" pp")) if shown else None
        c.expect(value is not None and abs(value - report["delta_pp"]) <= 0.005, f"the difference {shown} is delta_pp {report['delta_pp']}")
    else:
        c.expect(shown is None, "an inconclusive verdict shows no difference")
    allowed = field(text, "allowed") or ""
    c.expect(float(allowed.removesuffix(" pp") or "nan") == float(report["max_delta_pp"]), f"the allowance {allowed} is max_delta_pp")
    c.expect(field(text, "expected") == f"{report['expected_per_revision']} spans per revision", "the expected count is expected_per_revision")
    resolution, interval = field(text, "resolution"), field(text, "interval")
    if "resolution_pp" in report:
        step = re.fullmatch(r"(\S+) pp per failed request", resolution or "")
        c.expect(step is not None and abs(float(step[1]) - report["resolution_pp"]) <= 0.05 * report["resolution_pp"],
                 f"the resolution {resolution} is resolution_pp {report['resolution_pp']}")
        ends = re.fullmatch(r"(\S+) to (\S+) pp \(95%\)", interval or "")
        c.expect(ends is not None and all(abs(float(ends[i + 1]) - report["interval_pp"][side]) <= 0.005 for i, side in enumerate(("low", "high"))),
                 f"the interval {interval} is interval_pp {report['interval_pp']}")
    else:
        c.expect(resolution is None and interval is None, "an inconclusive verdict shows no resolution and no interval")
    shown = [line[len("  warning  "):] for line in text.splitlines() if line.startswith("  warning  ")]
    c.expect(shown == [WARNINGS[w] for w in report.get("warnings", [])], f"each warning of the JSON is a line that starts with the word warning, in order: {shown}")
    evidence = [line.split() for line in text.splitlines() if re.fullmatch(r"    [0-9a-f]{32}  HTTP \d{3}", line)]
    c.expect(evidence == [[e["trace_id"], "HTTP", str(e["http_status"])] for e in report["evidence"]], "the evidence is the evidence of the JSON, in order")


def check_revisions(c, report, text):
    if report["status"] != "ok":
        c.expect(field(text, "error") == report["error"], "the error is the error of the JSON")
        return
    names = [revision["revision"] for revision in report["revisions"]]
    served = f"{len(names)} revision{'s' if len(names) != 1 else ''} served spans, oldest first" if names else "no revision served a matching span"
    c.expect(headline(text) == served, f"the headline says {served!r}")
    c.expect((first_words(text, ["revision", "requests"]) or []) == names, "the table has a row for each revision of the JSON and no other")
    at = []
    for revision in report["revisions"]:
        words = row(text, revision["revision"]) or []
        values = [revision["revision"], str(revision["observed"]), str(revision["http_5xx"])]
        c.expect(words[:3] == values and words[4:6] == [revision["first_seen"], revision["last_seen"]] and
                 rate_ok(words[3], revision["http_5xx"], revision["observed"]), f"the row of {revision['revision']} shows its JSON values")
        at.append(text.find(f"\n  {revision['revision']} "))
    c.expect(at == sorted(at), "the revisions are in the order of the JSON, oldest first")
    if not report["revisions"]:
        c.expect("no revision served a matching span" in text.splitlines()[0], "no revision is said in words")


def check_doctor(c, report, text):
    if report["status"] not in ("ok", "checks_failed"):
        c.expect(field(text, "error") == report["error"], "the error is the error of the JSON")
        return
    lines = text.splitlines()
    failed = sum(check["result"] == "failed" for check in report["checks"])
    total = len(report["checks"])
    spans = report["checks"][0].get("spans") if report["checks"] else None
    if failed == 0 and report["checks"] and report["checks"][0]["name"] == "spans_found":
        summary = f"every check passed in {spans} span{'s' if spans != 1 else ''}"
    else:
        summary = f"{failed} of {total} check{'s' if total != 1 else ''} failed"
    c.expect(headline(text) == summary, f"the headline says {summary!r}")
    start = lines.index("") + 1 if "" in lines else len(lines)
    block = list(itertools.takewhile(lambda line: line != "", lines[start:]))
    shown = [line.split()[1] for line in block if re.match(r"  \S", line)]
    c.expect(shown == [check["name"] for check in report["checks"]], "a line names each check of the JSON, in order, and no other")
    for check in report["checks"]:
        at = next((i for i, line in enumerate(lines) if line.split()[1:2] == [check["name"]]), None)
        if not c.expect(at is not None, f"a line names {check['name']}"):
            continue
        words = lines[at].split()
        count = [str(check["spans"]), "spans" if check["spans"] != 1 else "span"] if "spans" in check else [str(check["failing"]), "failing"]
        c.expect(words[0] == check["result"] and words[2:] == count, f"{check['name']} shows {check['result']} and {' '.join(count)}")
        below = list(itertools.takewhile(lambda line: line.startswith("          "), lines[at + 1:]))
        traces = [line.split()[-1] for line in below if not line.strip().startswith("fix ")]
        c.expect(traces == check.get("trace_ids", []), f"{check['name']} names the trace IDs of the JSON")
        c.expect(any(line.strip().startswith("fix ") for line in below) == (check["result"] == "failed"), f"{check['name']} says what to fix only when it failed")
        if check["result"] == "failed" and "attribute" in check:
            c.expect(any(line.strip().startswith("fix ") and f" {check['attribute']} " in line for line in below), f"{check['name']} names {check['attribute']} in what to fix")


def check_trace(c, report, text):
    if report["status"] == "not_found":
        c.expect(report["trace_id"] in text.splitlines()[0], "the headline names the trace")
        return
    if report["status"] != "ok":
        c.expect(field(text, "error") == report["error"], "the error is the error of the JSON")
        return
    c.expect(text.splitlines()[0].startswith(f"OK  trace {report['trace_id']}, "), "the headline names the trace")
    glyphs = re.compile(r"^  [│├└─ ]*")
    lines = text.splitlines()
    c.expect(("  some spans, exceptions, or texts were left out or cut" in lines[:2]) == report["truncated"],
             "the text says that the view was cut only when truncated is true")
    rest = [glyphs.sub("", line) for line in lines[lines.index("") + 1:]]
    details = [line for line in rest if line.startswith(("message  ", "exception"))]
    c.expect(len(rest) - len(details) == len(report["spans"]), f"the tree draws {len(report['spans'])} spans")
    for span in report["spans"]:
        words = [span["name"], span["kind"]] + ([span["service"]] if span["service"] else [])
        words += [duration(span["duration_ns"]), span["status_code"]]
        words += [f"HTTP {span['http_status']}"] if span["http_status"] else []
        words += [f"revision {span['revision']}"] if span["revision"] else []
        c.expect(rest.count("  ".join(words)) == 1, f"span {span['span_id']} is drawn once with its JSON values")
        if span["status_message"]:
            c.expect(f"message    {span['status_message']}" in details, f"span {span['span_id']} shows its status message")
        for e in span["exceptions"]:
            shown = ": ".join(v for v in (e["type"], e["message"]) if v)
            c.expect(("exception  " + shown).rstrip() in details, f"span {span['span_id']} shows exception {shown[:30]!r}")


def check_send(c, report, text):
    requested = f"{report['requested']} request{'s' if report['requested'] != 1 else ''}"
    c.expect(headline(text) == f"{report['answered']} of {requested} answered", "the headline counts the answered requests of the JSON")
    names = [revision["revision"] or "none" for revision in report["revisions"]]
    c.expect((first_words(text, ["revision", "answered"]) or []) == names, "the table has a row for each revision of the JSON and no other")
    c.expect(field(text, "run") == report["run_id"], "the run is run_id")
    for name in ("requested", "sent", "answered"):
        c.expect(field(text, name) == str(report[name]), f"{name} is {report[name]}")
    if "error" in report:
        c.expect(field(text, "error") == report["error"], "the error is the error of the JSON")
    for revision in report["revisions"]:
        name = revision["revision"] or "none"
        words = row(text, name) or []
        statuses = ", ".join(f"{s}: {n}" for s, n in revision["statuses"].items())
        c.expect(words[1:2] == [str(revision["answered"])] and " ".join(words[2:]) == statuses, f"the row of {name} shows its answers and statuses")
    evidence = [line.split()[1:] for line in text.splitlines() if re.fullmatch(r"    [0-9a-f]{32}  HTTP \d{3}  \S+", line)]
    want = [["HTTP", str(e["http_status"]), r["revision"] or "none"] for r in report["revisions"] for e in r["evidence"]]
    c.expect(evidence == want, "the evidence is the evidence of the JSON")


CHECKS = {"compare": check_compare, "revisions": check_revisions, "doctor": check_doctor, "trace": check_trace, "send": check_send}


def run_next(c, binary, text):
    lines = next_commands(text)
    if not lines or (len(lines) > 1 and lines[1].startswith("add ")):
        return
    words = shlex.split(lines[0])
    done = subprocess.run([binary] + words[1:], capture_output=True, timeout=60)
    ran = done.returncode in (0, 1, 3) and bool(json.loads(done.stdout or b"null"))
    c.expect(ran, f"the next command runs and ends in a verdict, exit {done.returncode}: {lines[0]}")


def values(args):
    c = Checks()
    root = pathlib.Path(args.dir)
    report = json.loads((root / "json" / "stdout.json").read_text())
    raw = (root / "text" / "stdout.txt").read_bytes()
    text = raw.decode()
    codes = [(root / side / "exit-code.txt").read_text().strip() for side in ("json", "text")]
    c.expect(codes == [args.exit_code] * 2, f"both renderings exit {args.exit_code}: {codes}")
    c.expect(not raw.lstrip().startswith(b"{"), "the text is not JSON")
    c.expect(not any(hidden(ch) for ch in text), "the text holds no control, bidi, or separator character")
    c.expect(text.endswith("\n") and not text.endswith("\n\n"), "the text ends in one newline")
    c.expect(text.startswith(WORDS[report["status"]] + "  "), f"the headline starts with {WORDS[report['status']]}")
    CHECKS[args.command](c, report, text)
    if args.binary:
        run_next(c, args.binary, text)
    return c.finish()


def on_terminal(command, env):
    pid, fd = pty.fork()
    if pid == 0:
        os.execvpe(command[0], command, env)
    out, deadline = b"", time.monotonic() + 60
    while time.monotonic() < deadline:
        ready, _, _ = select.select([fd], [], [], 1)
        if not ready:
            continue
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if not chunk:
            break
        out += chunk
    _, status = os.waitpid(pid, 0)
    return out.decode().replace("\r\n", "\n"), os.waitstatus_to_exitcode(status)


def terminal(args):
    c = Checks()
    root = pathlib.Path(args.dir)
    piped = (root / "text" / "stdout.txt").read_text()
    progress = (root / "text" / "stderr.txt").read_text()
    base = {k: v for k, v in os.environ.items() if k not in ("NO_COLOR", "REVGATE_OUTPUT")}
    base["TERM"] = "xterm-256color"
    command = [args.binary] + args.args
    colored, code = on_terminal(command, base)
    (root / "terminal-color.txt").write_text(colored)
    c.expect(str(code) == args.exit_code, f"on a terminal it exits {args.exit_code}: {code}")
    c.expect(colored.startswith(progress), "the progress on stderr comes first, in whole lines")
    shown = colored[len(progress):]
    c.expect(shown.split("  ", 1)[0] in {f"{color}{word}\x1b[0m" for color in COLORS[:3] for word in WORDS.values()},
             "on a terminal the headline starts with a colored status word")
    plain = shown
    for code_ in COLORS:
        plain = plain.replace(code_, "")
    c.expect(plain == piped, "without its color codes the terminal text is the text of --output text")
    if "\n  warning  " in piped:
        c.expect("\n  \x1b[1;33mwarning\x1b[0m  " in shown, "on a terminal the word warning is colored and still a word")
    c.expect("\x1b" not in plain, "color codes are the only escape sequences")
    for name, extra in (("no-color", {"NO_COLOR": "1"}), ("dumb", {"TERM": "dumb"})):
        out, code = on_terminal(command, {**base, **extra})
        (root / f"terminal-{name}.txt").write_text(out)
        c.expect(out == progress + piped and str(code) == args.exit_code, f"with {next(iter(extra.items()))} the terminal shows the plain text")
    out, _ = on_terminal(command + ["--output", "json"], base)
    c.expect(out.startswith(progress) and json.loads(out[len(progress):])["schema_version"] == 1, "--output json still writes JSON to a terminal")
    return c.finish()


def main():
    parser = argparse.ArgumentParser(description="Check that the text output of revgate shows the values of its JSON output.")
    commands = parser.add_subparsers(dest="mode", required=True)
    p = commands.add_parser("values", help="compare <dir>/text/stdout.txt with <dir>/json/stdout.json of the same run")
    p.add_argument("dir")
    p.add_argument("command", choices=sorted(CHECKS))
    p.add_argument("exit_code")
    p.add_argument("--binary", help="run the next command that the text prints with this binary")
    p.set_defaults(run=values)
    p = commands.add_parser("terminal", help="run revgate on a pseudo-terminal and compare with <dir>/text")
    p.add_argument("dir")
    p.add_argument("exit_code")
    p.add_argument("binary")
    p.add_argument("args", nargs=argparse.REMAINDER)
    p.set_defaults(run=terminal)
    args = parser.parse_args()
    sys.exit(args.run(args))


main()
