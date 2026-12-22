import json
import pathlib
import subprocess
import time
import uuid

PYTHON = "python:3.13-alpine@sha256:2dafa4c95926379dcc636436837cce19e084c7c42cf65f141e011529febca06e"
NGINX = "nginx:1.31.10-alpine-slim@sha256:c293b28729906d97fa5302fce3bd79bd27a3ea9a5d9604e21c6ff0ebf14549fc"
POLICY = "a" * 64


def k(*args, data=None):
    return subprocess.check_output(
        ["kubectl", "--context", "kind-rg133-local", *args],
        input=data,
        text=True,
        timeout=30,
    ).strip()


def apply(kind, name, spec, version="v1"):
    doc = dict(apiVersion=version, kind=kind, metadata={"name": name}, spec=spec)
    k("apply", "-f", "-", data=json.dumps(doc))


def read(kind, name):
    return json.loads(k("get", kind, name, "-o", "json"))


def until(check, seconds=150):
    start = time.monotonic()
    while time.monotonic() - start < seconds:
        if value := check():
            return value
        time.sleep(2)
    raise TimeoutError(str(check))


def service(name, selector, port=80):
    apply(
        "Service",
        name,
        {"selector": {"app": selector}, "ports": [dict(port=port, name="http")]},
    )


FIXTURE = """
import pathlib, runpy, time
m = runpy.run_path('/code/server.py')
base = m['Handler']
class Probe(base):
    def result(self):
        lag = pathlib.Path('/result/lag')
        if self.path == '/argo' and lag.exists():
            if lag.read_text() == 'once':
                lag.unlink()
            time.sleep(3)
            return 503, 'hold'
        return super().result()
    def do_POST(self):
        if self.path == '/flagger':
            import io, json
            body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
            self.rfile = io.BytesIO(body)
            pathlib.Path('/result/probe').write_bytes(body)
        super().do_POST()
m['http'].server.HTTPServer(('0.0.0.0',8080),Probe).serve_forever()
"""


def reader():
    sources = {
        "code": {"configMap": {"name": "result-code"}},
        "auth": {"secret": {"secretName": "result-reader"}},
        "result": {"emptyDir": {}},
        "receipts": {"emptyDir": {}},
    }
    container = dict(
        name="reader",
        image=PYTHON,
        command=["python", "-I", "-B", "-c", FIXTURE],
        volumeMounts=[dict(name=n, mountPath="/" + n) for n in sources],
    )
    spec = dict(
        automountServiceAccountToken=False,
        containers=[container],
        volumes=[dict(name=n, **s) for n, s in sources.items()],
    )
    apply(
        "Deployment",
        "result",
        dict(
            replicas=1,
            selector={"matchLabels": {"app": "result"}},
            template={"metadata": {"labels": {"app": "result"}}, "spec": spec},
        ),
        "apps/v1",
    )
    service("result", "result", 8080)
    k("rollout", "status", "deploy/result", "--timeout=120s")


def publish(claim):
    code = "import os,sys;open('/result/new','w').write(sys.stdin.read());os.replace('/result/new','/result/claim.json')"
    k("exec", "-i", "deploy/result", "--", "python", "-c", code, data=json.dumps(claim))


def version(service):
    code = f"import urllib.request;print(urllib.request.urlopen('http://{service}/',timeout=3).read().decode())"
    return k("exec", "deploy/result", "--", "python", "-c", code)


def wait_for_service(name, expected):
    def ready():
        try:
            return version(name) == expected
        except subprocess.CalledProcessError:
            return False

    until(ready, 30)


def template(name, revision):
    shell = (
        "echo "
        + revision
        + " > /usr/share/nginx/html/index.html; exec nginx -g 'daemon off;'"
    )
    app = dict(
        name="http",
        image=NGINX,
        command=["sh", "-c", shell],
        ports=[{"containerPort": 80}],
    )
    return dict(metadata=dict(labels=dict(app=name)), spec=dict(containers=[app]))


def argo(name, mode, status):
    attempt = uuid.uuid4().hex
    service(name, name)
    service(name + "-new", name)
    args = [
        dict(name=n, value=v)
        for n, v in [
            ("attempt", attempt),
            ("namespace", "default"),
            ("workload", name),
            ("policy", POLICY),
        ]
    ]
    for key, ref in [("baseline", "Stable"), ("candidate", "Latest")]:
        args.append(dict(name=key, valueFrom={"podTemplateHashValue": ref}))
    analysis = {"templates": [{"templateName": "revgate-result"}], "args": args}
    if mode == "blueGreen":
        strategy = dict(
            activeService=name,
            previewService=name + "-new",
            prePromotionAnalysis=analysis,
            scaleDownDelaySeconds=5,
        )
    else:
        strategy = dict(
            stableService=name,
            canaryService=name + "-new",
            steps=[{"setWeight": 50}, {"analysis": analysis}],
        )

    def rollout(rev):
        spec = dict(
            replicas=2,
            selector={"matchLabels": {"app": name}},
            template=template(name, rev),
            strategy={mode: strategy},
        )
        apply("Rollout", name, spec, "argoproj.io/v1alpha1")

    rollout("blue")
    state = lambda: read("rollout", name).get("status", {})
    until(lambda: state().get("phase") == "Healthy")
    baseline = state()["stableRS"]
    wait_for_service(name, "blue")
    if status in ("timeout", "retry"):
        k(
            "exec",
            "deploy/result",
            "--",
            "python",
            "-c",
            "open('/result/lag','w').write('"
            + ("once" if status == "retry" else "always")
            + "')",
        )
    rollout("green")

    def changed():
        current = state().get("currentPodHash")
        return current if current and current != baseline else None

    candidate = until(changed)
    meta = dict(attempt=attempt, baseline=baseline, candidate=candidate, policy=POLICY)
    claim = dict(
        name=name,
        namespace="default",
        controller="argo",
        metadata=meta,
        checksum=candidate,
        status="pass" if status in ("retry", "timeout") else status,
        expires=int(time.time()) + 180,
    )
    publish(claim)

    def outcome():
        runs = json.loads(k("get", "analysisruns", "-o", "json"))["items"]
        for run in runs:
            if run["metadata"]["name"].startswith(name + "-"):
                phase = run.get("status", {}).get("phase")
                if phase in ("Successful", "Inconclusive", "Failed", "Error"):
                    if status in ("retry", "timeout"):
                        measurements = run["status"]["metricResults"][0]["measurements"]
                        assert [v["phase"] for v in measurements] == ["Error", phase]
                    return phase

    phase = until(outcome)
    if status in ("retry", "timeout"):
        k(
            "exec",
            "deploy/result",
            "--",
            "python",
            "-c",
            "import pathlib;pathlib.Path('/result/lag').unlink(missing_ok=True)",
        )
    expected = {
        "pass": "Successful",
        "retry": "Successful",
        "timeout": "Error",
        "regression": "Failed",
    }.get(status, "Inconclusive")
    print(name, status, phase, flush=True)
    assert phase == expected
    if status in ("pass", "retry"):
        until(lambda: state().get("stableRS") == candidate)
    elif status in ("regression", "timeout"):
        until(lambda: state().get("abort"))
    else:
        until(lambda: state().get("phase") == "Paused")
    time.sleep(2)
    actual = version(name)
    print(name, actual, state()["stableRS"], flush=True)
    assert actual == ("green" if status in ("pass", "retry") else "blue")
    assert state()["stableRS"] == (
        candidate if status in ("pass", "retry") else baseline
    )


def flagger():
    name = "checkout"
    apply(
        "Deployment",
        name,
        dict(
            replicas=1,
            selector={"matchLabels": {"app": name}},
            template=template(name, "blue"),
        ),
        "apps/v1",
    )
    k("apply", "-f", "examples/rollout/results/flagger.yaml")
    state = lambda: read("canary", name).get("status", {})
    until(lambda: state().get("phase") == "Initialized")
    wait_for_service(name, "blue")
    k(
        "patch",
        "deploy",
        name,
        "--type",
        "merge",
        "-p",
        json.dumps({"spec": {"template": template(name, "green")}}),
    )
    until(lambda: state().get("phase") == "WaitingPromotion")
    verify_confirmation()


def verify_confirmation():
    state = lambda: read("canary", "checkout")["status"]
    baseline = state()["lastPromotedSpec"]
    candidate = state()["lastAppliedSpec"]
    assert candidate != baseline
    probe = json.loads(k("exec", "deploy/result", "--", "cat", "/result/probe"))
    meta = dict(attempt="smoke-1", baseline="blue", candidate="green", policy=POLICY)
    assert probe["metadata"] == meta and probe["checksum"]

    def stamp():
        return k(
            "exec",
            "deploy/result",
            "--",
            "python",
            "-c",
            "import os;print(os.stat('/result/probe').st_mtime_ns)",
        )

    for status in ("regression", "inconclusive", "query_failed", "pass"):
        publish(
            dict(
                name="checkout",
                namespace="default",
                controller="flagger",
                metadata=meta,
                checksum=probe["checksum"],
                status=status,
                expires=int(time.time()) + 180,
            )
        )
        if status == "pass":
            until(lambda: state()["phase"] == "Succeeded")
            assert state()["lastPromotedSpec"] == candidate
            wait_for_service("checkout", "green")
        else:
            before = stamp()
            until(lambda: stamp() != before)
            time.sleep(3)
            assert state()["phase"] == "WaitingPromotion"
            assert state()["lastPromotedSpec"] == baseline
            assert version("checkout") == "blue"
        print("Flagger", status, state()["phase"], version("checkout"), flush=True)


if __name__ == "__main__":
    if not __debug__ or k("config", "current-context") != "kind-rg133-local":
        raise RuntimeError(
            "Use a disposable rg133-local kind cluster with assertions enabled"
        )
    reader()
    flagger()
    for mode in ("canary", "blueGreen"):
        for status in ("pass", "regression", "inconclusive", "query_failed"):
            argo(mode.lower() + "-" + uuid.uuid4().hex[:6], mode, status)
    for status in ("retry", "timeout"):
        argo("try-" + status, "canary", status)
