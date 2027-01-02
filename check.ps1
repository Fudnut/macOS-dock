param([switch]$Full)

cargo fmt --all -- --check
if ($LASTEXITCODE) { exit $LASTEXITCODE }

cargo clippy --workspace --all-targets --locked -- -D warnings
if ($LASTEXITCODE) { exit $LASTEXITCODE }

if ($args -and -not $Full) {
    cargo test --locked @args
} else {
    cargo test --workspace --locked
}
exit $LASTEXITCODE
