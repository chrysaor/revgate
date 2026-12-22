"""Serve a trusted, expiring rollout result to one authenticated controller."""

import hashlib
import hmac
import http.server
import json
import pathlib
import re
import time


def unique(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result


def decode(data):
    if len(data) > 16384:
        raise ValueError("oversized")
    return json.loads(data, object_pairs_hook=unique)


def decide(root, claim, body, controller, now, authorization, token):
    if not re.fullmatch("[a-zA-Z0-9_-]{32,128}", token) or not hmac.compare_digest(
        authorization.encode(), ("Bearer " + token).encode()
    ):
        return 401, "hold"
    if (
        controller not in ("argo", "flagger")
        or not isinstance(claim, dict)
        or not isinstance(body, dict)
    ):
        return 403, "hold"
    keys = ("namespace", "name", "metadata", "checksum")
    if claim.get("controller") != controller or any(
        body.get(k) != claim.get(k) for k in keys
    ):
        return 403, "hold"
    meta = claim.get("metadata")
    if not isinstance(meta, dict) or set(meta) != {
        "attempt",
        "baseline",
        "candidate",
        "policy",
    }:
        return 403, "hold"
    ids = [claim.get(k) for k in ("namespace", "name", "checksum")] + list(
        meta.values()
    )
    if not all(
        isinstance(s, str) and re.fullmatch("[a-zA-Z0-9_.-]{1,253}", s) for s in ids
    ):
        return 403, "hold"
    if (
        not re.fullmatch("[a-f0-9]{64}", meta["policy"])
        or meta["baseline"] == meta["candidate"]
    ):
        return 403, "hold"
    expires = claim.get("expires")
    if type(expires) is not int or now >= expires:
        return 410, "hold"
    status = claim.get("status")
    if status != "pass":
        if controller == "flagger":
            return 409, "hold"
        return 200, "regression" if status == "regression" else "hold"
    identity = [controller, claim["namespace"], claim["name"], meta["attempt"]]
    receipt = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
    try:
        path = root / receipt
        digest = hashlib.sha256(json.dumps(claim, sort_keys=True).encode()).hexdigest()
        if controller == "flagger":
            iteration = body.get("iteration")
            if type(iteration) is not int or iteration not in (1, 2):
                return 403, "hold"
            if iteration == 2:
                if not path.is_file() or path.read_text() != digest:
                    return 409, "hold"
                path = path.with_suffix(".second")
        with path.open("x") as spent:
            spent.write(digest)
    except FileExistsError:
        return 409, "hold"
    except OSError:
        return 503, "hold"
    return 200, "pass"


class Handler(http.server.BaseHTTPRequestHandler):
    timeout = 3

    def log_message(self, *args):
        pass

    def do_POST(self):
        try:
            code, verdict = self.result()
        except (ValueError, OSError, RecursionError):
            code, verdict = 503, "hold"
        data = json.dumps({"verdict": verdict}).encode()
        self.send_response(code)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def result(self):
        if self.path not in ("/argo", "/flagger"):
            return 404, "hold"
        self.connection.settimeout(3)
        if (
            "Transfer-Encoding" in self.headers
            or len(self.headers.get_all("Content-Length", [])) != 1
        ):
            return 400, "hold"
        size = int(self.headers["Content-Length"])
        if not 0 < size <= 16384 or len(self.headers.get_all("Authorization", [])) != 1:
            return 400, "hold"
        raw = self.rfile.read(size)
        if len(raw) != size:
            return 400, "hold"
        body = decode(raw)
        token = pathlib.Path("/auth/token").read_text().strip()
        with open("/result/claim.json", "rb") as source:
            claim = decode(source.read(16385))
        return decide(
            pathlib.Path("/receipts"),
            claim,
            body,
            self.path[1:],
            time.time(),
            self.headers["Authorization"],
            token,
        )


if __name__ == "__main__":
    http.server.HTTPServer(("0.0.0.0", 8080), Handler).serve_forever()
