#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

image="${IMBH_IMAGE:-ghcr.io/moriyoshi/imbh:0.9.0}"
port="${IMBH_PORT:-14319}"
name="rollout-check-verify-$$"
url="http://127.0.0.1:$port"

cargo build --quiet --locked
bin=target/debug/rollout-check

docker run --detach --rm --name "$name" --publish "127.0.0.1:$port:4318" "$image" >/dev/null
trap 'docker rm --force "$name" >/dev/null 2>&1' EXIT

tries=0
until curl --silent --fail "$url/health" >/dev/null; do
	tries=$((tries + 1))
	if [ "$tries" -gt 60 ]; then
		echo "imbhd did not become healthy at $url"
		exit 1
	fi
	sleep 0.5
done

python3 -I scripts/send-spans.py "$url" verify-pass aaaaaaaaaa:100:0 bbbbbbbbbb:100:0 >/dev/null
python3 -I scripts/send-spans.py "$url" verify-regression aaaaaaaaaa:100:0 bbbbbbbbbb:100:10 >/dev/null
python3 -I scripts/send-spans.py "$url" verify-short aaaaaaaaaa:100:0 bbbbbbbbbb:80:0 >/dev/null

fail=0

check() {
	label="$1"
	want_code="$2"
	want_text="$3"
	shift 3
	set +e
	out="$("$bin" compare --imbh-url "$url" --namespace demo --deployment checkout \
		--baseline aaaaaaaaaa --candidate bbbbbbbbbb \
		--expected-per-revision 100 --max-delta-pp 5 --timeout 3s "$@" 2>/dev/null)"
	code=$?
	set -e
	if [ "$code" -eq "$want_code" ] && printf '%s' "$out" | grep --quiet --fixed-strings -- "$want_text"; then
		echo "$label: PASS"
	else
		echo "$label: FAIL (exit $code, want $want_code and $want_text)"
		echo "$out"
		fail=1
	fi
}

check "pass" 0 '"status":"pass"' --run-id verify-pass --route 'GET /checkout'
check "regression counts each resent span once" 1 '"candidate":{"revision":"bbbbbbbbbb","observed":100,"http_5xx":10},"delta_pp":10.0' \
	--run-id verify-regression --route 'GET /checkout'
check "inconclusive" 3 '"candidate":{"revision":"bbbbbbbbbb","observed":80,"http_5xx":0}' --run-id verify-short --route 'GET /checkout'
check "a quote in the route stays inside the SQL literal" 3 '"observed":0' --run-id verify-pass --route "GET /o'brien"
check "another run does not leak in" 3 '"observed":0' --run-id verify-none --route 'GET /checkout'

[ "$fail" -eq 0 ] && echo "verify imbh ($image): PASS"
exit "$fail"
