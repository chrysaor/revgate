#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

fail=0

report() {
	if [ -n "$2" ]; then
		echo "$1"
		echo "$2"
		fail=1
	fi
}

report "comments in src/ and examples/checkout/src/ (only /// and //! documentation is allowed):" \
	"$(grep -rnE '^[[:space:]]*//([^/!]|$)|/\*' src examples/checkout/src report/src || true)"
report "a documentation comment that excuses the code (fix the code, or state the fact):" \
	"$(grep -rniE '^[[:space:]]*//[/!].*(todo|fixme|xxx|hack|workaround|work around|for now|temporar|should be (fine|ok|okay|safe|enough)|probably|hopefully|ideally|in the future|eventually|not ideal|good enough|quick fix|just in case|for simplicity|best effort)' src examples/checkout/src report/src || true)"
report "comments in examples/spring-boot:" \
	"$(grep -rnE '^[[:space:]]*//|/\*' examples/spring-boot/src examples/spring-boot/*.kts || true)"
report "comments in tests/:" \
	"$(grep -rnE '^[[:space:]]*//|/\*' tests report/tests --include='*.rs' || true)"
report "comments in scripts and configuration:" \
	"$(grep -nE '^[[:space:]]*#([^!]|$)|[[:space:]]#[[:space:]]' \
		scripts/*.sh scripts/*.py scripts/verify scripts/verify-kind Cargo.toml report/Cargo.toml deny.toml .cargo/mutants.toml \
		examples/checkout/Cargo.toml examples/checkout/Dockerfile examples/checkout/.dockerignore deploy/kind/*.yaml \
		examples/spring-boot/Dockerfile examples/spring-boot/.dockerignore examples/spring-boot/.gitignore \
		examples/spring-boot/collector.yaml examples/rollout/*.sh examples/rollout/*.yaml examples/rollout/argo-rollouts/*.yaml \
		examples/rollout/argo-rollouts/Dockerfile .dockerignore \
		.github/workflows/*.yml .github/dependabot.yml .github/ISSUE_TEMPLATE/*.yml \
		action.yml action/*.sh action/*.py || true)"

[ "$fail" -eq 0 ] && echo "no comments: PASS"
exit "$fail"
