import json
import math
import os
import re
import secrets
import shlex
import subprocess
import sys
import tempfile

FLAGS = [
    ("NAMESPACE", "--namespace"),
    ("DEPLOYMENT", "--deployment"),
    ("RUN_ID", "--run-id"),
    ("ROUTES", "--route"),
    ("BASELINE", "--baseline"),
    ("CANDIDATE", "--candidate"),
    ("EXPECTED_PER_REVISION", "--expected-per-revision"),
    ("MAX_DELTA_PP", "--max-delta-pp"),
    ("MAX_5XX_PCT", "--max-5xx-pct"),
    ("CEILING_SCOPE", "--ceiling-scope"),
    ("TIMEOUT", "--timeout"),
]


def arguments(binary, env):
    args = [binary, "compare", "--output", "json"]
    for name, flag in FLAGS:
        value = env.get(f"REVGATE_ACTION_{name}", "")
        values = value.split("\n") if name == "ROUTES" else [value]
        for each in values:
            if each:
                args += [flag, each]
    strict = env.get("REVGATE_ACTION_STRICT", "false")
    if strict == "true":
        args.append("--strict")
    elif strict != "false":
        raise ValueError("strict must be true or false")
    return args


def outputs(report_text, exit_code, report_path):
    result = {"exit-code": str(exit_code), "report": report_path}
    try:
        report = json.loads(report_text)
    except ValueError:
        return result
    if not isinstance(report, dict):
        return result
    status = report.get("status")
    if isinstance(status, str) and re.fullmatch(r"[a-z_]{1,32}", status):
        result["status"] = status
    verdicts = [report] + [r for r in report.get("routes", []) if isinstance(r, dict)]
    deltas = [
        float(v["delta_pp"])
        for v in verdicts
        if isinstance(v.get("delta_pp"), (int, float))
        and not isinstance(v.get("delta_pp"), bool)
        and math.isfinite(v["delta_pp"])
    ]
    if deltas:
        result["delta-pp"] = repr(max(deltas))
    return result


def printable(report_text):
    try:
        return json.dumps(json.loads(report_text), indent=2, ensure_ascii=True)
    except ValueError:
        return report_text


def main():
    args = arguments(os.environ["REVGATE_ACTION_BINARY"], os.environ)
    report_dir = tempfile.mkdtemp(prefix="revgate-", dir=os.environ.get("RUNNER_TEMP"))
    report_path = os.path.join(report_dir, "compare.json")
    token = secrets.token_hex(16)
    print(f"::stop-commands::{token}", flush=True)
    try:
        print(shlex.join(args), flush=True)
        with open(report_path, "wb") as report:
            exit_code = subprocess.run(args, stdout=report, stderr=sys.stdout.fileno()).returncode
        with open(report_path, encoding="utf-8", errors="replace") as report:
            report_text = report.read()
        print(printable(report_text), flush=True)
    finally:
        print(f"::{token}::", flush=True)
    result = outputs(report_text, exit_code, report_path)
    for key, value in result.items():
        if "\n" in value or "\r" in value:
            raise ValueError(f"the {key} output holds a line break")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as github_output:
        for key, value in result.items():
            github_output.write(f"{key}={value}\n")
    if exit_code != 0:
        if "status" in result:
            message = f"compare reported {result['status']} with exit code {exit_code}"
        else:
            message = f"compare exited {exit_code} without a report"
        print(f"::error title=revgate::{message}", flush=True)
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
