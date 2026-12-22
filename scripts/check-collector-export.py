import json
import pathlib
import os
import subprocess
import tempfile
import time
import urllib.request

IMAGE = "otel/opentelemetry-collector-contrib:0.165.0@sha256:e40d61f10c9a617cca1ffd1be4d7e2b3a4b0f0001798ff07e58cabe82e618cea"
CONFIG = """
receivers:
  otlp:
    protocols:
      http:
        endpoint: 0.0.0.0:4318
exporters:
  file:
    path: /tmp/metrics.json
    flush_interval: 100ms
service:
  pipelines:
    metrics:
      receivers: [otlp]
      exporters: [file]
"""
START = 1767225600


def attribute(key, value):
    return dict(key=key, value={"stringValue": value})


def group(revision, pod):
    resource = {"attributes": [attribute("k8s.namespace.name", "demo"),
                               attribute("k8s.deployment.name", "app"),
                               attribute("k8s.pod.uid", pod),
                               attribute("revgate.revision", revision)]}
    points = []
    for i in range(4):
        for code in (200, 500):
            n = 100 * i if code == 200 else 0
            points.append(dict(
                attributes=[attribute("http.route", "/pay"), attribute("http.request.method", "GET"),
                            {"key": "http.response.status_code", "value": {"intValue": str(code)}}],
                startTimeUnixNano=str((START - 60) * 10**9),
                timeUnixNano=str((START + i * 60) * 10**9),
                count=str(n), explicitBounds=[0.25], bucketCounts=[str(n), "0"]))
    metric = dict(name="http.server.request.duration", unit="s",
                  histogram=dict(aggregationTemporality=2, dataPoints=points))
    return dict(resource=resource, scopeMetrics=[dict(metrics=[metric])])


def docker(*args):
    return subprocess.check_output(["docker", *args], timeout=90, text=True).strip()


def run(cid, path):
    endpoint = "http://" + docker("port", cid, "4318/tcp") + "/v1/metrics"
    data = json.dumps({"resourceMetrics": [group("blue", "a"), group("green", "b")]}).encode()
    req = urllib.request.Request(endpoint, data, {"Content-Type": "application/json"})
    for _ in range(40):
        try:
            with urllib.request.urlopen(req, timeout=2) as response:
                if json.load(response).get("partialSuccess"):
                    raise RuntimeError("Incomplete collector response")
            break
        except urllib.error.HTTPError as error:
            raise RuntimeError(error.read()[:256]) from error
        except (ConnectionError, urllib.error.URLError):
            time.sleep(0.25)
    else:
        raise RuntimeError("Collector did not accept the fixture")
    time.sleep(1)
    docker("stop", "-t", "5", cid)
    plan = dict(source="otel", namespace="demo", deployment="app", method="GET", route="/pay",
                baseline="blue", candidate="green", baseline_pods=["a"], candidate_pods=["b"],
                start=START, end=START+180, expected=300)
    docker("cp", cid + ":/tmp/metrics.json", str(path))
    payload = {"plan": plan, "export": json.loads(path.read_text())}
    for expected, code in [(300, 0), (301, 3)]:
        plan["expected"] = expected
        result = subprocess.run(["target/debug/examples/collector"], text=True,
                                input=json.dumps(payload), capture_output=True, timeout=10)
        answer = json.loads(result.stdout)
        print(expected, result.returncode, answer["status"], answer.get("reason", ""))
        if (result.returncode != code
                or answer["status"] != ("validated" if code == 0 else "inconclusive")
                or (code == 3 and answer.get("reason") != "partial_run")):
            raise RuntimeError(str(answer)[:256])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=pathlib.Path.cwd()) as directory:
        export = pathlib.Path(directory) / "metrics.json"
        export.touch()
        container = docker("create", "--user", f"{os.getuid()}:{os.getgid()}", "-p", "127.0.0.1::4318", "-e", "FIXTURE=" + CONFIG,
                           IMAGE, "--config=env:FIXTURE")
        try:
            docker("cp", "-a", directory, container + ":/tmp")
            docker("start", container)
            run(container, export)
        except Exception:
            subprocess.run(["docker","logs","--tail","6",container])
            raise
        finally:
            docker("rm", "-fv", container)
