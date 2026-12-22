import json
import statistics
import subprocess
import sys
import time
import unittest

EXPECTED = ["a", "b", "c"]


def loki(entries, limit):
    if len(entries) >= limit:
        return "cap"
    ids = [row[1] for row in entries]
    if len(set(ids)) != len(ids):
        return "duplicate"
    return "diagnostic" if sorted(ids) == EXPECTED else "missing"


def elastic(pages):
    if len(pages) > 4:
        return "cap"
    cursor = None
    ids = []
    for page in pages:
        if (
            page.get("error")
            or not page.get("pit")
            or page.get("failed") != 0
            or page.get("timeout") is not False
        ):
            return "partial"
        if len(page["hits"]) > 2:
            return "cap"
        for hit in page["hits"]:
            if cursor and hit <= cursor:
                return "cursor"
            cursor = hit
            ids.append(hit[1])
    return (
        "diagnostic"
        if pages and len(pages[-1]["hits"]) < 2 and sorted(ids) == EXPECTED
        else "truncated"
    )


def traces(backend):
    prefix = "/api/v3/traces/" if backend == "jaeger" else "/api/v2/traces/"
    return [[prefix + key * 32, key * 32] for key in EXPECTED]


def lookup(calls):
    if len(calls) > 3:
        return "cap"
    ids = sorted(trace for path, trace in calls if path.endswith("/" + trace))
    return "diagnostic" if ids == [k * 32 for k in EXPECTED] else "sampled"


def measure():
    for name, items, check in [
        ("loki", [[100, "a"], [100, "b"], [101, "c"]], lambda v: loki(v, 4)),
        (
            "elastic",
            [
                dict(pit="p", failed=0, timeout=False, hits=[[100, "a"], [100, "b"]]),
                dict(pit="q", failed=0, timeout=False, hits=[[101, "c"]]),
            ],
            elastic,
        ),
        ("jaeger", traces("jaeger"), lookup),
        ("tempo", traces("tempo"), lookup),
    ]:
        raw = json.dumps(items, separators=(",", ":")).encode()
        samples = []
        for _ in range(11):
            start = time.perf_counter_ns()
            for _ in range(10000):
                if check(json.loads(raw)) != "diagnostic":
                    raise ValueError(name)
            samples.append((time.perf_counter_ns() - start) / 1e7)
        print(name, len(raw), round(statistics.median(samples), 2))


def postgres():
    image = "postgres:18.7-alpine3.24@sha256:ac1095d3d8f13389d89c7e136adc59e9052b550bb5be1cd5f32348e81502a35a"
    cid = subprocess.check_output(
        [
            "docker",
            "run",
            "-d",
            "--rm",
            "--network=none",
            "--tmpfs",
            "/var/lib/postgresql",
            "-e",
            "POSTGRES_HOST_AUTH_METHOD=trust",
            image,
        ],
        text=True,
    ).strip()
    try:

        def sql(command, role="postgres", success=True):
            result = subprocess.run(
                [
                    "docker",
                    "exec",
                    "-i",
                    cid,
                    "psql",
                    "-XqAt",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    role,
                    "postgres",
                ],
                input=command,
                text=True,
                capture_output=True,
                timeout=15,
            )
            if success and result.returncode != 0:
                raise RuntimeError(result.stderr)
            if not success and "permission denied" not in result.stderr:
                raise RuntimeError("expected permission denial")
            return result.stdout.strip()

        for _ in range(60):
            if (
                subprocess.run(
                    [
                        "docker",
                        "exec",
                        cid,
                        "pg_isready",
                        "-h",
                        "127.0.0.1",
                        "-U",
                        "postgres",
                    ],
                    capture_output=True,
                    timeout=5,
                ).returncode
                == 0
            ):
                break
            time.sleep(1)
        sql("""CREATE ROLE producer LOGIN;
        CREATE TABLE fixture(id integer primary key, rev text, code integer);
        INSERT INTO fixture SELECT i,'green',200 FROM generate_series(1,300) i;
        CREATE VIEW evidence AS SELECT id,rev,code FROM fixture;
        GRANT SELECT ON evidence TO producer;""")
        sql("SELECT * FROM fixture", "producer", False)
        sql("DELETE FROM evidence WHERE false", "producer", False)
        start = time.perf_counter()
        result = sql(
            """BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
        SET LOCAL statement_timeout='2s';
        PREPARE read_view(text,integer) AS SELECT count(*) FROM (SELECT id FROM evidence WHERE rev=$1 ORDER BY id LIMIT $2) rows;
        EXECUTE read_view('green',301);
        EXECUTE read_view('green'' OR true --',301);
        EXECUTE read_view('green',101);
        \\! psql -Xq -U postgres -d postgres -c "INSERT INTO fixture VALUES (301,'green',503)"
        EXECUTE read_view('green',301);
        COMMIT;
        EXECUTE read_view('green',301);
        """,
            "producer",
        )
        if result.splitlines() != ["300", "0", "101", "300", "301"]:
            raise ValueError(result)
        print(
            "postgres",
            result.splitlines(),
            round((time.perf_counter() - start) * 1000, 1),
            "ms",
        )
    finally:
        subprocess.run(["docker", "stop", "-t", "2", cid], check=True, timeout=20)


class Study(unittest.TestCase):
    def test_loki(self):
        entries = [[100, "a"], [100, "b"], [101, "c"]]
        self.assertEqual(loki(entries, 4), "diagnostic")
        self.assertEqual(loki(entries, 3), "cap")
        self.assertEqual(loki(entries[:1], 1), "cap")
        self.assertEqual(loki(entries[1:], 4), "missing")
        self.assertEqual(loki([entries[0], entries[0], entries[2]], 4), "duplicate")

    def test_elastic(self):
        pages = [
            dict(pit="p", failed=0, timeout=False, hits=[[100, "a"], [100, "b"]]),
            dict(pit="q", failed=0, timeout=False, hits=[[101, "c"]]),
        ]
        self.assertEqual(elastic(pages), "diagnostic")
        self.assertEqual(elastic(pages[:1]), "truncated")
        for override in [
            dict(failed=1),
            dict(timeout=True),
            dict(pit=None),
            dict(error="expired"),
            dict(hits=[[100, "b"]]),
            dict(hits=[[99, "c"]]),
        ]:
            self.assertNotEqual(elastic([pages[0], pages[1] | override]), "diagnostic")
        self.assertEqual(elastic([pages[0]] * 5), "cap")

    def test_trace_lookup(self):
        for backend in ("jaeger", "tempo"):
            calls = traces(backend)
            self.assertEqual(lookup(calls), "diagnostic")
            self.assertEqual(lookup(calls[:-1]), "sampled")
            self.assertEqual(lookup([calls[0], calls[0], calls[2]]), "sampled")
            self.assertEqual(lookup(calls + [calls[0]]), "cap")


if __name__ == "__main__":
    if sys.argv[1:] == ["--measure"]:
        measure()
        postgres()
    else:
        unittest.main()
