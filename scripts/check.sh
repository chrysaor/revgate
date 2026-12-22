#!/bin/sh
set -eu

cd "$(dirname -- "$0")/.."

cargo fmt --check
scripts/check-no-comments.sh
scripts/check-architecture.sh
scripts/check-report.sh
python3 -I scripts/check-kind.py
python3 -I scripts/check-results.py
python3 -I scripts/check-readers.py
python3 -I scripts/check-mutation-plan.py
cargo clippy --all-targets --locked -- --deny warnings
cargo clippy --locked --all-features --lib --bins -- --deny warnings --deny clippy::too_many_lines --deny clippy::cognitive_complexity
cargo test --locked
cargo test --locked --examples
cargo test --locked --features policy-yaml,mcp --test policy
python3 -I scripts/check-quickstart.py
python3 -I scripts/check-action.py target/debug/revgate
cargo clippy --all-targets --locked --features kubernetes -- --deny warnings
cargo test --locked --features kubernetes
cargo clippy --all-targets --locked --features mcp -- --deny warnings
cargo test --locked --features mcp --lib --bins --test mcp
cargo clippy --all-targets --locked --no-default-features -- --deny warnings
cargo test --locked --no-default-features --test compare --test send --test prometheus without_tls
cargo fmt --check --manifest-path examples/checkout/Cargo.toml
cargo clippy --all-targets --locked --manifest-path examples/checkout/Cargo.toml -- --deny warnings
cargo test --locked --manifest-path examples/checkout/Cargo.toml
