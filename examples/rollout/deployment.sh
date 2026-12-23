#!/bin/sh
set -eu

usage() {
	cat >&2 <<'EOF'
usage: examples/rollout/deployment.sh <kubectl arguments that change the Pod template>

Holds the baseline and the candidate revision of a Deployment behind its Service,
judges them with judge.sh, which sits next to this script, and then resumes the
rollout on a pass, undoes it on a regression, and leaves it paused on any other
result. It prints the report of revgate compare on stdout. It needs kubectl, jq,
and revgate on PATH.

  NAMESPACE      namespace of the Deployment (required)
  DEPLOYMENT     name of the Deployment (required)
  ROUTE          SERVER span name to compare, such as 'GET /checkout' (required)
  APP_URL        URL of the Service that both revisions serve, for revgate send (required)
  RUN_ID         run ID of the test requests (default: <deployment>-<UTC time>)
  REQUESTS       how many test requests to send (default: 500)
  EXPECTED_PER_REVISION  minimum replies and matching spans on each side (default: 100)
  STRICT          require fixed-look confidence support (true or false, default: false)
  MAX_DELTA_PP   largest allowed increase of the 5xx rate, in percentage points (default: 5)
  TIMEOUT        time limit of each revgate command (default: 2m)
  REPORT_DIR     directory for the reports of revgate (default: revgate-<run ID>)

revgate reads the trace store from its own variables, such as REVGATE_IMBH_URL.

exit codes:
  0  pass: the rollout was resumed and finished
  1  regression: the rollout was undone to the baseline and finished
  2  a variable or the change is missing, and nothing was touched
  3  no verdict: the rollout is paused for a person, or a decided rollout did not finish

example:
  NAMESPACE=demo DEPLOYMENT=checkout ROUTE='GET /checkout' APP_URL='http://127.0.0.1:8080/checkout?i=5' \
    examples/rollout/deployment.sh set image deployment/checkout checkout=registry.example/checkout:1.2.0
EOF
	exit 2
}

namespace="${NAMESPACE:-}"
deployment="${DEPLOYMENT:-}"
if [ "$#" -eq 0 ] || [ -z "$namespace" ] || [ -z "$deployment" ] || [ -z "${ROUTE:-}" ] || [ -z "${APP_URL:-}" ]; then
	usage
fi
RUN_ID="${RUN_ID:-$deployment-$(date -u +%Y%m%dT%H%M%SZ)}"
REPORT_DIR="${REPORT_DIR:-revgate-$RUN_ID}"
export RUN_ID REPORT_DIR
report_dir="$REPORT_DIR"
judge="$(dirname -- "$0")/judge.sh"
"$judge" --check-config
hold_seconds=3600
wait_seconds=300

say() {
	echo "rollout: $*" >&2
}

kube() {
	kubectl --namespace "$namespace" "$@"
}

replica_sets() {
	kube get replicasets --output json | jq -r --arg deployment "$deployment" '
		.items[]
		| select(any(.metadata.ownerReferences[]?; .kind == "Deployment" and .name == $deployment))
		| [.metadata.labels["pod-template-hash"], .metadata.annotations["deployment.kubernetes.io/revision"], (.status.readyReplicas // 0)]
		| @tsv'
}

serving_hash() {
	revision="$(kube get deployment "$deployment" --output jsonpath='{.metadata.annotations.deployment\.kubernetes\.io/revision}')"
	replica_sets | awk -v want="$revision" '$2 == want { print $1 }'
}

revision_of() {
	replica_sets | awk -v want="$1" '$1 == want { print $2 }'
}

ready_pods() {
	replica_sets | awk -v want="$1" '$1 == want { print $3 }'
}

report_status() {
	jq -r '.status // "none"' "$report_dir/compare.json" 2>/dev/null || echo none
}

timing_patch() {
	printf '{"spec":{"minReadySeconds":%s,"progressDeadlineSeconds":%s}}' "$1" "$2"
}

outcome=none
changed=no
baseline=""
candidate=""

finish() {
	status="$?"
	set +e
	if [ "$outcome" != none ]; then
		exit "$status"
	fi
	if [ "$changed" = yes ]; then
		if kube patch deployment "$deployment" --type merge \
			--patch "{\"spec\":{\"paused\":true,\"minReadySeconds\":$min_ready,\"progressDeadlineSeconds\":$progress_deadline}}" >/dev/null; then
			say "no verdict: $deployment is paused with baseline $baseline and candidate ${candidate:-none}, and the reports are in $report_dir"
		else
			say "no verdict, and $deployment could not be paused: check it now"
		fi
		say "continue: kubectl --namespace $namespace rollout resume deployment/$deployment"
		say "undo:     kubectl --namespace $namespace rollout resume deployment/$deployment && kubectl --namespace $namespace rollout undo deployment/$deployment --to-revision=$baseline_revision"
	else
		say "no verdict: $deployment was not changed"
	fi
	exit 3
}
trap finish EXIT
trap 'exit 3' INT TERM

if [ "$(kube get deployment "$deployment" --output jsonpath='{.spec.paused}')" = true ]; then
	say "$deployment is paused already: finish that rollout first"
	exit 3
fi
say "waiting until the rollout of $deployment has finished, so that one revision serves"
kube rollout status deployment/"$deployment" --timeout="${wait_seconds}s" >&2
baseline="$(serving_hash)"
baseline_revision="$(revision_of "$baseline")"
min_ready="$(kube get deployment "$deployment" --output jsonpath='{.spec.minReadySeconds}')"
min_ready="${min_ready:-0}"
progress_deadline="$(kube get deployment "$deployment" --output jsonpath='{.spec.progressDeadlineSeconds}')"
say "baseline $baseline, revision $baseline_revision"

say "holding new Pods unavailable for ${hold_seconds}s, so that the rollout stops after its first new Pods"
changed=yes
kube patch deployment "$deployment" --type merge --patch "$(timing_patch "$hold_seconds" "$((hold_seconds + 100))")" >/dev/null
kube "$@" >&2

waited=0
until [ -n "$candidate" ] && [ "$candidate" != "$baseline" ] && [ "$(ready_pods "$candidate")" -gt 0 ]; do
	waited=$((waited + 1))
	if [ "$waited" -gt "$wait_seconds" ]; then
		say "no Pod of a new revision became ready within ${wait_seconds}s"
		exit 3
	fi
	sleep 1
	candidate="$(serving_hash)"
done
kube rollout pause deployment/"$deployment" >&2
say "candidate $candidate has a ready Pod, and the rollout is paused"

BASELINE="$baseline" CANDIDATE="$candidate" "$judge" && verdict=0 || verdict=$?

case "$verdict:$(report_status)" in
0:pass)
	say "pass: resuming the rollout of $candidate"
	kube patch deployment "$deployment" --type merge --patch "$(timing_patch "$min_ready" "$progress_deadline")" >/dev/null
	kube rollout resume deployment/"$deployment" >&2
	outcome=continued
	;;
1:regression)
	say "regression: undoing the rollout to $baseline, revision $baseline_revision"
	kube rollout resume deployment/"$deployment" >&2
	kube rollout undo deployment/"$deployment" --to-revision="$baseline_revision" >&2
	kube patch deployment "$deployment" --type merge --patch "$(timing_patch "$min_ready" "$progress_deadline")" >/dev/null
	outcome=undone
	;;
*)
	say "no verdict: judge.sh exited $verdict, and the report of compare says $(report_status)"
	exit 3
	;;
esac

if ! kube rollout status deployment/"$deployment" --timeout="${wait_seconds}s" >&2; then
	say "the rollout was $outcome but did not finish within ${wait_seconds}s"
	exit 3
fi
say "the rollout was $outcome and finished, and the reports are in $report_dir"
[ "$outcome" = continued ]
