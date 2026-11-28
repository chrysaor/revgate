#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

cargo fmt --check
scripts/check-no-comments.sh
scripts/check-architecture.sh
cargo clippy --all-targets --locked -- --deny warnings
cargo test --locked
