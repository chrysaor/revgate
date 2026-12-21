import datetime
import http.server
import threading
import json
import pathlib
import struct
import subprocess
import tempfile
import time
import urllib.request
import uuid

IMAGES = {
    "prom": "prom/prometheus:v3.5.0@sha256:63805ebb8d2b3920190daf1cb14a60871b16fd38bed42b857a3182bc621f4996",
    "thanos": "quay.io/thanos/thanos:v0.39.2@sha256:1d022ef4b8eff056a0e3b7822f953d931c5704d068413f2d7ce5266aa96c9e80",
    "vmselect": "victoriametrics/vmselect:v1.122.0-cluster@sha256:5371d004145d34742c453cf02950150b9f0d76e5f8cd3996393bb5a476577cf4",
    "vminsert": "victoriametrics/vminsert:v1.122.0-cluster@sha256:4d75e05e45c3181a60549fe9831634b76c697e3fc6180c6bdd7db72fb9021cd2",
    "vmstorage": "victoriametrics/vmstorage:v1.122.0-cluster@sha256:5091e349578bfba4dbd7520cd311b829d29e5d03c2aa7150b0f998d04138f3d3",
    "mimir": "grafana/mimir:2.17.0@sha256:614146229384e3dd3367d98cbd9ddc195dffe13fdfb88d77520148f09735fa8f",
}
NET = "rg-" + uuid.uuid4().hex[:12]
CONTAINERS = []
END = int(time.time() // 60) * 60 - 120


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=90).strip()


def start(service, image, port, *args, config=None):
    name = NET + "-" + service
    command = ["create", "--network", NET, "--network-alias", service,
               "--name", name, "--publish", f"127.0.0.1::{port}", IMAGES[image], *args]
    cid = docker(*command)
    CONTAINERS.append(cid)
    if config:
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "prom.yml"
            path.write_text(config)
            path.chmod(0o644)
            docker("cp", str(path), cid + ":/etc/prometheus/prometheus.yml")
    docker("start", cid)
    return "http://" + docker("port", cid, str(port) + "/tcp")


def varint(n):
    return bytes([n]) if n < 128 else bytes([128 | n & 127]) + varint(n >> 7)


def field(tag, data):
    return bytes([tag]) + varint(len(data)) + data


def write(url, count, tenant=None, shift=0):
    body = b""
    for rev, pod in [("blue", "a"), ("green", "b")]:
        for status in ["other", "5xx"]:
            labels = dict(__name__="http_requests_total", namespace="demo", deployment="app",
                          revision=rev, pod_uid=pod, method="GET", route="/pay", status=status)
            series = b"".join(field(10, field(10, k.encode()) + field(18, v.encode()))
                              for k, v in sorted(labels.items()))
            for i in range(4):
                value = i * count if status == "other" else 0
                ms = (END - 180 + 60 * i + shift) * 1000
                series += field(18, b"\x09" + struct.pack("<d", value) + b"\x10" + varint(ms))
            body += field(10, series)
    compressed = varint(len(body)) + bytes([244]) + struct.pack("<H", len(body)-1) + body
    headers = {"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy",
               "X-Prometheus-Remote-Write-Version": "0.1.0"}
    if tenant:
        headers["X-Scope-OrgID"] = tenant
    with urllib.request.urlopen(urllib.request.Request(url, compressed, headers), timeout=5) as resp:
        assert 200 <= resp.status < 300


def wait(url):
    for _ in range(150):
        try:
            with urllib.request.urlopen(url, timeout=2):
                return
        except OSError:
            time.sleep(1)
    raise RuntimeError(url)


def compare(url, profile="prometheus", tenant=None):
    until = datetime.datetime.fromtimestamp(END, datetime.timezone.utc).isoformat()
    args = ["target/debug/revgate", "compare", "--namespace", "demo", "--deployment", "app",
            "--route", "GET /pay", "--baseline", "blue", "--candidate", "green",
            "--expected-per-revision", "300", "--timeout", "4s", "--live", "3m", "--until", until,
            "--baseline-pods", "a", "--candidate-pods", "b", "--prometheus-url", url]
    env = {"REVGATE_PROMETHEUS_PROFILE": profile, "REVGATE_PROMETHEUS_TOKEN": "fixture"}
    if tenant:
        env["REVGATE_METRICS_TENANT"] = tenant
    start_time = time.monotonic()
    proc = subprocess.run(args, env=env, capture_output=True, timeout=20, text=True)
    report = json.loads(proc.stdout)
    assert proc.returncode == {"pass": 0, "regression": 1, "inconclusive": 3, "query_failed": 4}[report["status"]]
    print(profile, proc.returncode, report["status"], round((time.monotonic()-start_time)*1000, 2), "ms", flush=True)
    return report


def verify_mimir(url, golden):
    class Proxy(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.headers.get("Authorization") != "Bearer fixture":
                self.send_error(401)
                return
            req = urllib.request.Request(url + self.path, headers={"X-Scope-OrgID": "alpha"})
            with urllib.request.urlopen(req, timeout=5) as response:
                body = response.read()
            self.send_response(200)
            self.send_header("X-Scope-OrgID", "alpha")
            self.end_headers()
            self.wfile.write(body)

    with http.server.HTTPServer(("127.0.0.1", 0), Proxy) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        origin = f"http://127.0.0.1:{server.server_port}"
        try:
            assert compare(origin, "mimir", "alpha") == golden
            assert compare(origin, "mimir", "beta")["status"] == "query_failed"
        finally:
            server.shutdown()
            worker.join()


def run():
    prom = []
    for i in range(2):
        config = f"global:\n  external_labels:\n    replica: p{i}\nscrape_configs: []\n"
        url = start(f"p{i}", "prom", 9090, "--config.file=/etc/prometheus/prometheus.yml",
                    "--storage.tsdb.path=/prometheus", "--web.enable-remote-write-receiver", config=config)
        wait(url + "/-/ready")
        write(url + "/api/v1/write", 100)
        prom.append(url)
        start(f"s{i}", "thanos", 10901, "sidecar", f"--prometheus.url=http://p{i}:9090")
    thanos = start("query", "thanos", 10902, "query", "--endpoint=s0:10901", "--endpoint=s1:10901",
                   "--query.replica-label=replica")
    start("storage", "vmstorage", 8482)
    insert = start("insert", "vminsert", 8480, "-storageNode=storage:8400")
    select = start("select", "vmselect", 8481, "-storageNode=storage:8401")
    mimir = start("mimir", "mimir", 9009, "-target=all", "-server.http-listen-port=9009",
                  "-ingester.ring.replication-factor=1", "-blocks-storage.backend=filesystem",
                  "-blocks-storage.filesystem.dir=/tmp/blocks", "-auth.multitenancy-enabled=true")
    wait(insert + "/health")
    write(insert + "/insert/17/prometheus/api/v1/write", 100)
    write(insert + "/insert/19/prometheus/api/v1/write", 100, shift=-1)
    wait(mimir + "/ready")
    write(mimir + "/api/v1/push", 100, "alpha")
    write(mimir + "/api/v1/push", 200, "beta")
    time.sleep(5)
    golden = compare(prom[0])
    assert golden["status"] == "pass" and golden["candidate"]["observed"] == 300
    raw = thanos + f"/api/v1/query?query=http_requests_total%5B181s%5D&time={END}&dedup=false"
    with urllib.request.urlopen(raw, timeout=5) as response:
        series = json.load(response)["data"]["result"]
        assert len(series) == 8
        assert {row["metric"]["replica"] for row in series} == {"p0", "p1"}
    assert compare(thanos, "thanos") == golden
    assert compare(select, "victoriametrics", "17") == golden
    assert compare(select, "victoriametrics", "18")["status"] != "pass"
    assert compare(mimir, "mimir", "alpha")["status"] == "query_failed"
    assert compare(select, "victoriametrics", "19")["status"] != "pass"
    verify_mimir(mimir, golden)
    docker("stop", "-t", "1", NET+"-s0", NET+"-s1")
    assert compare(thanos, "thanos")["status"] != "pass"
    docker("stop", "-t", "1", NET+"-storage")
    assert compare(select, "victoriametrics", "17")["status"] != "pass"


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Enable assertions before running these checks")
    docker("network", "create", NET)
    try:
        run()
    except Exception:
        for cid in CONTAINERS:
            subprocess.run(["docker", "logs", "--tail", "4", cid])
        raise
    finally:
        if CONTAINERS:
            docker("rm", "-fv", *CONTAINERS)
        docker("network", "rm", NET)
