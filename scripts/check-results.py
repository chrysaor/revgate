import importlib.util
import pathlib
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor

path = (
    pathlib.Path(__file__).resolve().parents[1] / "examples/rollout/results/server.py"
)
spec = importlib.util.spec_from_file_location("server", path)
server = importlib.util.module_from_spec(spec)
spec.loader.exec_module(server)


class Results(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.meta = dict(
            attempt="try-1", baseline="blue", candidate="green", policy="a" * 64
        )
        self.body = dict(
            name="app", namespace="demo", checksum="abc123", metadata=self.meta
        )
        self.claim = dict(**self.body, expires=101, status="pass", controller="flagger")
        self.body["iteration"] = 1
        self.auth = "Bearer " + "a" * 48

    def call(self, **kwargs):
        params = dict(
            root=self.root,
            claim=self.claim,
            body=self.body,
            controller="flagger",
            now=100,
            authorization=self.auth,
            token="a" * 48,
        )
        return server.decide(**(params | kwargs))

    def test_failures_never_acknowledge(self):
        for status in [
            "inconclusive",
            "query_failed",
            "timeout",
            "regression",
            "valid",
            None,
        ]:
            self.assertGreaterEqual(
                self.call(claim=self.claim | {"status": status})[0], 400
            )
        for k in self.meta:
            bad = self.body | {"metadata": self.meta | {k: "other"}}
            self.assertGreaterEqual(self.call(body=bad)[0], 400)
        for k in ["name", "namespace", "checksum"]:
            self.assertGreaterEqual(self.call(body=self.body | {k: "other"})[0], 400)
        self.assertEqual(self.call(now=101)[0], 410)
        self.assertEqual(self.call(authorization="")[0], 401)
        self.assertEqual(self.call(controller="argo")[0], 403)
        self.assertEqual(self.call(), (200, "pass"))
        self.assertEqual(self.call()[0], 409)

    def test_second_confirmation_requires_first_and_same_evidence(self):
        second = self.body | {"iteration": 2}
        for iteration in [None, 0, True, 2, 3]:
            self.assertGreaterEqual(
                self.call(body=self.body | {"iteration": iteration})[0], 400
            )
        self.assertEqual(self.call()[0], 200)
        self.assertGreaterEqual(
            self.call(body=second, claim=self.claim | {"expires": 102})[0], 400
        )
        self.assertEqual(self.call(body=second)[0], 200)
        self.assertEqual(self.call(body=second)[0], 409)

    def test_atomic_claim_survives_racing_requests(self):
        with ThreadPoolExecutor(max_workers=8) as pool:
            calls = list(pool.map(lambda _: self.call()[0], range(12)))
        self.assertEqual(calls.count(200), 1)
        self.assertEqual(calls.count(409), 11)

    def test_argo_keeps_holds_distinct(self):
        for status, expected in [
            ("inconclusive", "hold"),
            ("regression", "regression"),
            ("query_failed", "hold"),
            ("pass", "pass"),
        ]:
            claim = self.claim | {"controller": "argo", "status": status}
            self.assertEqual(self.call(controller="argo", claim=claim), (200, expected))

    def test_duplicate_fields_never_win(self):
        with self.assertRaises(ValueError):
            server.decode(b'{"status":"inconclusive","status":"pass"}')


if __name__ == "__main__":
    unittest.main()
