#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

version=27.1.0
installed="$(cargo mutants --version 2>/dev/null || true)"
if [ "$installed" != "cargo-mutants $version" ]; then
	echo "scripts/mutants.sh needs cargo-mutants $version, found: ${installed:-none}"
	echo "install it with: cargo install cargo-mutants --version $version --locked"
	exit 1
fi

PROPTEST_RNG_SEED="${PROPTEST_RNG_SEED:-20261129}"
export PROPTEST_RNG_SEED

exec cargo mutants --minimum-test-timeout 240 "$@"
