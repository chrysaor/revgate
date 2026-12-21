#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."
cmp LICENSE-MIT report/LICENSE-MIT
cmp LICENSE-APACHE report/LICENSE-APACHE
cmp schema/compare.v1.json report/compare.v1.json
cmp assets/logo.svg report/src/logo.svg
cargo fmt --manifest-path report/Cargo.toml --check
cargo clippy --manifest-path report/Cargo.toml --locked --all-targets -- --deny warnings
cargo clippy --locked --manifest-path report/Cargo.toml --bins -- --deny warnings --deny clippy::too_many_lines --deny clippy::cognitive_complexity
cargo test --manifest-path report/Cargo.toml --locked
files=$(cargo package --locked --allow-dirty --list)
if printf '%s\n' "$files" | grep -E '^(report/|examples/rollout_report|assets/|tests/prometheus.rs)|[.](html|css|svg)$'; then
    echo "Unexpected report files in the gate archive" >&2
    exit 1
fi
