#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export RUNNER_TEMP="$dir"
default=$(awk '/^  version:/{v=1; next} v && /default:/{gsub(/"/,"",$2);print $2;exit}' action.yml)
test -n "$default"
for version in 0.6.0 0.7.0 0.8.0 0.9.0 0.11.0 0.11.1 "$default"; do
    export GITHUB_OUTPUT="$dir/$version"
    if [ ! -f "$GITHUB_OUTPUT" ]; then
        sh action/install.sh https://github.com/chrysaor/revgate/releases/download "$version" '' ''
    fi
done
for version in 0.6.0 0.7.0 0.8.0 0.9.0 0.11.0 0.11.1 "$default" 0.11.1; do
    binary=$(sed -n 's/^binary=//p' "$dir/$version")
    test "$("$binary" --version)" = "revgate $version"
    REVGATE_GOLDEN_BINARY="$binary" cargo test --locked --test golden
    python3 -I scripts/check-action.py --compat "$binary"
    python3 -I scripts/check-compat.py "$binary"
done
