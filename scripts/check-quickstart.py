import json
import subprocess
import unittest


class Quickstart(unittest.TestCase):
    def test_verdicts(self):
        result = subprocess.run(
            ["sh", "scripts/quickstart.sh"],
            text=True, capture_output=True, timeout=300,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(len(lines), 4)
        for line, (label, code, status) in zip(lines, [
            ("complete", 0, "pass"), ("regression", 1, "regression"),
            ("short", 3, "inconclusive"), ("interrupted", 3, "inconclusive"),
        ]):
            prefix, report = line.split(" | ", 1)
            self.assertEqual(prefix, f"{label} (exit {code})")
            row = json.loads(report)
            self.assertEqual(row["status"], status)
            if label == "regression":
                self.assertEqual(row["candidate"]["http_5xx"], 1)
            if label == "short":
                self.assertLess(row["baseline"]["observed"], row["floor"])
            if label == "interrupted":
                self.assertEqual(row["reason"], "incomplete_or_invalid_input")


if __name__ == "__main__":
    unittest.main()
