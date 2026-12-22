import json
import math
import os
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


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key")
    return obj


def finite(value):
    return type(value) in (int, float) and math.isfinite(value)


def policy_matches(row, env):
    ceiling = env.get("REVGATE_ACTION_MAX_5XX_PCT")
    strict = env.get("REVGATE_ACTION_STRICT", "false") == "true"
    if not (ceiling or strict):
        return "policy" not in row
    policy = row.get("policy")
    if not isinstance(policy, dict) or policy.get("relative") != "pass" or "probes_complete" in policy:
        return False
    if strict and policy.get("confidence", {}).get("reason") != "supported":
        return False
    if ceiling:
        if not finite(policy.get("ceiling_pct")) or policy["ceiling_pct"] != float(ceiling):
            return False
        if policy.get("candidate") != "within_ceiling":
            return False
        both = env.get("REVGATE_ACTION_CEILING_SCOPE") == "both"
        return policy.get("baseline") == ("within_ceiling" if both else "unchecked")
    return (policy.get("baseline") == policy.get("candidate") == "unchecked"
            and "ceiling_pct" in policy and policy["ceiling_pct"] is None)


def complete_route(row, floor, limit, env):
    if row.get("status") != "pass" or not finite(row.get("delta_pp")):
        return False
    if "reason" in row or "metrics_settled" in row or row["delta_pp"] > limit or not policy_matches(row, env):
        return False
    if not all(isinstance(row.get(key), list) for key in ("warnings", "evidence")):
        return False
    if not finite(row.get("resolution_pp")) or not isinstance(row.get("interval_pp"), dict):
        return False
    interval = row["interval_pp"]
    if not all(finite(interval.get(key)) for key in ("low", "high")) or interval["low"] > interval["high"]:
        return False
    for side in ("baseline", "candidate"):
        tally = row.get(side)
        if not isinstance(tally, dict) or tally.get("revision") != env["REVGATE_ACTION_" + side.upper()]:
            return False
        count, errors = tally.get("observed"), tally.get("http_5xx")
        if type(count) is not int or count < floor or type(errors) is not int or not 0 <= errors <= count:
            return False
    return True


def complete_pass(report, env):
    floor = report.get("expected_per_revision")
    if type(floor) is not int or floor <= 0 or floor != int(env["REVGATE_ACTION_EXPECTED_PER_REVISION"]):
        return False
    if "metrics_settled" in report or not finite(report.get("max_delta_pp")):
        return False
    limit = report["max_delta_pp"]
    if limit != float(env.get("REVGATE_ACTION_MAX_DELTA_PP") or "5"):
        return False
    if env["REVGATE_ACTION_BASELINE"] == env["REVGATE_ACTION_CANDIDATE"]:
        return False
    routes = [r for r in env["REVGATE_ACTION_ROUTES"].split("\n") if r]
    if len(routes) == 1:
        return "routes" not in report and complete_route(report, floor, limit, env)
    rows = report.get("routes")
    return (
        2 <= len(routes) <= 32 and len(set(routes)) == len(routes)
        and isinstance(rows, list) and len(rows) == len(routes)
        and all(isinstance(row, dict) and row.get("route") == name and complete_route(row, floor, limit, env)
                for name, row in zip(routes, rows))
    )


def outputs(report_text, exit_code, report_path):
    result = {"exit-code": str(exit_code), "report": report_path}
    try:
        report = json.loads(report_text, object_pairs_hook=unique_object)
        expected = {0: "pass", 1: "regression", 3: "inconclusive", 4: "query_failed", 7: "cluster_failed"}
        if (not isinstance(report, dict) or type(report.get("schema_version")) is not int
                or report["schema_version"] != 1 or exit_code not in expected
                or report.get("status") != expected[exit_code]):
            return result
        if exit_code == 0 and not complete_pass(report, os.environ):
            return result
        verdicts = report.get("routes", [report])
        deltas = [float(row["delta_pp"]) for row in verdicts if finite(row.get("delta_pp"))]
    except (ValueError, OverflowError, RecursionError, KeyError, TypeError, AttributeError):
        return result
    result["status"] = report["status"]
    if deltas:
        result["delta-pp"] = repr(max(deltas))
    return result


def printable(report_text):
    try:
        return json.dumps(json.loads(report_text), indent=2, ensure_ascii=True)
    except (ValueError, RecursionError):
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
    invalid_success = exit_code == 0 and result.get("status") != "pass"
    if invalid_success:
        exit_code = 3
        result.update({"exit-code": "3", "status": "inconclusive"})
    for key, value in result.items():
        if "\n" in value or "\r" in value:
            raise ValueError(f"the {key} output holds a line break")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as github_output:
        for key, value in result.items():
            github_output.write(f"{key}={value}\n")
    if exit_code != 0:
        if invalid_success:
            message = "compare exited 0 without a matching complete v1 pass"
        elif "status" in result:
            message = f"compare reported {result['status']} with exit code {exit_code}"
        else:
            message = f"compare exited {exit_code} without a report"
        print(f"::error title=revgate::{message}", flush=True)
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
