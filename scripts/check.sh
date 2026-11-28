#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

cargo fmt --check
scripts/check-no-comments.sh
scripts/check-architecture.sh
cargo clippy --all-targets --locked -- --deny warnings
cargo test --locked
cargo fmt --check --manifest-path examples/checkout/Cargo.toml
cargo clippy --all-targets --locked --manifest-path examples/checkout/Cargo.toml -- --deny warnings
cargo test --locked --manifest-path examples/checkout/Cargo.toml
