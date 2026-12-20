import os
import subprocess
import tempfile
import unittest
from pathlib import Path


class KindSuite(unittest.TestCase):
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
