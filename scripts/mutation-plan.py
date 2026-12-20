import json
import re
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def plan(base, branch):
    if not base or branch.startswith(("release/", "chore/release-")):
        return "full", 16
    parent = git("merge-base", base, "HEAD").strip()
    changes = git("diff", "--no-renames", "--name-only", "-z", parent, "HEAD")
    source = False
    for path in changes.split("\0"):
        if path in (".cargo/mutants.toml", "scripts/mutants.sh", "scripts/ci-install.sh"):
            return "full", 16
        if not path.startswith(("tests/", "src/")):
            continue
        diff = git("--literal-pathspecs", "diff", "--no-renames", "-U0", parent, "HEAD", "--", path)
        if "Binary files " in diff or "deleted file mode" in diff:
            return "full", 16
        removed = [(int(a), int(b or 1)) for a, b in
                   re.findall(r"^@@ -(\d+)(?:,(\d+))? ", diff, re.M) if b != "0"]
        if path.startswith("tests/"):
            if removed:
                return "full", 16
            continue
        source = True
        if removed:
            old = git("show", f"{parent}:{path}").splitlines()
            first_test = next((i for i, line in enumerate(old, 1)
                               if re.search(r"#\s*\[\s*(?:test\b|cfg\s*\(.*\btest\b)", line)), len(old) + 1)
            if any(start + count > first_test for start, count in removed):
                return "full", 16
    return ("diff", 4) if source else ("none", 0)


mode, count = plan(*sys.argv[1:])
print(f"mode={mode}")
print(f"count={count}")
print(f"shards={json.dumps(list(range(count)))}")
