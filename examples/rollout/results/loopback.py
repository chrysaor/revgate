"""Forward only the local Flagger controller's confirmation to the fixed reader."""

import http.client
import http.server
import pathlib
import ssl
import json


def confirmation(body):
    account = pathlib.Path("/var/run/secrets/kubernetes.io/serviceaccount")
    context = ssl.create_default_context(cafile=str(account / "ca.crt"))
    api = http.client.HTTPSConnection(
        "kubernetes.default.svc", context=context, timeout=1
    )
    try:
        api.request(
            "GET",
            "/apis/flagger.app/v1beta1/namespaces/default/canaries/checkout",
            headers={
                "Authorization": "Bearer " + (account / "token").read_text().strip()
            },
        )
        response = api.getresponse()
        if response.status != 200:
            raise ValueError("cannot confirm iteration")
        canary = json.loads(response.read(65536))
    finally:
        api.close()
    if canary["spec"]["analysis"]["iterations"] != 1:
        raise ValueError("unexpected rollout configuration")
    iteration = canary["status"]["iterations"]
    if type(iteration) is not int or iteration not in (1, 2):
        raise ValueError("unexpected iteration")
    if not body.rstrip().endswith(b"}"):
        raise ValueError("invalid request")
    return body.rstrip()[:-1] + b',"iteration":' + str(iteration).encode() + b"}"


class Confirmation(http.server.BaseHTTPRequestHandler):
    timeout = 3

    def log_message(self, *args):
        pass

    def do_POST(self):
        if (
            len(self.headers.get_all("Content-Length", [])) != 1
            or self.path != "/flagger"
            or "Transfer-Encoding" in self.headers
        ):
            self.send_error(403)
            return
        client = http.client.HTTPConnection(
            "result.default.svc.cluster.local", 8080, timeout=2
        )
        try:
            self.connection.settimeout(2)
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 16384:
                self.send_error(400)
                return
            token = pathlib.Path("/auth/token").read_text().strip()
            body = self.rfile.read(size)
            if len(body) != size:
                self.send_error(400)
                return
            client.request(
                "POST",
                "/flagger",
                confirmation(body),
                {
                    "Authorization": "Bearer " + token,
                    "Content-Type": "application/json",
                },
            )
            response = client.getresponse()
            permitted = (
                response.status == 200 and response.read(64) == b'{"verdict": "pass"}'
            )
        except (KeyError, TypeError, ValueError, OSError, http.client.HTTPException):
            permitted = False
        finally:
            client.close()
        self.send_response(200 if permitted else 409)
        self.end_headers()


if __name__ == "__main__":
    http.server.HTTPServer(("127.0.0.1", 18080), Confirmation).serve_forever()
