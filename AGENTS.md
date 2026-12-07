# AGENTS.md

- Do not preserve backward compatibility. Remove obsolete paths instead of adding compatibility layers, fallbacks, or migrations.
- Choose the simplest implementation that fully meets the current requirements. Avoid speculative abstractions, configuration, and indirection.
- Grow the system in layers. Start from the smallest version that works end to end, and add each new capability on top of a product that already works. Never trade a working product for unfinished complexity.
- Keep components modular and concerns clearly separated.
- Prefer established, well-maintained libraries when they reduce overall complexity or improve reliability. Do not reimplement common functionality without a clear reason.
- Lean on the dependencies already in the project before writing your own implementation or adding packages. Do not assume a library lacks a capability without checking its documentation and types.
- Make architectural decisions for the long term. Do not accept a stopgap that only works for now and is meant to be replaced later.

## Local gate

Run the full gate before pushing:

```bash
just ci
```

It runs, in CI order: `fmt-check`, `taplo`, `lint`, `test`, `features`,
`doc`, `deny`, `census`, `readme`, `api-check`. The pinned nightly in
`.github/nightly-toolchain` is bumped by a maintainer pull request that
also fixes any new lints.

## Invariants no check enforces

- `#![forbid(unsafe_code)]` lives in the crate root. No `unwrap`, `expect`,
  `panic!`, fallible indexing or truncating `as` outside `#[cfg(test)]` and
  `tests/`. `tools/census.py` counts panicking constructs but does not
  enforce the forbid.
- No decorative separator comments. Every public item is documented. The
  crate doc states scope and non-goals; the crate `README.md` is generated
  by `tools/readme.py`, never hand-written.
- Every dependency is declared in `[workspace.dependencies]` and was
  published at least seven days before 2026-12-07 (on or before 2026-11-30).
- Key material and RPC URLs never appear in `Debug`, `Display`, logs,
  metrics or errors. `Secret` has no `Display` and a redacted `Debug`;
  `Rejection` and `Fault` sources never carry RPC URLs, keys or upstream
  bodies onto the wire.
- Every collection reachable from the network is bounded. Every network
  call has a timeout. No lock is held across `.await`.
- Integration tests bind only 127.0.0.1 ports 18600 through 18649; PR 2
  owns 18650 through 18699. Prefer in-memory `Router::oneshot` tests when
  no socket is needed. `#[allow]` needs a reason and panicking/cast lint
  allows are never permitted outside test code.
- Protocol behaviour comes from r402. The product adds configuration,
  secrets, wiring, auth, limits, readiness, metrics, logs and lifecycle
  — nothing else. No protocol logic of its own.
- Ledger TTLs come from the payment's validity window
  (`Settlement::valid_until`), never from a constant.
- `Settlement::prepare` sends nothing; `submit` returns a `Rejection` only
  when the transaction certainly was not accepted by any node and cannot
  land; an unknown outcome is a `Fault`.
- The ledger records the transaction reference before anything is sent
  (write-ahead); `observe` answers `NotYet` for a transaction the chain
  does not know.
- Code that holds a settlement reservation runs through `spawn_settle`
  (or is otherwise driven to completion); never race or drop it.
- The engine's `verify_timeout` is set from `settle.timeout` (one verify
  must fit inside the settle budget); it is not a configuration field.
- Solana `[[network]].rpc` is exactly one entry: `r402_svm::rpc::RpcClient`
  takes a single URL, so failover is configured at the load balancer in
  front of the facilitator, not in the file.
- ATA sponsorship has no per-payer budget: sponsorship is decided inside
  the mechanism and the product never sees the payer before verification.
  `limits.svm.ata_sponsorship.max_per_payer_per_day` is absent from the
  schema (not accepted and ignored); `enabled` maps to
  `Policy::ata_creation_sponsored`.
- The chain-identity and signer-balance probes live in `probe.rs` because
  r402's provider traits expose only what verification and settlement need.
  The module is deleted when r402 adds `chain_id`, `balance` and
  `genesis_hash` to its provider traits.
- `panic = "abort"` is dropped from the release profile: a panic inside
  one settlement task must not kill a process holding the only ledger
  lease. Revisit after fuzzing.
- `package-check` is off in CI: `cargo publish --dry-run` cannot accept the
  r402 git dependency of the cutover state. The cutover PR flips
  `publish = false` and re-enables it.
