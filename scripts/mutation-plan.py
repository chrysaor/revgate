import json
import re
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def plan(base, branch):
    if not base or base == "0" * 40:
        return "full", 16
    if branch.startswith("release/") or re.match(r"chore/release-v?\d", branch):
        return "full", 16
    parent = git("merge-base", base, "HEAD")
    if not branch and parent != git("rev-parse", base):
        return "full", 16
    paths = git("diff", "--no-renames", "--name-only", "-z", parent, "HEAD").split("\0")
    if any(path in (".cargo/mutants.toml", "scripts/mutants.sh", "scripts/ci-install.sh")
           for path in paths):
        return "full", 16
    if any(path.startswith("src/") and path.endswith(".rs") for path in paths):
        return "diff", 4
    return "none", 0


mode, count = plan(*sys.argv[1:])
print(f"mode={mode}")
print(f"count={count}")
print(f"shards={json.dumps(list(range(count)))}")
