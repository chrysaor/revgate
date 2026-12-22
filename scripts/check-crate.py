import json
import pathlib
import subprocess
import sys
import tarfile


def verify(path, version, commit):
    name = f"revgate-{version}"
    with tarfile.open(path, "r:gz") as crate:
        info = json.load(crate.extractfile(name + "/.cargo_vcs_info.json"))
        if info != {"git": {"sha1": commit}, "path_in_vcs": ""}:
            raise ValueError("crate source differs from release commit")
        tracked = subprocess.check_output(
            ["git", "ls-tree", "-r", "--name-only", commit, "--", "src", "schema"],
            text=True,
        ).splitlines()
        for item in ["Cargo.toml.orig", "Cargo.lock", *tracked]:
            source = item.removesuffix(".orig")
            expected = subprocess.check_output(["git", "show", commit + ":" + source])
            if crate.extractfile(name + "/" + item).read() != expected:
                raise ValueError(item + " differs from release commit")


if __name__ == "__main__":
    path, version = sys.argv[1:]
    verify(
        pathlib.Path(path),
        version,
        subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
    )
