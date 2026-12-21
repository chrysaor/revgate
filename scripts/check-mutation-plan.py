import json
import subprocess
import textwrap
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
        target.parent.mkdir(parents=True, exist_ok=True)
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
        self.report = fields.get("report")
        self.assertEqual(json.loads(fields["shards"]), list(range(int(fields["count"]))))
        return fields["mode"], int(fields["count"])

    def test_report_selection_is_independent(self):
        for file in (
            "report/src/view.rs", "report/tests/export.rs", "report/Cargo.lock",
            "report/compare.v1.json", "scripts/report-mutants.sh", "scripts/mutation-plan.py",
            ".github/workflows/mutations.yml",
        ):
            self.write(file, "fixture")
            self.assertEqual(self.plan(), ("none", 0))
            self.assertEqual(self.report, "true")
        self.write("README.md", "docs")
        self.assertEqual(self.plan(), ("none", 0))
        self.assertEqual(self.report, "false")
        self.write("src/lib.rs", "fn f() {}")
        self.write("report/src/main.rs", "fn main() {}")
        self.assertEqual(self.plan(), ("diff", 4))
        self.assertEqual(self.report, "true")
        self.assertEqual(self.plan("0" * 40), ("full", 16))
        self.assertEqual(self.report, "true")

    def test_ordinary_source_change_uses_diff(self):
        self.write("src/lib.rs", "fn f() -> bool { false }\n#[cfg(test)]\nmod tests { }\n")
        self.assertEqual(self.plan(), ("diff", 4))

    def test_editing_tests_does_not_expand_a_source_diff(self):
        self.write("tests/api.rs", "assert!(false);\n")
        self.write("src/lib.rs", "fn f() -> bool { false }\n")
        self.assertEqual(self.plan(), ("diff", 4))

    def test_removing_an_integration_test_keeps_ordinary_checks_only(self):
        (self.root / "tests/api.rs").unlink()
        self.assertEqual(self.plan(), ("none", 0))

    def test_previous_main_commit_selects_the_push_diff(self):
        self.write("src/lib.rs", "fn f() -> bool { false }\n")
        self.assertEqual(self.plan(branch=""), ("diff", 4))

    def test_divergent_push_is_full_but_pr_uses_merge_base(self):
        self.git("branch", "original")
        self.write("src/lib.rs", "fn f() {}\n")
        self.commit()
        self.git("branch", "previous")
        self.git("checkout", "-q", "original")
        self.write("README.md", "new branch\n")
        self.assertEqual(self.plan("previous", ""), ("full", 16))
        self.assertEqual(self.plan("previous", "docs"), ("none", 0))

    def test_absent_base_release_and_exclusions_are_full(self):
        self.assertEqual(self.plan(""), ("full", 16))
        self.assertEqual(self.plan("0" * 40), ("full", 16))
        for branch in ("release/0.7.0", "chore/release-0.7.0"):
            self.assertEqual(self.plan(branch=branch), ("full", 16))
        self.assertEqual(self.plan(branch="chore/release-dependencies"), ("none", 0))
        self.write(".cargo/mutants.toml", "exclude_re = []\n")
        self.assertEqual(self.plan(), ("full", 16))

    def test_deleting_source_still_runs_the_diff(self):
        (self.root / "src/lib.rs").unlink()
        self.assertEqual(self.plan(), ("diff", 4))

    def test_no_source_edits(self):
        self.write("Cargo.lock", "version = 4\n")
        self.assertEqual(self.plan(), ("none", 0))
        self.write("tests/extra.rs", "assert!(pass());\n")
        self.assertEqual(self.plan(), ("none", 0))


class Workflow(unittest.TestCase):
    workflows = PLAN.parent.parent / ".github" / "workflows"

    def test_nightly_and_release_run_the_full_workflow(self):
        workflow = (self.workflows / "mutations.yml").read_text()
        self.assertIn('cron: "0 17 * * *"', workflow)
        release = (self.workflows / "release.yml").read_text()
        job = release.split("  mutations:\n", 1)[1].split("  create:\n", 1)[0]
        self.assertIn("uses: ./.github/workflows/mutations.yml", job)
        self.assertNotIn("with:", job)
        self.assertIn("needs: mutations", release)
        self.assertIn("needs.mutations.result == 'success'", release)
        self.assertIn("github.ref_type != 'tag' && needs.create.result == 'skipped'", release)

    def test_report_result_fails_closed(self):
        workflow = (self.workflows / "mutations.yml").read_text()
        script = textwrap.dedent(workflow.split("  result:\n", 1)[1].split("run: |\n", 1)[1])
        for selected, result, ok in (
            ("true", "success", True), ("true", "skipped", False),
            ("true", "failure", False), ("true", "cancelled", False),
            ("false", "skipped", True), ("", "skipped", False),
        ):
            with self.subTest(selected=selected, result=result):
                status = subprocess.run(
                    ["bash", "-e", "-c", script],
                    env=dict(PLAN="success", BASE="base", MODE="none", RESULT="skipped",
                             REPORT=selected, REPORT_RESULT=result),
                )
                self.assertEqual(status.returncode == 0, ok)

    def test_result_rejects_missing_or_unsuccessful_shards(self):
        workflow = (self.workflows / "mutations.yml").read_text()
        script = textwrap.dedent(workflow.split("  result:\n", 1)[1].split("run: |\n", 1)[1])
        for base, mode, result, passes in [
            ("", "full", "success", True),
            ("", "diff", "success", False),
            ("", "none", "skipped", False),
            ("base", "none", "skipped", True),
            ("base", "diff", "success", True),
            ("base", "diff", "skipped", False),
            ("", "full", "skipped", False),
            ("", "full", "cancelled", False),
            ("", "full", "failure", False),
        ]:
            with self.subTest(base=base, mode=mode, result=result):
                status = subprocess.run(
                    ["bash", "-e", "-c", script],
                    env=dict(PLAN="success", BASE=base, MODE=mode, RESULT=result, REPORT="true", REPORT_RESULT="success"),
                )
                self.assertEqual(status.returncode == 0, passes)


if __name__ == "__main__":
    unittest.main()
