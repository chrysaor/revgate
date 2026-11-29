#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

if [ "$#" -ne 1 ]; then
	echo "usage: scripts/tests-since.sh <tag or commit>" >&2
	exit 2
fi
base="$1"
git rev-parse --verify --quiet "$base^{commit}" >/dev/null || {
	echo "tests-since: $base is not a commit" >&2
	exit 2
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

sources() {
	git ls-tree -r --name-only "$1" -- src tests examples/checkout/src | grep '\.rs$' || true
}

scripts() {
	git ls-tree -r --name-only "$1" -- scripts/verify scripts/verify-kind || true
}

tests_at() {
	sources "$1" | while read -r file; do
		git show "$1:$file" | awk -v file="$file" '
			/^[[:space:]]*#\[test\]/ { armed = 1; next }
			armed && /^[[:space:]]*fn [a-z0-9_]+/ {
				name = $0
				sub(/^[[:space:]]*fn /, "", name)
				sub(/[^a-z0-9_].*$/, "", name)
				print file "::" name
				armed = 0
				next
			}
			armed && !/^[[:space:]]*(#\[|$)/ { armed = 0 }
		'
	done | sort
}

journeys_at() {
	scripts "$1" | while read -r file; do
		git show "$1:$file" |
			grep -oE '(journey|text_[a-z]+|checked_[a-z]+|record) [a-z0-9]+(-[a-z0-9]+)+|id=[a-z0-9]+(-[a-z0-9]+)+|PASS  [a-z0-9]+(-[a-z0-9]+)+' |
			sed -E "s|^[^ =]+[ =]+|$file::|"
	done | sort -u
}

tests_at "$base" >"$work/tests.old"
tests_at HEAD >"$work/tests.new"
journeys_at "$base" >"$work/journeys.old"
journeys_at HEAD >"$work/journeys.new"

section() {
	echo "## $1 ($(wc -l <"$2" | tr -d ' '))"
	cat "$2"
	echo
}

comm -13 "$work/tests.old" "$work/tests.new" >"$work/tests.added"
comm -23 "$work/tests.old" "$work/tests.new" >"$work/tests.removed"
comm -13 "$work/journeys.old" "$work/journeys.new" >"$work/journeys.added"
comm -23 "$work/journeys.old" "$work/journeys.new" >"$work/journeys.removed"

section "Tests added since $base" "$work/tests.added"
section "Tests removed or renamed since $base" "$work/tests.removed"
section "Journeys added since $base" "$work/journeys.added"
section "Journeys removed or renamed since $base" "$work/journeys.removed"

echo "## Changes to the mutant exclusions"
git diff "$base" HEAD -- .cargo/mutants.toml
echo
echo "## Test files with changed lines"
git diff --stat "$base" HEAD -- tests src scripts/verify scripts/verify-kind scripts/send-spans.py \
	scripts/kind-traffic.py examples/checkout/src
