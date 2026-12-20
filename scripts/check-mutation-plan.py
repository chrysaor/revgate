import json
import subprocess
import tempfile
import unittest
from pathlib import Path

PLAN = Path(__file__).with_name("mutation-plan.py").resolve()


class MutationPlan(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.git("init", "-q")
        self.write("src/lib.rs", "fn f() -> bool { true }\n#[cfg(test)]\nmod tests { }\n")
        self.write("tests/api.rs", "assert!(pass());\n")
        self.commit()

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, check=True)

    def write(self, path, body):
        target = self.root / path
        target.parent.mkdir(exist_ok=True)
        target.write_text(body)

    def commit(self):
        self.git("add", ".")
        self.git("-c", "user.name=Fixture", "-c", "user.email=test@example.com",
                 "commit", "-qm", "fixture", "--allow-empty")

    def plan(self, base="HEAD^", branch="feature"):
        self.commit()
        result = subprocess.check_output(
            ["python3", "-I", str(PLAN), base, branch], cwd=self.root, text=True
        )
        fields = dict(line.split("=", 1) for line in result.splitlines())
        self.assertEqual(json.loads(fields["shards"]), list(range(int(fields["count"]))))
        return fields["mode"], int(fields["count"])

    def test_ordinary_source_change_uses_diff(self):
        self.write("src/lib.rs", "fn f() -> bool { false }\n#[cfg(test)]\nmod tests { }\n")
        self.assertEqual(self.plan(), ("diff", 4))

    def test_removed_checks_trigger_full_suite(self):
        self.write("tests/api.rs", "assert!(true);\n")
        self.assertEqual(self.plan(), ("full", 16))
        self.write("src/lib.rs", "fn f() -> bool { true }\n")
        self.assertEqual(self.plan(), ("full", 16))

    def test_push_release_and_exclusions_are_full(self):
        self.assertEqual(self.plan(""), ("full", 16))
        self.assertEqual(self.plan(branch="release/0.7.0"), ("full", 16))
        self.write(".cargo/mutants.toml", "exclude_re = []\n")
        self.assertEqual(self.plan(), ("full", 16))

    def test_no_source_edits(self):
        self.write("Cargo.lock", "version = 4\n")
        self.assertEqual(self.plan(), ("none", 0))
        self.write("tests/extra.rs", "assert!(pass());\n")
        self.assertEqual(self.plan(), ("none", 0))


if __name__ == "__main__":
    unittest.main()
