#!/bin/sh
set -eu
case "$POLICY" in
*'
'*|'') exit 2 ;;
esac
printf '%s\n%s\n' "$POLICY" "$EVIDENCE" | "$BINARY" policy --evaluate
