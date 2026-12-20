#!/bin/sh
set -eu

base="${1:-}"
if [ -z "$base" ]; then
	echo "code=true"
	exit 0
fi

files="$(git diff --name-only "$base"...HEAD)"
docs_only='^(.*\.md|docs/.*|assets/logo\.svg|\.claude/.*|LICENSE-[A-Z]+|\.github/ISSUE_TEMPLATE/.*|\.github/dependabot\.yml)$'
if printf '%s\n' "$files" | grep -Evq "$docs_only"; then echo "code=true"; else echo "code=false"; fi
