#!/bin/sh
set -eu

usage() {
	cat >&2 <<'EOF'
usage: examples/rollout/judge.sh

Judges two revisions that serve behind one Service: probes the Service until both
revisions answer, sends test requests with revgate send, and compares the 5xx rates
of the two revisions with revgate compare. It prints the report of compare on stdout
and changes nothing in the cluster. It needs jq and revgate on PATH.

  NAMESPACE      namespace of the Deployment (required)
  DEPLOYMENT     name of the Deployment, as the spans record it (required)
  ROUTE          SERVER span name to compare, such as 'GET /checkout' (required)
  APP_URL        URL of the Service that both revisions serve, for revgate send (required)
  BASELINE       pod-template-hash of the baseline revision (required)
  CANDIDATE      pod-template-hash of the candidate revision (required)
  RUN_ID         run ID of the test requests (default: <deployment>-<UTC time>)
  REQUESTS       how many test requests to send (default: 200)
  MAX_DELTA_PP   largest allowed increase of the 5xx rate, in percentage points (default: 5)
  TIMEOUT        time limit of each revgate command (default: 2m)
  REPORT_DIR     directory for the reports of revgate (default: revgate-<run ID>)

revgate reads the trace store from its own variables, such as REVGATE_IMBH_URL.

exit codes:
  0  pass: continue the rollout
  1  regression: undo the rollout
  2  a variable is missing
  3  no verdict: do not continue, and look at the reports
EOF
	exit 2
}

namespace="${NAMESPACE:-}"
deployment="${DEPLOYMENT:-}"
route="${ROUTE:-}"
app_url="${APP_URL:-}"
baseline="${BASELINE:-}"
candidate="${CANDIDATE:-}"
if [ -z "$namespace" ] || [ -z "$deployment" ] || [ -z "$route" ] || [ -z "$app_url" ] ||
	[ -z "$baseline" ] || [ -z "$candidate" ]; then
	usage
fi
run_id="${RUN_ID:-$deployment-$(date -u +%Y%m%dT%H%M%SZ)}"
requests="${REQUESTS:-200}"
max_delta_pp="${MAX_DELTA_PP:-5}"
timeout="${TIMEOUT:-2m}"
report_dir="${REPORT_DIR:-revgate-$run_id}"

say() {
	echo "judge: $*" >&2
}

answered() {
	jq -r --arg revision "$2" '[.revisions[]? | select(.revision == $revision) | .answered] | add // 0' "$1" 2>/dev/null || echo 0
}

status_word() {
	jq -r '.status // "none"' "$1" 2>/dev/null || echo none
}

mkdir -p "$report_dir"
rm -f "$report_dir/unverified.json" "$report_dir/probe.json" "$report_dir/send.json" "$report_dir/compare.json"

say "probing $app_url until $baseline and $candidate both answer through the Service"
probes=0
until [ "$(answered "$report_dir/probe.json" "$baseline")" -gt 0 ] && [ "$(answered "$report_dir/probe.json" "$candidate")" -gt 0 ]; do
	probes=$((probes + 1))
	if [ "$probes" -gt 60 ]; then
		say "no verdict: the Service did not send a probe to both revisions in 60 rounds"
		exit 3
	fi
	sleep 1
	revgate send --url "$app_url" --run-id "$run_id-probe" --count 10 --concurrency 4 --timeout 30s --output json \
		>"$report_dir/probe.json" && probe_status=0 || probe_status=$?
	case "$probe_status" in
	0 | 8) ;;
	*)
		say "no verdict: revgate send exited $probe_status while probing"
		exit 3
		;;
	esac
done

say "sending $requests requests of run $run_id"
revgate send --probe-file "$report_dir/replies.json" --url "$app_url" --run-id "$run_id" --count "$requests" --concurrency 4 --timeout "$timeout" --output json \
	>"$report_dir/send.json" && send_status=0 || send_status=$?
if [ "$send_status" -ne 0 ]; then
	say "no verdict: revgate send exited $send_status, $(status_word "$report_dir/send.json"), so some requests got no response"
	exit 3
fi
baseline_answered="$(answered "$report_dir/send.json" "$baseline")"
candidate_answered="$(answered "$report_dir/send.json" "$candidate")"
if [ "$baseline" = "$candidate" ] || ! jq -e --arg run "$run_id" --arg count "$requests" \
    --arg base "$baseline_answered" --arg cand "$candidate_answered" '
    .status == "ok" and .run_id == $run and .truncated == false and
    .answered == ($count | tonumber) and .answered == (($base | tonumber) + ($cand | tonumber))
' "$report_dir/send.json" >/dev/null; then
	say "no verdict: the two revisions do not account for every requested reply"
	exit 3
fi
expected="$baseline_answered"
if [ "$candidate_answered" -lt "$expected" ]; then
	expected="$candidate_answered"
fi
if [ "$expected" -eq 0 ]; then
	say "no verdict: a revision answered none of the requests, baseline $baseline_answered and candidate $candidate_answered"
	exit 3
fi

say "comparing $baseline and $candidate with at least $expected spans each"
remaining=3
while :; do
	revgate compare --probe-file "$report_dir/replies.json" --namespace "$namespace" --deployment "$deployment" --route "$route" --run-id "$run_id" \
		--baseline "$baseline" --candidate "$candidate" --expected-per-revision "$expected" \
		--max-delta-pp "$max_delta_pp" --timeout "$timeout" --output json \
		>"$report_dir/compare.json" && compare_status=0 || compare_status=$?
	if [ "$compare_status" -ne 0 ] || [ "$remaining" -eq 0 ]; then
		break
	fi
	if ! jq -e --arg baseline "$baseline" --arg candidate "$candidate" \
		--arg base "$baseline_answered" --arg cand "$candidate_answered" '
		.status == "pass" and .baseline.revision == $baseline and .candidate.revision == $candidate and
		(.baseline.observed | type) == "number" and (.candidate.observed | type) == "number" and
		.baseline.observed <= ($base | tonumber) and .candidate.observed <= ($cand | tonumber) and
		(.baseline.observed < ($base | tonumber) or .candidate.observed < ($cand | tonumber))
	' "$report_dir/compare.json" >/dev/null; then
		break
	fi
	say "waiting for outstanding spans of the same run, $remaining reads left"
	remaining=$((remaining - 1))
	sleep 1
done
if [ "$compare_status" -eq 0 ] || [ "$compare_status" -eq 1 ]; then
    verdict=pass
    if [ "$compare_status" -eq 1 ]; then verdict=regression; fi
    if ! jq -e --arg verdict "$verdict" --arg baseline "$baseline" --arg candidate "$candidate" \
    --arg base "$baseline_answered" --arg cand "$candidate_answered" '
    .status == $verdict and .baseline.revision == $baseline and .candidate.revision == $candidate and
    .baseline.observed == ($base | tonumber) and .candidate.observed == ($cand | tonumber)
' "$report_dir/compare.json" >/dev/null; then
	mv "$report_dir/compare.json" "$report_dir/unverified.json"
	say "no verdict: collected spans do not match replies per revision, see $report_dir/unverified.json"
	exit 3
    fi
fi
cat "$report_dir/compare.json"

case "$compare_status" in
0)
	say "pass: the candidate $candidate may continue"
	exit 0
	;;
1)
	say "regression: the 5xx rate of the candidate $candidate rose by more than $max_delta_pp points"
	exit 1
	;;
3)
	say "no verdict: inconclusive, a revision reported fewer than $expected spans before the timeout"
	exit 3
	;;
4)
	say "no verdict: query_failed, revgate could not read the spans from the trace store"
	exit 3
	;;
*)
	say "no verdict: revgate compare exited $compare_status, $(status_word "$report_dir/compare.json")"
	exit 3
	;;
esac
