#!/usr/bin/env bash
# Format, lint and test the workspace. Run from the repo root.
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
echo OK
