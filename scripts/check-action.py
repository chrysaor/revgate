import hashlib
import http.server
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INSTALL = os.path.join(ROOT, "action", "install.sh")
COMPARE = os.path.join(ROOT, "action", "compare.py")
ACTION = os.path.join(ROOT, "action.yml")
BASELINE = "64b8d95f77"
CANDIDATE = "75bc9649b6"
CHECKOUT = "GET /checkout"
CART = "POST /cart"
TARGETS = {
    ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
    ("Linux", "aarch64"): "aarch64-unknown-linux-gnu",
    ("Darwin", "arm64"): "aarch64-apple-darwin",
}
HOSTILE = (
    "HOSTILE\n::set-output name=delta-pp::66.6\r::error::injected\n"
    "##[set-output name=delta-pp;]66.6 ::add-mask::pass  ::warning::split"
)
revgate = None


def row(revision, index, status, route=CHECKOUT):
    prefix = "b" if revision == BASELINE else "c"
    return {
        "trace_id": f"{prefix}{index:031x}",
        "span_id": f"{index:016x}",
        "route": route,
        "revision": revision,
        "http_status": float(status),
    }


def rows(revision, count, failing=0, route=CHECKOUT):
    first = 0 if route == CHECKOUT else 1000
    return [row(revision, first + i, 500 if i < failing else 200, route) for i in range(count)]


CONTROL = "::set-output name=control::honored\n"


class Store:
    def __init__(self, status, body, port=0):
        answer = body.encode()

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                control = CONTROL.encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(control)))
                self.end_headers()
                self.wfile.write(control)

            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(answer)))
                self.end_headers()
                self.wfile.write(answer)

            def log_message(self, *args):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    @classmethod
    def serving(cls, spans):
        return cls(200, json.dumps(spans))

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class Step:
    def __init__(self, process, output_file):
        self.code = process.returncode
        self.log = process.stdout
        self.stderr = process.stderr
        self.outputs = {}
        with open(output_file, encoding="utf-8") as lines:
            for line in lines.read().splitlines():
                key, separator, value = line.partition("=")
                assert separator and "<<" not in key, f"not a key=value line: {line!r}"
                assert key not in self.outputs, f"{key} written twice"
                self.outputs[key] = value

    def commands(self):
        token = None
        processed = []
        for line in re.split(r"\r\n|\r|\n", self.log + self.stderr):
            text = line.lstrip()
            if token is not None:
                if text == f"::{token}::":
                    token = None
                continue
            if text.startswith("::") or "##[" in line:
                processed.append(text)
            if text.startswith("::stop-commands::"):
                token = text[len("::stop-commands::") :]
        return processed, token


def workspace(test):
    directory = tempfile.mkdtemp(prefix="revgate-action-")
    test.addCleanup(shutil.rmtree, directory, True)
    output = os.path.join(directory, "github-output")
    open(output, "w").close()
    temp = os.path.join(directory, "runner-temp")
    os.mkdir(temp)
    return directory, output, temp


INPUTS = {
    "REVGATE_ACTION_NAMESPACE": "demo",
    "REVGATE_ACTION_DEPLOYMENT": "checkout",
    "REVGATE_ACTION_RUN_ID": "smoke-42",
    "REVGATE_ACTION_ROUTES": CHECKOUT + "\n",
    "REVGATE_ACTION_BASELINE": BASELINE,
    "REVGATE_ACTION_CANDIDATE": CANDIDATE,
    "REVGATE_ACTION_EXPECTED_PER_REVISION": "100",
    "REVGATE_ACTION_MAX_DELTA_PP": "5",
    "REVGATE_ACTION_TIMEOUT": "10s",
}


class Policy(unittest.TestCase):
    def test_policy_success_requires_pass_on_all_required_checks(self):
        directory, _, _ = workspace(self)
        binary = os.path.join(directory, "fixture")
        with open(binary, "w") as script:
            script.write("#!/bin/sh\ncat >/dev/null\nprintf '%s' \"$BODY\"\n")
        os.chmod(binary, 0o700)
        rules = {"floor": 100, "max_age_s": 60, "http_5xx": {"required": "5"}, "p95": "disabled", "p99": {"advisory": {"max_ns": 10}}}
        policy = {"v": 1, "run": "smoke-42", "baseline": BASELINE, "candidate": CANDIDATE,
                  "rules": rules, "routes": [{"route": CHECKOUT, "expected": 100}]}
        row = {"route": CHECKOUT, "http_5xx": "pass", "p99": "inconclusive"}
        report = {"status": "pass", "fingerprint": "a" * 64, "routes": [row]}
        for change, expected in [({}, 0), ({"status": "valid"}, 3), ({"routes": []}, 3),
                                 ({"routes": [dict(row, http_5xx="regression")]}, 3),
                                 ({"routes": [dict(row, route=CART)]}, 3),
                                 ({"fingerprint": None}, 3)]:
            with self.subTest(change=change):
                result = subprocess.run(["sh", os.path.join(ROOT, "action/policy/run.sh")],
                                        env=dict(PATH=os.environ["PATH"], BINARY=binary,
                                                 POLICY=json.dumps(policy), EVIDENCE="{}",
                                                 BODY=json.dumps(dict(report, **change))),
                                        capture_output=True, timeout=10)
                self.assertEqual(result.returncode, expected)


class Compare(unittest.TestCase):
    def run_step(self, store, extra_env=None, **inputs):
        directory, output, temp = workspace(self)
        self.addCleanup(store.close)
        env = {
            "PATH": os.environ["PATH"],
            "GITHUB_OUTPUT": output,
            "RUNNER_TEMP": temp,
            "REVGATE_IMBH_URL": store.url,
            "REVGATE_ACTION_BINARY": revgate,
        }
        env.update(INPUTS)
        env.update({f"REVGATE_ACTION_{k.upper()}": v for k, v in inputs.items()})
        env.update(extra_env or {})
        process = subprocess.run(
            [sys.executable, "-I", COMPARE],
            env=env,
            cwd=directory,
            capture_output=True,
            text=True,
            timeout=60,
        )
        return Step(process, output)

    def assert_only_own_commands(self, step, error):
        processed, open_token = step.commands()
        self.assertIsNone(open_token, step.log)
        self.assertEqual(len(processed), 2 if error else 1, processed)
        stop = processed[0]
        self.assertTrue(stop.startswith("::stop-commands::"), processed)
        token = stop[len("::stop-commands::") :]
        self.assertRegex(token, r"^[0-9a-f]{32}$")
        self.assertEqual(step.log.count(token), 2, step.log)
        if error:
            self.assertTrue(processed[1].startswith("::error title=revgate::"), processed)
            self.assertIn(error, processed[1])

    def report(self, step):
        with open(step.outputs["report"], encoding="utf-8") as report:
            return json.load(report)

    def replay(self, raw, code=0, **inputs):
        directory, output, temp = workspace(self)
        binary = os.path.join(directory, "fixture")
        with open(binary, "w") as script:
            script.write("#!/bin/sh\nprintf '%s' \"$BODY\"\nexit \"$CODE\"\n")
        os.chmod(binary, 0o700)
        env = dict(INPUTS, PATH=os.environ["PATH"], GITHUB_OUTPUT=output, RUNNER_TEMP=temp,
                   REVGATE_ACTION_BINARY=binary, BODY=raw, CODE=str(code))
        env.update({f"REVGATE_ACTION_{key.upper()}": value for key, value in inputs.items()})
        return Step(subprocess.run([sys.executable, "-I", COMPARE], env=env,
                                   capture_output=True, text=True, timeout=10), output)

    def test_only_a_matching_complete_v1_pass_can_succeed(self):
        valid = self.report(self.run_step(Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 100))))
        self.assertEqual(self.replay(json.dumps(valid)).code, 0)
        for raw in ["", "null", "{}", "invalid", '{"status":"regression",' + json.dumps(valid)[1:]]:
            with self.subTest(raw=raw):
                self.assert_blocked(self.replay(raw))
        for change in [{"schema_version": 2}, {"schema_version": True}, {"status": "valid"},
                       {"status": "inconclusive"}, {"expected_per_revision": 99},
                       {"delta_pp": None}, {"metrics_settled": False}, {"candidate": None},
                       {"interval_pp": {}}, {"max_delta_pp": 10}, {"delta_pp": 10},
                       {"policy": {"probes_complete": False}},
                       {"candidate": dict(valid["candidate"], observed=99)},
                       {"baseline": dict(valid["baseline"], revision=CANDIDATE)}]:
            with self.subTest(change=change):
                self.assert_blocked(self.replay(json.dumps(dict(valid, **change))))
        self.assert_blocked(self.replay(json.dumps(valid), 1), 1)
        self.assert_blocked(self.replay(json.dumps(valid), strict="true"))
        self.assert_blocked(self.replay(json.dumps(valid), max_5xx_pct="1"))

    def test_a_pass_with_explicit_ceiling_and_confidence(self):
        step = self.run_step(Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 100)),
                             strict="true", max_delta_pp="50", max_5xx_pct="50", ceiling_scope="both")
        self.assertEqual(step.code, 0, step.log)
        self.assertEqual(self.report(step)["policy"]["confidence"]["reason"], "supported")

    def assert_blocked(self, step, expected=3):
        self.assertEqual(step.code, expected, step.log)
        self.assertEqual(step.outputs["exit-code"], str(expected))
        self.assertNotEqual(step.outputs.get("status"), "pass")
        self.assertNotIn("delta-pp", step.outputs)
        self.assertTrue(os.path.isfile(step.outputs["report"]))

    def test_a_pass_requires_every_requested_route(self):
        spans = rows(BASELINE, 100) + rows(CANDIDATE, 100)
        spans += rows(BASELINE, 100, route=CART) + rows(CANDIDATE, 100, route=CART)
        routes = CHECKOUT + "\n" + CART
        step = self.run_step(Store.serving(spans), routes=routes)
        self.assertEqual(step.code, 0, step.log)
        valid = self.report(step)
        first, second = valid["routes"]
        for bad in [[], [first], [first, first], [first, None], [first, dict(second, status="regression")]]:
            with self.subTest(bad=bad):
                self.assert_blocked(self.replay(json.dumps(dict(valid, routes=bad)), routes=routes))

    def test_a_pass_sets_every_output_and_exits_0(self):
        step = self.run_step(Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 100)))

        self.assertEqual(step.code, 0, step.log)
        self.assertEqual(step.stderr, "")
        self.assertEqual(
            {k: v for k, v in step.outputs.items() if k != "report"},
            {"status": "pass", "exit-code": "0", "delta-pp": "0.0"},
        )
        self.assertEqual(self.report(step)["status"], "pass")
        self.assert_only_own_commands(step, None)

    def test_a_regression_fails_the_step_with_exit_1_and_still_sets_the_outputs(self):
        step = self.run_step(Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 100, failing=10)))

        self.assertEqual(step.code, 1, step.log)
        self.assertEqual(step.outputs["status"], "regression")
        self.assertEqual(step.outputs["exit-code"], "1")
        self.assertEqual(step.outputs["delta-pp"], "10.0")
        self.assertEqual(self.report(step)["delta_pp"], 10.0)
        self.assert_only_own_commands(step, "regression")

    def test_ceiling_scope_holds_an_unhealthy_baseline(self):
        data = rows(BASELINE, 100, failing=2) + rows(CANDIDATE, 100)
        step = self.run_step(Store.serving(data), max_5xx_pct="1", ceiling_scope="both")
        self.assertEqual(step.code, 3, step.log)
        self.assertEqual(step.outputs["status"], "inconclusive")
        self.assertEqual(self.report(step)["policy"]["baseline"], "unhealthy_baseline")

    def test_strict_holds_a_small_sample(self):
        data = rows(BASELINE, 100) + rows(CANDIDATE, 100)
        step = self.run_step(Store.serving(data), strict="true")
        self.assertEqual(step.code, 3, step.log)
        self.assertEqual(step.outputs["status"], "inconclusive")
        self.assertEqual(self.report(step)["policy"]["confidence"]["reason"], "unresolved")

    def test_an_inconclusive_run_exits_3_without_a_delta(self):
        step = self.run_step(
            Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 80)), timeout="2s"
        )

        self.assertEqual(step.code, 3, step.log)
        self.assertEqual(step.outputs["status"], "inconclusive")
        self.assertEqual(step.outputs["exit-code"], "3")
        self.assertNotIn("delta-pp", step.outputs)
        self.assert_only_own_commands(step, "inconclusive")

    def test_a_hostile_store_answer_reaches_the_log_only_inside_the_stopped_commands(self):
        step = self.run_step(Store(500, HOSTILE))

        self.assertEqual(step.code, 4, step.log)
        self.assertEqual(sorted(step.outputs), ["exit-code", "report", "status"])
        self.assertEqual(step.outputs["status"], "query_failed")
        self.assertIn("HOSTILE", self.report(step)["error"])
        self.assertIn("::set-output name=delta-pp::66.6", step.log)
        self.assertIn("##[set-output name=delta-pp;]66.6", step.log)
        self.assert_only_own_commands(step, "query_failed")

    def test_several_routes_report_the_largest_delta_of_the_routes(self):
        spans = rows(BASELINE, 100) + rows(CANDIDATE, 100)
        spans += rows(BASELINE, 100, route=CART) + rows(CANDIDATE, 100, failing=10, route=CART)
        step = self.run_step(Store.serving(spans), routes=f"{CHECKOUT}\n{CART}\n")

        self.assertEqual(step.code, 1, step.log)
        self.assertEqual(step.outputs["status"], "regression")
        self.assertEqual(step.outputs["delta-pp"], "10.0")
        self.assertEqual([r["route"] for r in self.report(step)["routes"]], [CHECKOUT, CART])

    def test_the_largest_delta_of_several_routes_skips_an_inconclusive_route(self):
        spans = rows(BASELINE, 100) + rows(CANDIDATE, 100, failing=3)
        spans += rows(BASELINE, 100, route=CART) + rows(CANDIDATE, 80, route=CART)
        step = self.run_step(Store.serving(spans), routes=f"{CHECKOUT}\n\n{CART}", timeout="2s")

        self.assertEqual(step.code, 3, step.log)
        self.assertEqual(step.outputs["status"], "inconclusive")
        self.assertEqual(step.outputs["delta-pp"], "3.0")

    def test_a_hostile_route_name_reaches_the_log_only_inside_the_stopped_commands(self):
        hostile = "GET /x ##[set-output name=delta-pp;]66.6 ::error::injected"
        spans = rows(BASELINE, 100) + rows(CANDIDATE, 100)
        step = self.run_step(Store.serving(spans), routes=f"{CHECKOUT}\n{hostile}", timeout="2s")

        self.assertEqual(step.code, 3, step.log)
        self.assertEqual(step.outputs["delta-pp"], "0.0")
        self.assertIn(hostile, step.log)
        self.assert_only_own_commands(step, "inconclusive")

    def test_an_argument_error_exits_2_with_the_exit_code_and_no_status(self):
        step = self.run_step(Store.serving([]), namespace="")

        self.assertEqual(step.code, 2, step.log)
        self.assertEqual(sorted(step.outputs), ["exit-code", "report"])
        self.assertEqual(step.outputs["exit-code"], "2")
        self.assertIn("--namespace", step.log)
        self.assert_only_own_commands(step, "exited 2")

    def test_empty_optional_inputs_leave_the_defaults_of_compare(self):
        step = self.run_step(
            Store.serving(rows(BASELINE, 100) + rows(CANDIDATE, 100)), max_delta_pp="", timeout=""
        )

        self.assertEqual(step.code, 0, step.log)
        self.assertEqual(self.report(step)["max_delta_pp"], 5.0)

    def test_the_clickhouse_password_never_reaches_the_log_the_outputs_or_the_report(self):
        password = "s3cret-password-7b1e"
        step = self.run_step(
            Store.serving([]),
            extra_env={
                "REVGATE_STORE": "clickhouse",
                "REVGATE_CLICKHOUSE_URL": "http://127.0.0.1:9",
                "REVGATE_CLICKHOUSE_PASSWORD": password,
            },
        )

        self.assertEqual(step.code, 4, step.log)
        self.assertNotIn(password, step.log + step.stderr)
        self.assertNotIn(password, json.dumps(step.outputs))
        with open(step.outputs["report"], encoding="utf-8") as report:
            self.assertNotIn(password, report.read())


def archive(directory, version, target, printed):
    name = f"revgate-{version}-{target}"
    script = f"#!/bin/sh\necho 'revgate {printed}'\n".encode()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
        member = tarfile.TarInfo(f"{name}/revgate")
        member.size = len(script)
        member.mode = 0o755
        tar.addfile(member, io.BytesIO(script))
    path = os.path.join(directory, f"v{version}", f"{name}.tar.gz")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as file:
        file.write(buffer.getvalue())
    return hashlib.sha256(buffer.getvalue()).hexdigest()


def default_version():
    with open(ACTION, encoding="utf-8") as action:
        text = action.read()
    match = re.search(r"\n  version:\n(?:    .*\n)*?    default: \"?([0-9.]+)\"?\n", text)
    assert match, "action.yml has no default version"
    return match.group(1)


class Install(unittest.TestCase):
    def test_default_supports_policy_flags_and_keeps_older_pins(self):
        self.assertGreaterEqual(tuple(map(int, default_version().split("."))), (0, 11, 2))
        with open(INSTALL, encoding="utf-8") as installer:
            pins = installer.read()
        for target in TARGETS.values():
            for version in ("0.6.0", "0.7.0", "0.8.0", "0.9.0", "0.11.0", "0.11.1", "0.11.2"):
                prefix = re.escape(f'"{version} {target}") pinned=')
                self.assertEqual(len(re.findall(prefix + r"[0-9a-f]{64} ;;", pins)), 1)

    def run_install(
        self, version, sha256="", binary="", platform=("Darwin", "arm64"), releases=None, prepare=None
    ):
        directory, output, temp = workspace(self)
        if prepare:
            prepare(directory)
        fake = os.path.join(directory, "fake-bin")
        os.mkdir(fake)
        uname = os.path.join(fake, "uname")
        with open(uname, "w", encoding="utf-8") as script:
            script.write(
                f"#!/bin/sh\ncase \"$1\" in\n-s) echo '{platform[0]}' ;;\n-m) echo '{platform[1]}' ;;\nesac\n"
            )
        os.chmod(uname, 0o755)
        process = subprocess.run(
            ["sh", INSTALL, f"file://{releases or directory}", version, sha256, binary],
            env={"PATH": f"{fake}:{os.environ['PATH']}", "GITHUB_OUTPUT": output, "RUNNER_TEMP": temp},
            cwd=directory,
            capture_output=True,
            text=True,
            timeout=60,
        )
        step = Step(process, output)
        step.directory = directory
        step.temp = temp
        return step

    def releases(self):
        directory = tempfile.mkdtemp(prefix="revgate-releases-")
        self.addCleanup(shutil.rmtree, directory, True)
        return directory

    def assert_no_binary(self, step):
        self.assertNotEqual(step.code, 0, step.log)
        self.assertNotIn("binary", step.outputs)
        left = [os.path.join(d, f) for d, _, files in os.walk(step.temp) for f in files]
        self.assertEqual(left, [])

    def test_a_version_with_its_sha256_installs_a_binary_that_runs(self):
        releases = self.releases()
        sha256 = archive(releases, "9.9.9", TARGETS[("Darwin", "arm64")], "9.9.9")

        step = self.run_install("9.9.9", sha256, releases=releases)

        self.assertEqual(step.code, 0, step.log + step.stderr)
        binary = step.outputs["binary"]
        self.assertTrue(os.path.isabs(binary), binary)
        version = subprocess.run([binary, "--version"], capture_output=True, text=True)
        self.assertEqual(version.stdout, "revgate 9.9.9\n")

    def test_each_supported_runner_gets_the_archive_of_its_target(self):
        for platform, target in TARGETS.items():
            with self.subTest(platform=platform):
                releases = self.releases()
                sha256 = archive(releases, "9.9.9", target, "9.9.9")

                step = self.run_install("9.9.9", sha256, platform=platform, releases=releases)

                self.assertEqual(step.code, 0, step.log + step.stderr)
                self.assertIn(target, step.outputs["binary"])

    def test_an_archive_with_another_sha256_is_refused_and_nothing_is_left(self):
        releases = self.releases()
        archive(releases, "9.9.9", TARGETS[("Darwin", "arm64")], "9.9.9")

        step = self.run_install("9.9.9", "0" * 64, releases=releases)

        self.assert_no_binary(step)

    def test_a_pinned_version_is_checked_against_the_pinned_sha256(self):
        version = default_version()
        releases = self.releases()
        sha256 = archive(releases, version, TARGETS[("Linux", "x86_64")], version)

        step = self.run_install(version, platform=("Linux", "x86_64"), releases=releases)

        self.assert_no_binary(step)
        self.assertIn(sha256, step.log + step.stderr)

    def test_every_target_of_the_default_version_has_a_pinned_sha256_that_the_input_cannot_replace(self):
        version = default_version()
        for platform, target in TARGETS.items():
            with self.subTest(platform=platform):
                releases = self.releases()
                sha256 = archive(releases, version, target, version)

                step = self.run_install(version, sha256, platform=platform, releases=releases)

                self.assert_no_binary(step)

    def test_a_version_without_a_pinned_or_given_sha256_is_refused(self):
        releases = self.releases()
        archive(releases, "9.9.9", TARGETS[("Darwin", "arm64")], "9.9.9")

        step = self.run_install("9.9.9", releases=releases)

        self.assert_no_binary(step)

    def test_a_binary_that_reports_another_version_is_refused(self):
        releases = self.releases()
        sha256 = archive(releases, "9.9.9", TARGETS[("Darwin", "arm64")], "1.0.0")

        step = self.run_install("9.9.9", sha256, releases=releases)

        self.assertNotEqual(step.code, 0, step.log)
        self.assertNotIn("binary", step.outputs)

    def test_an_unsupported_runner_fails_with_a_message_that_names_it(self):
        for platform in [("Darwin", "x86_64"), ("MINGW64_NT-10.0-20348", "x86_64"), ("Linux", "armv7l")]:
            with self.subTest(platform=platform):
                step = self.run_install(default_version(), platform=platform)

                self.assert_no_binary(step)
                self.assertIn(f"{platform[0]} {platform[1]}", step.log)
                self.assertIn("::error title=revgate::", step.log)

    def test_a_malformed_version_or_sha256_is_refused_without_echoing_it(self):
        for version, sha256 in [
            ("v0.3.0", ""),
            ("0.3", ""),
            ("0.3.0\n::error::injected", ""),
            ("9.9.9", "A" * 64),
            ("9.9.9", "0" * 63),
            ("9.9.9", "0" * 64 + "\n::error::injected"),
        ]:
            with self.subTest(version=version, sha256=sha256):
                step = self.run_install(version, sha256)

                self.assert_no_binary(step)
                self.assertNotIn("injected", step.log + step.stderr)

    def test_a_given_binary_is_used_as_it_is_without_a_download(self):
        directory = tempfile.mkdtemp(prefix="revgate-binary-")
        self.addCleanup(shutil.rmtree, directory, True)
        binary = os.path.join(directory, "revgate")
        shutil.copy(revgate, binary)

        step = self.run_install(default_version(), binary=binary, releases="/nonexistent")

        self.assertEqual(step.code, 0, step.log + step.stderr)
        self.assertEqual(step.outputs["binary"], binary)

    def test_a_relative_binary_is_made_absolute_and_a_missing_one_is_refused(self):
        def place(directory):
            os.makedirs(os.path.join(directory, "bin"))
            shutil.copy(revgate, os.path.join(directory, "bin", "revgate"))

        step = self.run_install(default_version(), binary="bin/revgate", releases="/nonexistent", prepare=place)

        self.assertEqual(step.code, 0, step.log + step.stderr)
        self.assertEqual(
            os.path.realpath(step.outputs["binary"]),
            os.path.realpath(os.path.join(step.directory, "bin", "revgate")),
        )
        self.assertTrue(os.path.isabs(step.outputs["binary"]))
        missing = self.run_install(default_version(), binary="bin/revgate", releases="/nonexistent")
        self.assertNotEqual(missing.code, 0)
        self.assertNotIn("binary", missing.outputs)

    def test_a_sha256_with_a_given_binary_is_refused(self):
        step = self.run_install(default_version(), "0" * 64, binary=revgate)

        self.assertNotEqual(step.code, 0)
        self.assertNotIn("binary", step.outputs)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "hostile-store":
        Store(500, HOSTILE, int(sys.argv[2]))
        threading.Event().wait()
    if len(sys.argv) == 3 and sys.argv[1] == "--compat":
        revgate = os.path.abspath(sys.argv[2])
        unittest.main(argv=[sys.argv[0], "Compare.test_a_pass_sets_every_output_and_exits_0",
                            "Compare.test_a_pass_requires_every_requested_route",
                            "Compare.test_an_inconclusive_run_exits_3_without_a_delta"], verbosity=2)
    if len(sys.argv) != 2:
        print("usage: python3 -I scripts/check-action.py <revgate binary>", file=sys.stderr)
        print("       python3 -I scripts/check-action.py hostile-store <port>", file=sys.stderr)
        sys.exit(2)
    revgate = os.path.abspath(sys.argv[1])
    unittest.main(argv=[sys.argv[0]], verbosity=2)
