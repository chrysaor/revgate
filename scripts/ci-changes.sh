#!/bin/sh
set -eu

base="${1:-}"
if [ -z "$base" ]; then
	echo "code=true"
	echo "rust=true"
	exit 0
fi

files="$(git diff --name-only "$base"...HEAD)"
matches() {
	if printf '%s\n' "$files" | grep -Eq "$1"; then echo true; else echo false; fi
}

docs_only='^(.*\.md|docs/.*|\.claude/.*|LICENSE-[A-Z]+|\.github/ISSUE_TEMPLATE/.*|\.github/dependabot\.yml)$'
if printf '%s\n' "$files" | grep -Evq "$docs_only"; then echo "code=true"; else echo "code=false"; fi
echo "rust=$(matches '^(src/|tests/|schema/|Cargo\.(toml|lock)$|\.cargo/|scripts/mutants\.sh$|scripts/ci-install\.sh$|\.github/workflows/ci\.yml$)')"
