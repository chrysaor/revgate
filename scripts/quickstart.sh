#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
work="$(mktemp -d)"
trap 'rm -f "$work/regression" "$work/short" "$work/interrupted"; rmdir "$work"' EXIT
plan=examples/pipeline/plan.json
events=examples/pipeline/events.ndjson
sed '/"revision":"green","seq":2/s/"status":200/"status":503/' "$events" >"$work/regression"
sed 's/"floor": 2/"floor": 3/' "$plan" >"$work/short"
sed '$d' "$events" >"$work/interrupted"

target="${CARGO_TARGET_DIR:-target}"
cargo build --quiet --locked --target-dir "$target" --example pipeline
run_case() {
	result=0
	report="$(REVGATE_PLAN="$2" REVGATE_INPUT="$3" "$target/debug/examples/pipeline")" || result=$?
	printf '%s (exit %s) | %s\n' "$1" "$result" "$report"
	if [ "$result" -ne "$4" ] || [ -z "$report" ]; then
		echo "Unexpected result for $1" >&2
		exit 1
	fi
}

run_case complete "$plan" "$events" 0
run_case regression "$plan" "$work/regression" 1
run_case short "$work/short" "$events" 3
run_case interrupted "$plan" "$work/interrupted" 3
