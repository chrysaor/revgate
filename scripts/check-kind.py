import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


class KindSuite(unittest.TestCase):
    def test_judge_requires_complete_replies_per_revision(self):
        with tempfile.TemporaryDirectory() as work:
            stub = Path(work) / "revgate"
            stub.write_text("""#!/bin/sh
case "$*" in
  *test-probe*|*"--probe-file $REPORT_DIR/replies.json"*) ;;
  *) exit 42 ;;
esac
if [ "$1" = send ]; then
    echo "$REPLIES"
    echo send >> "$REPORT_DIR/calls"
elif [ -n "$FIRST" ] && [ ! -e "$REPORT_DIR/seen" ]; then
    touch "$REPORT_DIR/seen"
    echo "$FIRST"
else
    echo "$OBSERVED"
    exit "$RESULT"
fi
""")
            stub.chmod(0o755)
            for b, c, seen_b, seen_c, result, expected in [
                (199, 1, 199, 1, 0, 3),
                (1, 199, 1, 199, 0, 3),
                (101, 99, 101, 99, 1, 3),
                (99, 101, 99, 101, 0, 3),
                (100, 100, 100, 100, 0, 0),
                (90, 110, 90, 90, 0, 3),
                (90, 110, 90, 90, 1, 3),
                (110, 90, 90, 90, 0, 3),
                (90, 110, 91, 110, 0, 3),
                (90, 109, 90, 109, 0, 3),
                (90, 110, 90, 110, 0, 0),
                (90, 110, 90, 110, 1, 1),
            ]:
                floor = 80 if min(b, c) in (90, 109) else 100
                replies = {"status": "ok", "run_id": "test", "answered": 200, "truncated": False,
                           "revisions": [{"revision": "blue", "answered": b},
                                         {"revision": "green", "answered": c}]}
                observed = {"schema_version": 1, "expected_per_revision": floor, "status": "pass" if result == 0 else "regression",
                            "baseline": {"revision": "blue", "observed": seen_b},
                            "candidate": {"revision": "green", "observed": seen_c}}
                first = ""
                if seen_c == 110 and seen_b == 90:
                    early = dict(observed, status="pass", candidate={"revision": "green", "observed": 90})
                    first = json.dumps(early)
                (Path(work) / "seen").unlink(missing_ok=True)
                (Path(work) / "calls").write_text("")
                run = subprocess.run(
                    ["examples/rollout/judge.sh"],
                    env=dict(os.environ, PATH=work + os.pathsep + os.environ["PATH"],
                             NAMESPACE="demo", DEPLOYMENT="app", APP_URL="http://127.0.0.1",
                             ROUTE="GET /", BASELINE="blue", CANDIDATE="green", REQUESTS="200", EXPECTED_PER_REVISION=str(floor),
                             RUN_ID="test", REPORT_DIR=work, REPLIES=json.dumps(replies),
                             OBSERVED=json.dumps(observed), RESULT=str(result), FIRST=first),
                    capture_output=True, text=True, timeout=15,
                )
                self.assertEqual(run.returncode, expected, run.stderr)
                self.assertEqual((Path(work) / "calls").read_text().splitlines(), ["send", "send"])
                if expected == 3:
                    self.assertNotIn('"pass"', run.stdout)

    def test_invalid_budgets_stop_before_probes_or_deployment_changes(self):
        for count, floor in [("199", "100"), ("200", "0"), ("200", "-1"), ("200", "01"),
                             ("100001", "100"), ("200", "1e2"), ("200", "")]:
            env = dict(os.environ, REQUESTS=count, EXPECTED_PER_REVISION=floor)
            run = subprocess.run(["examples/rollout/judge.sh", "--check-config"],
                                 env=env, capture_output=True, timeout=3)
            self.assertEqual(run.returncode, 2)
            self.assertIn(b"EXPECTED_PER_REVISION", run.stderr)

    def plan(self, command):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for name, body in {
                "cargo": "exit 0",
                "docker": 'echo "$*" >> "$TMPDIR/builds"',
                "kind": 'if [ "$1" = create ]; then cat "$8" > "$TMPDIR/ports"; exit 73; fi',
            }.items():
                stub = root / name
                stub.write_text("#!/bin/sh\n" + body + "\n")
                stub.chmod(0o755)
            result = subprocess.run(
                ["scripts/verify-kind", command],
                env={"PATH": work + os.pathsep + os.environ["PATH"], "TMPDIR": work},
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 73, result.stdout + result.stderr)
            return (root / "builds").read_text(), (root / "ports").read_text()

    def test_pr_and_action_use_the_rust_app_without_java(self):
        for command in ["all", "launch"]:
            builds, ports = self.plan(command)
            self.assertIn("examples/checkout", builds)
            self.assertIn("argo-rollouts", builds)
            self.assertNotIn("spring-boot", builds)
            self.assertNotIn("30081", ports)

    def test_collector_builds_the_instrumented_service_separately(self):
        builds, ports = self.plan("collector")
        self.assertIn("examples/spring-boot", builds)
        self.assertIn("30081", ports)
        self.assertNotIn("argo-rollouts", builds)


if __name__ == "__main__":
    unittest.main()
