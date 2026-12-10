# Justfile for the facilitator workspace

# Pinned nightly for rustfmt, clippy, rustdoc JSON
nightly := `cat .github/nightly-toolchain`

# Format Rust with nightly rustfmt and TOML with taplo
fmt:
    cargo +{{nightly}} fmt --all
    npx --yes @taplo/cli@0.7.0 fmt

# Check Rust formatting with the pinned nightly rustfmt
fmt-check:
    cargo +{{nightly}} fmt --all -- --check

# Check TOML formatting with taplo
taplo:
    npx --yes @taplo/cli@0.7.0 fmt --check

# Run clippy with the pinned nightly and the pinned stable toolchain
# (CI runs both; their lint sets differ)
lint:
    cargo +{{nightly}} clippy --workspace --all-targets --all-features -- -D warnings
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run all tests with all features enabled
test:
    cargo test --workspace --all-features

# Build and lint the wasm-compatible crates
wasm:
    cargo build --target wasm32-unknown-unknown -p facilitator-core -p facilitator-worker
    cargo clippy --target wasm32-unknown-unknown -p facilitator-core -p facilitator-worker -- -D warnings

# Check every crate with each feature in isolation
features:
    cargo hack check --each-feature --no-dev-deps --workspace

# Generate documentation with warnings denied
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features

# Run cargo-deny license, ban and advisory checks
deny:
    cargo deny check
    cargo deny --target wasm32-unknown-unknown check

# Count panicking constructs, unsafe code and async-trait usage
census:
    python3 tools/census.py

# Verify the crate READMEs match their crate-level docs
readme:
    python3 tools/readme.py --check

# Print the public API listing of every crate with a public-api.txt
api:
    python3 tools/public-api.py

# Regenerate the frozen public API listing of every crate with a public-api.txt
api-write:
    python3 tools/public-api.py --write

# Check every crate public API against its frozen listing
api-check:
    python3 tools/public-api.py --check

# Run the full local gate in CI order
ci: fmt-check taplo lint wasm test features doc deny census readme api-check
