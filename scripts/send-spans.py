import struct, sys, time, urllib.request, hashlib

def varint(n):
    out = b""
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out += bytes([b | 0x80])
        else:
            return out + bytes([b])

def ld(field, payload):
    return varint(field << 3 | 2) + varint(len(payload)) + payload

def vi(field, n):
    return varint(field << 3) + varint(n)

def f64(field, n):
    return varint(field << 3 | 1) + struct.pack("<Q", n)

def kv(key, value):
    if isinstance(value, int):
        any_value = vi(3, value)
    else:
        any_value = ld(1, value.encode())
    return ld(1, key.encode()) + ld(2, any_value)

def span(seed, name, kind, attrs, now):
    digest = hashlib.sha256(seed.encode()).digest()
    body = ld(1, digest[:16]) + ld(2, digest[16:24]) + ld(5, name.encode()) + vi(6, kind)
    body += f64(7, now) + f64(8, now + 1_000_000)
    for key, value in attrs.items():
        body += ld(9, kv(key, value))
    return body, digest[:16].hex()

def request(resource_attrs, spans):
    resource = b"".join(ld(1, kv(k, v)) for k, v in resource_attrs.items())
    scope_spans = ld(1, ld(1, b"probe")) + b"".join(ld(2, s) for s in spans)
    return ld(1, ld(1, resource) + ld(2, scope_spans))

def post(url, body):
    req = urllib.request.Request(url + "/v1/traces", data=body, headers={"Content-Type": "application/x-protobuf"})
    with urllib.request.urlopen(req) as response:
        return response.status

url, run_id = sys.argv[1], sys.argv[2]
plan = {}
for item in sys.argv[3:]:
    revision, count, failures = item.split(":")
    plan[revision] = (int(count), int(failures))
now = time.time_ns()
SERVER, CLIENT = 2, 3
for revision, (count, failures) in plan.items():
    resource = {
        "service.name": "checkout",
        "service.version": "1.4.2",
        "k8s.namespace.name": "demo",
        "k8s.deployment.name": "checkout",
        "k8s.pod.label.pod-template-hash": revision,
    }
    spans, failed = [], []
    for i in range(count):
        status = 500 if i < failures else 200
        body, trace_id = span(f"{run_id}/{revision}/{i}", "GET /checkout", SERVER,
                              {"rollout_check.run_id": run_id, "http.response.status_code": status, "http.request.method": "GET"}, now + i)
        spans.append(body)
        if status == 500:
            failed.append(trace_id)
    noise = [
        span(f"{run_id}/{revision}/client", "GET /checkout", CLIENT, {"rollout_check.run_id": run_id, "http.response.status_code": 500}, now)[0],
        span(f"{run_id}/{revision}/other-route", "GET /health", SERVER, {"rollout_check.run_id": run_id, "http.response.status_code": 500}, now)[0],
        span(f"{run_id}/{revision}/other-run", "GET /checkout", SERVER, {"rollout_check.run_id": run_id + "-other", "http.response.status_code": 500}, now)[0],
    ]
    print(revision, "sent", post(url, request(resource, spans + noise)), "resend", post(url, request(resource, spans[:20])), "failed", sorted(failed)[:3])
