"""Check the policy evaluator's success envelope before exposing it to a workflow."""

import json
import os
import re
import subprocess
import sys


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate key")
    return obj


def matches(plan, report):
    if type(plan["v"]) is not int or plan["v"] != 1 or report["status"] != "pass":
        return False
    if not re.fullmatch("[0-9a-f]{64}", report["fingerprint"]):
        return False
    targets = {target["route"]: target for target in plan["routes"]}
    rows = {row["route"]: row for row in report["routes"]}
    if not targets or targets.keys() != rows.keys():
        return False
    if len(targets) != len(plan["routes"]) or len(rows) != len(report["routes"]):
        return False
    for route, target in targets.items():
        rules = target.get("rules", plan["rules"])
        required = False
        for key in ("http_5xx", "p95", "p99"):
            rule = rules[key]
            if rule == "disabled":
                continue
            outcome = rows[route][key]
            if isinstance(rule, dict) and set(rule) == {"required"}:
                required = True
                if outcome != "pass":
                    return False
            elif not isinstance(rule, dict) or set(rule) != {"advisory"} or outcome not in (
                "pass", "regression", "inconclusive"
            ):
                return False
        if not required:
            return False
    return True


def main():
    policy = os.environ["POLICY"]
    data = (policy + "\n" + os.environ["EVIDENCE"] + "\n").encode()
    result = subprocess.run([os.environ["BINARY"], "policy", "--evaluate"],
                            input=data, stdout=subprocess.PIPE)
    if result.returncode:
        sys.stdout.buffer.write(result.stdout)
        return result.returncode
    try:
        if matches(json.loads(policy, object_pairs_hook=unique_object),
                   json.loads(result.stdout, object_pairs_hook=unique_object)):
            sys.stdout.buffer.write(result.stdout)
            return 0
    except (ValueError, KeyError, TypeError, RecursionError):
        pass
    print('{"status":"inconclusive","routes":[]}')
    return 3


if __name__ == "__main__":
    sys.exit(main())
