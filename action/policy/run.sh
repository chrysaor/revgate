#!/bin/sh
set -eu
case "$POLICY" in
*'
'*|'') exit 2 ;;
esac
exec python3 -I "$(dirname "$0")/verify.py"
