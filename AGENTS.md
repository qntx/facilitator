# AGENTS.md

- Do not preserve backward compatibility. Remove obsolete paths instead of adding compatibility layers, fallbacks, or migrations.
- Choose the simplest implementation that fully meets the current requirements. Avoid speculative abstractions, configuration, and indirection.
- Grow the system in layers. Start from the smallest version that works end to end, and add each new capability on top of a product that already works. Never trade a working product for unfinished complexity.
- Keep components modular and concerns clearly separated.
- Prefer established, well-maintained libraries when they reduce overall complexity or improve reliability. Do not reimplement common functionality without a clear reason.
- Lean on the dependencies already in the project before writing your own implementation or adding packages. Do not assume a library lacks a capability without checking its documentation and types.
- Make architectural decisions for the long term. Do not accept a stopgap that only works for now and is meant to be replaced later.

## Crate layout

The workspace is three crates: `facilitator-core` owns runtime-independent product
logic and must build for wasm32; `facilitator` owns the native CLI, host secrets,
SQLite drivers, transport, listeners, Prometheus and lifecycle; `facilitator-worker`
is the reserved wasm32 Cloudflare Workers edition crate.

## Local gate

Run the full gate before pushing:

```bash
just ci
```

It runs, in CI order: `fmt-check`, `taplo`, `lint`, `wasm`, `test`,
`features`, `doc`, `deny`, `census`, `readme`, `api-check`. The pinned nightly in
`.github/nightly-toolchain` is bumped by a maintainer pull request that
also fixes any new lints.

## Commands

Black-box conformance suite (same cases against the native and Workers
editions):

```bash
crates/facilitator-conformance/run.sh native
crates/facilitator-conformance/run.sh worker
```

Remote mode runs the no-process-control cases against a deployment after
writing the generated configuration and secrets locally:

```bash
FACILITATOR_URL=<url> FACILITATOR_REMOTE_READY=<file> \
  crates/facilitator-conformance/run.sh remote
```

`FACILITATOR_CONFORMANCE_RPC_EVM` and `FACILITATOR_CONFORMANCE_RPC_SVM`
override only the RPC URLs written into that generated configuration;
`FACILITATOR_CONFORMANCE_REPEAT=<n>` repeats the EVM and SVM verify/settle
cases with fresh payments.

Durable Object ledger contract suite:

```bash
crates/facilitator-conformance/ledger-contract.sh target/ledger-contract-local
```

The Workers runs need Node 22, `worker-build` 0.9.0 and wrangler 4.164.0
through `npx`. Build Workers release output with
`CARGO_PROFILE_RELEASE_STRIP=debuginfo` so the wasm `target_features`
section survives stripping; `run.sh worker` already does this.

## Deviations from the product design

- Process-level chain tests live in `crates/facilitator/tests/` because they
  need `CARGO_BIN_EXE_facilitator`.
- Edition differences are documented in the `facilitator-worker` crate doc
  and generated README rather than duplicated here.
- `[[network]].rpc` entries have no `weight`: r402 provides ordered failover
  only.
- `[network.evm] legacy/gas_cap/max_priority_fee_per_gas` bound transaction
  shape and chain fees; `[network.svm] max_compute_unit_price` bounds priority
  fees; `[ledger] capacity/busy_timeout` bound memory and writer waits;
  `[limits] ip_prefix_v4/v6, max_clients, trusted_proxy_hops` bound client-key
  memory and proxy handling; `[cors]` explicitly enables browser cross-origin
  access.
- `limits.svm.ata_sponsorship` is enabled by the table's presence. The native
  edition requires `path`; the Workers edition refuses it and stores the budget
  in the network object. Sponsorship without a per-payer budget is not
  configurable, so there is no `enabled` flag.
- C6 requires `shutdown_grace` to exceed the largest RPC call budget rather
  than merely reaching `settle.timeout`.
- Secret files below systemd's `$CREDENTIALS_DIRECTORY` may carry the
  group-read bit: `LoadCredential` exposes them as 0440 and grants access
  by ACL. Every other secret file must have no group or other bits.
- `auth.key[*].sha256` is exempt from the 64-hex literal-secret rule because
  it is a digest of the bearer token, not the token.
- `/supported` requires authentication but has no scope check and is not
  charged to the per-key limit; it is static and cheap.
- 401, client-prefix 429, `clients_full` 429 and 404 have product response
  bodies; 403, per-key 429 and 413 use r402's response shapes. The product
  adds the per-key `Retry-After` header because r402's `Denial` cannot carry
  that value.
- `/healthz` stays 200 while draining because it is process liveness, not
  traffic readiness.
- A second termination signal exits with code 1 instead of waiting for the
  graceful drain.
- Kill/restart durability scenarios run on EVM only; SVM process tests cover
  end-to-end settlement, failover and sponsorship instead.
- At startup a wrong-chain endpoint is fatal, while an individually
  unreachable endpoint is a warning when another endpoint of that network
  proved identity. `check --probe` is stricter and fails when any endpoint is
  not `ok`.

## Invariants no check enforces

- `#![forbid(unsafe_code)]` lives in the crate root. No `unwrap`, `expect`,
  `panic!`, fallible indexing or truncating `as` outside `#[cfg(test)]` and
  `tests/`; `tools/census.py` fails the gate on non-zero counts.
- No decorative separator comments. Every public item is documented. The
  crate doc states scope and non-goals; the crate `README.md` is generated
  by `tools/readme.py`, never hand-written.
- Every dependency is declared in `[workspace.dependencies]` and was
  published at least seven days before 2026-12-07 (on or before 2026-11-30).
  Exceptions: `serde_json` 1.0.157, and `serde`, `serde_core`,
  `serde_derive` 1.0.230 (r402 requires `^1.0.230`; the 1.0.230 cooling
  exception is ratified by the owner because earlier compatible releases
  are yanked).
- Key material and RPC URLs never appear in `Debug`, `Display`, logs,
  metrics or errors. `Secret` has no `Display` and a redacted `Debug`;
  `Rejection` and `Fault` sources never carry RPC URLs, keys or upstream
  bodies onto the wire.
- Every collection reachable from the network is bounded. Every network
  call has a timeout. No lock is held across `.await`.
- One `ReqwestTransport` per process, built at command entry and shared by
  every RPC provider.
- Tests that bind sockets use 127.0.0.1 ports 18600–18629 for crate
  tests, 18630–18649 for the black-box conformance editions, and
  18650–18699 for process-level chain tests. The upstream x402 e2e driver
  (`e2e/upstream.sh`) uses the whole 18650–18699 window and must not run
  concurrently with the process-level tests. Prefer in-memory
  `Router::oneshot` tests when no socket is needed. `#[allow]` needs a
  reason and panicking/cast lint allows are never permitted outside test
  code.
- Protocol behaviour comes from r402. The product adds configuration,
  secrets, wiring, auth, limits, readiness, metrics, logs and lifecycle
  — nothing else. No protocol logic of its own.
- The engine's `verify_timeout` is set from `settle.timeout` (one verify
  must fit inside the settle budget); it is not a configuration field.
- Native ATA sponsorship state lives in the product's own SQLite file configured
  by `limits.svm.ata_sponsorship.path`, never in r402's ledger file. Workers ATA
  sponsorship state lives in the network object's Durable Object SQL storage.
  SQL runs through `r402_ledger_sql::Connection`.
- Per-key network scopes and rate limits run in r402's authorisation hook;
  product middleware performs only path gating, client-prefix limits and
  bearer authentication.
- `panic = "abort"` is dropped from the release profile: a panic inside
  one settlement task must not kill a process holding the only ledger
  lease. Revisit after fuzzing.
- `package-check` is off in CI: `cargo publish --dry-run` cannot accept the
  r402 git dependency of the cutover state. The cutover PR flips
  `publish = false` and re-enables it.
