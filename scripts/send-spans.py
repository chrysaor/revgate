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

def encode_span(trace_id, span_id, parent_span_id, name, kind, attrs, start, end):
    body = ld(1, trace_id) + ld(2, span_id)
    if parent_span_id:
        body += ld(4, parent_span_id)
    body += ld(5, name.encode()) + vi(6, kind) + f64(7, start) + f64(8, end)
    for key, value in attrs.items():
        body += ld(9, kv(key, value))
    return body

def span(seed, name, kind, attrs, now):
    digest = hashlib.sha256(seed.encode()).digest()
    return encode_span(digest[:16], digest[16:24], b"", name, kind, attrs, now, now + 1_000_000), digest[:16].hex()

def request(resource_attrs, spans, scope="probe"):
    resource = b"".join(ld(1, kv(k, v)) for k, v in resource_attrs.items())
    scope_spans = ld(1, ld(1, scope.encode())) + b"".join(ld(2, s) for s in spans)
    return ld(1, ld(1, resource) + ld(2, scope_spans))

def post(url, body):
    req = urllib.request.Request(url + "/v1/traces", data=body, headers={"Content-Type": "application/x-protobuf"})
    with urllib.request.urlopen(req) as response:
        return response.status

def main():
    args = sys.argv[1:]
    deployment = "checkout"
    if len(args) > 2 and args[1] == "--deployment":
        deployment = args[2]
        del args[1:3]
    url, run_id = args[0], args[1]
    plan = {}
    for item in args[2:]:
        revision, count, failures, *mode = item.split(":")
        plan[revision] = (int(count), int(failures), mode[0] if mode else "number")
    now = time.time_ns()
    SERVER, CLIENT = 2, 3
    for revision, (count, failures, mode) in plan.items():
        resource = {
            "service.name": "checkout",
            "service.version": "1.4.2",
            "k8s.namespace.name": "demo",
            "k8s.deployment.name": deployment,
            "k8s.pod.label.pod-template-hash": revision,
        }
        if mode == "no-hash":
            del resource["k8s.pod.label.pod-template-hash"]
        spans, failed, resent = [], [], []
        for i in range(count):
            status = 500 if i < failures else 200
            first = {"not-a-number": "five hundred", "nan-status": "NaN"}
            recorded = str(status) if mode == "text" else first[mode] if mode in first and i == 0 else status
            attrs = {"revgate.run_id": run_id, "http.response.status_code": recorded, "http.request.method": "GET"}
            if i == 0 and mode == "no-run-id":
                del attrs["revgate.run_id"]
            if i == 0 and mode == "no-status":
                del attrs["http.response.status_code"]
            name = "GET" if i == 0 and mode == "no-route" else "GET /checkout"
            body, trace_id = span(f"{run_id}/{revision}/{i}", name, SERVER, attrs, now + i)
            spans.append(body)
            if i < 20:
                if mode == "conflict" and i == 0:
                    attrs = dict(attrs, **{"http.response.status_code": 700 - status})
                resent.append(span(f"{run_id}/{revision}/{i}", name, SERVER, attrs, now + i)[0])
            if status == 500:
                failed.append(trace_id)
        noise = [
            span(f"{run_id}/{revision}/client", "GET /checkout", CLIENT, {"revgate.run_id": run_id, "http.response.status_code": 500}, now)[0],
            span(f"{run_id}/{revision}/other-route", "GET /health", SERVER, {"revgate.run_id": run_id, "http.response.status_code": 500}, now)[0],
            span(f"{run_id}/{revision}/other-run", "GET /checkout", SERVER, {"revgate.run_id": run_id + "-other", "http.response.status_code": 500}, now)[0],
        ]
        print(revision, "sent", post(url, request(resource, spans + noise)), "resend", post(url, request(resource, resent)), "failed", sorted(failed)[:3])

if __name__ == "__main__":
    main()
