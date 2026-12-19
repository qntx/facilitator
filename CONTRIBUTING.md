# Contributing to the facilitator

This document covers how to develop, test, and release the facilitator.
Please read it before opening a pull request.

## Principles

[AGENTS.md](AGENTS.md) is binding for every change: remove obsolete
paths instead of adding compatibility layers, choose the simplest
implementation that fully meets the requirement, grow the system in
layers on top of a product that already works, and keep components
modular.

By contributing, you agree that your contributions are dual-licensed
under the project's [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
terms.

## Prerequisites

| Tool | Notes |
| --- | --- |
| Rust | The pinned toolchain (`rust-toolchain.toml`, 1.100.1) plus `.github/nightly-toolchain` for rustfmt, clippy and rustdoc JSON |
| `cargo-deny` | License, ban, and advisory checks |
| `cargo-hack` | Feature-matrix check (`just features`) |
| `just` | Task runner (`Justfile`) |
| Node | `npx` runs taplo |

## Local gate

`just ci` runs the full gate in CI order. Each step:

| Recipe | What it is |
| --- | --- |
| `fmt-check` | `cargo +nightly fmt --check` with the pinned nightly (rustfmt.toml options are nightly-only) |
| `taplo` | TOML formatting check |
| `lint` | `clippy --workspace --all-targets --all-features -- -D warnings` on both toolchains |
| `test` | `cargo test --workspace --all-features` |
| `features` | `cargo hack check --each-feature --no-dev-deps` |
| `doc` | `RUSTDOCFLAGS="-D warnings" cargo doc` |
| `deny` | `cargo deny check` |
| `census` | panicking constructs, unsafe and async-trait census |
| `readme` | crate READMEs match their crate docs |
| `api-check` | crate public API matches the frozen `public-api.txt` |

The nightly in `.github/nightly-toolchain` is bumped deliberately by a
maintainer pull request that also fixes any new lints.

## Layout

```text
crates/
  facilitator/   the library and the binary: configuration, secrets,
                 wiring, auth, limits, health, metrics, lifecycle. The
                 x402 protocol comes from r402; this crate adds none.
  facilitator/tests/
                 behaviour tests by topic plus shared socket helpers
config/          example configurations
tools/           python checks wired into the local gate and CI
```

There is no `fuzz/` and no wasm target: the facilitator adds no decoder
and no sans-IO core. Every decoder reachable from the network lives in
r402 and is fuzzed there.

## Testing rules

- Unit tests live inline in `#[cfg(test)]` modules next to the code.
- Behaviour tests live in `crates/facilitator/tests/` per topic.
- Non-test code contains no `unwrap`/`expect`/`panic!`, indexing or
  slicing that can fail, no lossy `as` casts, no `unsafe`
  (`#![forbid(unsafe_code)]` in the crate root), no `async-trait`.
  `tools/census.py` enforces this in CI.
- Key material and RPC URLs never appear in `Debug`, `Display`, logs,
  metrics or errors. One test formats every config and secret type with
  `{:?}` and `{}` where available, concatenates the output, and asserts
  that no secret value appears in it.

## Commits and pull requests

Conventional Commits in English: `<type>(<scope>): <subject>`, subject
in the imperative, 50 characters or less, details in the body at 72
characters per line. Never `--no-verify`.

`main` is the 1.0 development line and pull requests target it. The
version line continues as `1.0.0-alpha.N`; `1.0.0` is a release from
`main`. The legacy 0.x line is archived at `archive/legacy-main` and is
unmaintained. `next` is kept at its pre-cutover tip (`50f9dca`) and
receives no new work; the old tree stays reachable at tag `v0.8.0`.
