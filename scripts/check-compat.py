import http.server
import json
import os
import pathlib
import resource
import statistics
import subprocess
import sys
import threading
import time


def spans(failures):
    for prefix, revision, count in [("b", "blue", 0), ("c", "green", failures)]:
        for i in range(100):
            yield dict(
                trace_id=prefix + f"{i:031x}",
                span_id=f"{i:016x}",
                route="GET /checkout",
                revision=revision,
                http_status=503 if i < count else 200,
            )


def encode(rows, store):
    if store == "imbh":
        return rows
    if store == "clickhouse":
        return dict(
            meta=[],
            data=[r | dict(http_status=str(r["http_status"])) for r in rows],
            rows=len(rows),
            statistics=dict(elapsed=0.001, rows_read=len(rows), bytes_read=0),
        )
    traces = []
    for r in rows:
        attrs = [
            dict(key="kind", value=dict(stringValue="server")),
            dict(
                key="k8s.pod.label.pod-template-hash",
                value=dict(stringValue=r["revision"]),
            ),
            dict(
                key="http.response.status_code",
                value=dict(intValue=str(r["http_status"])),
            ),
        ]
        span = dict(
            spanID=r["span_id"],
            name=r["route"],
            durationNanos="5000",
            startTimeUnixNano="1796216232725657000",
            attributes=attrs,
        )
        group = dict(spans=[span], matched=1)
        traces.append(dict(traceID=r["trace_id"], spanSet=group, spanSets=[group]))
    return dict(traces=traces, metrics=dict(completedJobs=1, totalJobs=1))


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(self.server.body)))
        self.end_headers()
        self.wfile.write(self.server.body)

    do_POST = do_GET


def replay(binary, server, store, case):
    rows = list(spans(10 if case == "regression" else 1))
    if case == "partial":
        rows.pop()
    if case == "invalid":
        rows[-1]["http_status"] = 999
    server.body = json.dumps(encode(rows, store)).encode()
    command = [
        binary,
        "compare",
        "--namespace",
        "demo",
        "--deployment",
        "checkout",
        "--run-id",
        "smoke-42",
        "--route",
        "GET /checkout",
        "--baseline",
        "blue",
        "--candidate",
        "green",
        "--expected-per-revision",
        "100",
        "--max-delta-pp",
        "5",
        "--timeout",
        "1s",
        "--poll-interval",
        "100ms",
        "--output",
        "json",
        "--store",
        store,
        "--" + store + "-url",
        f"http://127.0.0.1:{server.server_port}",
    ]
    start = time.perf_counter_ns()
    run = subprocess.run(
        command, capture_output=True, env={"PATH": os.environ["PATH"]}, timeout=5
    )
    elapsed = (time.perf_counter_ns() - start) / 1e6
    result = json.loads(run.stdout)
    expected = {"pass": 0, "regression": 1, "partial": 3, "invalid": 4}
    if run.returncode != expected[case]:
        raise ValueError(store, case, run.returncode, result)
    status = {
        "pass": "pass",
        "regression": "regression",
        "partial": "inconclusive",
        "invalid": "query_failed",
    }
    if result.get("schema_version") != 1 or result.get("status") != status[case]:
        raise ValueError(case, result)
    if case != "invalid":
        for side, total, errors in [
            ("baseline", 100, 0),
            (
                "candidate",
                99 if case == "partial" else 100,
                10 if case == "regression" else 1,
            ),
        ]:
            if result[side]["observed"] != total or result[side]["http_5xx"] != errors:
                raise ValueError(side, result)
    if case == "partial" and result.get("reason") != "insufficient_spans":
        raise ValueError(result)
    return [
        result.get(k)
        for k in ("schema_version", "status", "reason", "baseline", "candidate")
    ], elapsed


def check(binary):
    with http.server.HTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for case in ("pass", "regression", "partial", "invalid"):
                results = [
                    replay(binary, server, store, case)
                    for store in ("imbh", "clickhouse", "tempo")
                ]
                if any(r != results[0][0] for r, _ in results):
                    raise ValueError(case, results)
                print(case, results[0][0], flush=True)
                if case == "pass":
                    print("first_ms", results[0][1])
                    times = [replay(binary, server, "imbh", case)[1] for _ in range(30)]
                    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
                    memory = peak if sys.platform == "darwin" else peak * 1024
                    if (
                        results[0][1] > 2000
                        or sorted(times)[28] > 500
                        or memory > 128 * 1024 * 1024
                    ):
                        raise ValueError(
                            "process budget exceeded",
                            results[0][1],
                            sorted(times)[28],
                            memory,
                        )
                    print(
                        "median_ms",
                        statistics.median(times),
                        "p95_ms",
                        sorted(times)[28],
                        "rss_bytes",
                        memory,
                    )
        finally:
            server.shutdown()


if __name__ == "__main__":
    check(str(pathlib.Path(sys.argv[1]).resolve(strict=True)))
