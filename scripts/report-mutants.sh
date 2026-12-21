#!/bin/sh
set -eu

cd "$(dirname -- "$0")/../report"

version=27.1.0
installed="$(cargo mutants --version 2>/dev/null || true)"
if [ "$installed" != "cargo-mutants $version" ]; then
	echo "scripts/report-mutants.sh needs cargo-mutants $version, found: ${installed:-none}"
	echo "install it with: cargo install cargo-mutants --version $version --locked"
	exit 1
fi

exec cargo mutants --minimum-test-timeout 30 --jobs 2 "$@"
