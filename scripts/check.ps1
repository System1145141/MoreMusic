# Format, lint and test the workspace. Run from the repo root.
$ErrorActionPreference = "Stop"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
Write-Host "OK" -ForegroundColor Green
