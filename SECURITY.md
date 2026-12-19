# Security

## Supported versions

The 1.0 line is developed on `main` as `1.0.0-alpha.N` pre-releases, and
pull requests target `main`; only the latest pre-release receives security
fixes until `1.0.0`, which is a release from `main`. The legacy 0.x line is
archived at `archive/legacy-main`, unmaintained, and receives no fixes.
`next` is kept at its pre-cutover tip (`50f9dca`) and receives no new work;
the old tree stays reachable at tag `v0.8.0` for archaeology only.

## Reporting a vulnerability

Report privately through GitHub's private vulnerability reporting:
[open a draft security advisory](https://github.com/qntx/facilitator/security/advisories/new).
Only the maintainers can read it. Do not open a public issue, pull
request, or discussion that describes the problem before a fix is
released.

Include the affected version or commit, the crate, and the shortest
reproduction you have. A report is acknowledged in the advisory thread,
the fix is developed in a private fork of that advisory, and the
advisory is published, with credit unless you ask otherwise, when the
fixed release is out.

## Threat model and limits

The facilitator is a long-running server that holds hot signing keys,
serves the x402 facilitator endpoints over HTTP, and writes a durable
settlement ledger. The protocol behaviour comes from r402; this product
adds configuration, secrets, wiring, authentication, limits, readiness,
metrics, logs and lifecycle.

### Hot keys

- Signing keys live in the configured sources (`[signer.*]`): a file or
  an environment variable, loaded once at startup into `Secret`
  (zeroize on drop, no `Display`, redacted `Debug`). Signer addresses are
  derived at startup and logged at `info` — addresses only, never keys.
- The key file must not be group- or world-readable (`mode & 0o077 != 0`
  is fatal). The one exception is a file below systemd's
  `$CREDENTIALS_DIRECTORY`, where `LoadCredential` exposes credentials as
  0440 in a per-service directory and grants the service user access by
  ACL; there the group-read bit alone is accepted. On non-unix targets
  `kind = "file"` is refused at load time.
- Whoever can read the key source can sign transactions for the
  configured accounts. Run the facilitator as a dedicated user and give
  the key source to that user only.

### TLS termination

- The facilitator serves plain HTTP. TLS is terminated in front by a
  reverse proxy or a sidecar; the listener must be bound to a loopback
  or private interface and never exposed directly to the internet.
- `server.listen` defaults to `127.0.0.1:8402`. An operator who changes
  it to a public address without TLS exposes bearer tokens and request
  bodies on the wire.

### Metrics listener

- `server.metrics_listen` serves `GET /metrics` (Prometheus text format)
  with no authentication. It must be bound to a private interface or
  loopback; an operator who exposes it leaks request and refusal rates,
  operation timings, signer balances and addresses, readiness state, and ATA sponsorship decision counts.
- The metrics series carry only closed label sets: operation, network,
  scheme, outcome, kind, reason, probe, component, decision, state, source and
  signer (one of the facilitator's own signer addresses). Network labels are
  configured networks or the fixed value `none`, so a caller cannot grow
  metric cardinality beyond the configured networks.

### Ledger

- The SQLite ledger is a single file on one host. Several processes on
  the same host may share it; several hosts must not (network file
  systems break SQLite's locking). The file holds settlement keys, lease
  tokens, claimant keys, transaction references, payers and outcomes;
  never payloads, signatures or signed transactions.
- Whoever can write the file can make the facilitator refuse payments,
  replay a forged outcome, or forget a recorded transaction and settle
  that payment again. Give the file and its directory to the
  facilitator's user only.
- The ledger records the transaction reference before anything is sent
  (write-ahead), so a crash after the send never loses a payment and no
  payment is ever sent twice. The trade-off: a transaction that was
  recorded but never sent answers `settlement_pending` until the payment
  validity window ends.

### ATA sponsorship store

- When `[limits.svm.ata_sponsorship]` is configured, its SQLite file is owned by
  this product and is separate from r402's settlement ledger. It records only
  UTC day, network, payer and charged account count. Whoever can write it can
  reset or exhaust sponsorship budgets; give it to the facilitator's user only.
- A granted charge is committed before sponsorship is authorized and is never
  refunded, including when the process crashes before sending the transaction.
  The limit is per UTC calendar day, so a payer can receive up to twice the
  configured limit around midnight UTC.

### Authentication and limits

- `Authorization: Bearer <token>` is checked against the SHA-256 digests
  of every enabled key with `subtle::ConstantTimeEq`; all digests are
  compared (no early exit). When `auth.required = true`, a missing,
  malformed or non-matching header is `401`. When it is `false`, only a
  completely absent header may use anonymous access; a present malformed
  or non-matching header is still `401`. Anonymous access is logged at
  `warn` once at startup.
- Per-key network scopes and limiting run inside r402's authorisation hook
  after decode and before mechanism or ledger work, using one bounded direct
  `governor` limiter per configured key. Per-client-prefix limiting uses one keyed `governor`
  map bounded by `limits.max_clients` plus entries created by concurrent
  requests already in flight. Before a request is checked, the map is
  compacted with `retain_recent` when it reaches the configured bound
  (stale GCRA entries become evictable after one emission interval); if
  it remains full the request is refused as `429 clients_full` with
  `Retry-After: 1`. Client-prefix refusals happen before the request reaches
  r402; key-scope and key-rate refusals happen in r402's hook before mechanism
  or ledger work, so no ledger reservation can happen.
- The `Idempotency-Key` header is never read, rewritten or removed by
  the product.

### Errors and logs

- `Rejection` messages and `Fault` sources never carry RPC URLs, keys or
  upstream bodies onto the wire. Logs are JSON via `tracing-subscriber`;
  the types that hold payloads, signatures, tokens and RPC URLs have no
  `Display` and a redacted `Debug`, so they are unloggable by
  construction.

### Shutdown

- The first termination signal stops accepting new work and waits up to
  `settle.shutdown_grace` for in-flight settlements. Validation requires
  the grace to exceed the largest configured network RPC call budget, so
  a settlement that is preparing or submitting has at least one full RPC
  call budget to record and send its transaction before the process
  exits.
- Settlement keys still running when the grace ends are logged at `warn`.
  Their ledger records are durable and reconcile on the next call with
  the same claimant.

### What is out of scope

- The facilitator hosts no admin API, no settlement lookup, no discovery
  hosting, no multi-tenant billing, no hosted key management, no hot
  configuration reload, and no v1 protocol. Container images, compose or
  systemd units, SBOM generation, soak packaging and public testnet
  deployments are not part of this repository.
