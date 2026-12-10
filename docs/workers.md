# Deploying the Workers edition

The Workers edition is one stateless entry Worker plus one SQLite-backed
Durable Object per configured network. This guide deploys
`crates/facilitator-worker/wrangler.toml`; the detailed edition substitution
table is in the `facilitator-worker` crate documentation.

## 1. Build and bindings

Use Node 22, `worker-build` 0.9.0 and wrangler 4.164.0. The checked-in build
command already pins worker-build and sets
`CARGO_PROFILE_RELEASE_STRIP=debuginfo`; that strip mode preserves the wasm
`target_features` section required by wasm-bindgen:

```toml
[build]
command = "cargo install -q worker-build --locked --version 0.9.0 && CARGO_PROFILE_RELEASE_STRIP=debuginfo worker-build --release"
```

The required bindings are:

- `NETWORK`: the `NetworkObject` Durable Object namespace. The first deploy
  must include the SQLite migration:

  ```toml
  [durable_objects]
  bindings = [{ name = "NETWORK", class_name = "NetworkObject" }]

  [[migrations]]
  tag                = "v1"
  new_sqlite_classes = ["NetworkObject"]
  ```

- `CLIENT_LIMITER`: the client-prefix rate-limit binding. Cloudflare rate
  limits are approximate and apply separately in each location; use a period
  of 10 or 60 seconds. Adjust `namespace_id` and `limit` for the account and
  deployment.
- `FACILITATOR_METRICS`: the Analytics Engine dataset receiving one data
  point per metric.
- `FACILITATOR_CONFIG`: the complete TOML configuration as a Workers var.

Deploy with the pinned wrangler:

```bash
npx --yes wrangler@4.164.0 deploy --config crates/facilitator-worker/wrangler.toml
```

## 2. Configuration

`FACILITATOR_CONFIG` is one environment variable containing the whole TOML
document. Workers environment variables are limited to 5 KB each, so keep the
document small and use secret names rather than secret values
(<https://developers.cloudflare.com/workers/platform/limits/#environment-variables>).

For the Workers edition:

- `[ledger] backend` must be `durable_object`;
- signer entries must use `kind = "env"`;
- RPC entries must use `url_env`;
- `limits.trusted_proxy_hops` must be 0;
- `limits.svm.ata_sponsorship.path` must be omitted;
- `[[network]] location_hint` is optional.

Validate the exact document before putting it in `wrangler.toml`:

```bash
facilitator check --config facilitator.toml --edition workers
```

`--probe` is native-only because it opens host files and sockets.

## 3. Secrets

Every `kind = "env"` signer and every `url_env` RPC endpoint names a Workers
secret. Create each one with the pinned wrangler, for example:

```bash
npx --yes wrangler@4.164.0 secret put EVM_SIGNER_KEY --config crates/facilitator-worker/wrangler.toml
npx --yes wrangler@4.164.0 secret put EVM_RPC_URL --config crates/facilitator-worker/wrangler.toml
```

Use secrets rather than vars because vars are part of the deployment
configuration and are not protected as secret material. `wrangler secret put`
creates and immediately deploys a new version
(<https://developers.cloudflare.com/workers/configuration/secrets/>). For
gradual deployments use `wrangler versions secret put` followed by
`wrangler versions deploy`.

workers-rs exposes secrets and plain variables through the same string
binding type, so the runtime cannot prove that a name is a secret. The
product's validation therefore also refuses literal URLs and key material in
`FACILITATOR_CONFIG`; keep that validation green and never put secret values
in the config var.

## 4. Object placement with `location_hint`

`[[network]] location_hint` accepts exactly `wnam`, `enam`, `sam`, `weur`,
`eeur`, `apac`, `apac-ne`, `apac-se`, `oc`, `afr` or `me`. The entry passes
it to `get_by_name_with_location_hint` for both traffic forwarding and
readiness fan-out. Cloudflare applies a hint only when the object is first
created; it is best effort, not a guarantee or a jurisdiction, and existing
objects do not move because the hint changes
(<https://developers.cloudflare.com/durable-objects/reference/data-location/>).

### Recommended `location_hint` (measured)

Place each network's object next to its RPC provider, not next to its callers. A settlement makes several
sequential RPC round trips (identity gate, reads, send, receipt polling); a caller pays the entry→object hop
once per request. Measured on 2026-12-09 from a deployed Durable Object probe (median of 10 `eth_chainId` /
`getHealth` calls after one warm-up):

| Object placement | `https://sepolia.base.org` | `https://ethereum-sepolia-rpc.publicnode.com` | `https://api.devnet.solana.com` |
|---|---:|---:|---:|
| no hint, first request from Singapore (SIN) | 239 ms | 171.5 ms | 7.5 ms |
| `enam` (ATL) | 19 ms | 22.5 ms | 23 ms |
| `wnam` (SEA) | 67.5 ms | 74.5 ms | 62.5 ms |
| `weur` (MAD) | 92.5 ms | 41.5 ms | 38 ms |
| `eeur` (WAW) | 107.5 ms | 27.5 ms | 26 ms |
| `apac` (SIN) | 238 ms | 172.5 ms | 88.5 ms |
| `oc` (MEL) | 216 ms | 120 ms | 98 ms |

Set `location_hint` to the region of the network's primary RPC endpoint (for most US-hosted EVM providers
`enam`). Without a hint an object is created near the request that first reaches it, which may be far from the
RPC provider. A hint is best effort and applies only when the object is created; an existing object does not
move.

## 5. Upgrades and crashes

Treat every deployment as a possible object restart. Durable Object memory is
not preserved across eviction or hibernation
(<https://developers.cloudflare.com/durable-objects/reference/in-memory-state/>),
and Workers runtime replacement eventually terminates remaining requests in
old processes after its grace period
(<https://developers.cloudflare.com/workers/platform/limits/#duration>). An
interrupted settlement can therefore leave a ledger record whose transaction
was already broadcast.

This is safe by design: r402 writes the transaction reference before sending.
Retry `/settle` with the same `Idempotency-Key`; the claimant path observes
the recorded transaction and reconciles it instead of rebroadcasting blindly.
Signer nonce state is refreshed from chain state on the next operation.
Durable Object SQL writes made through `transactionSync` commit or roll back
as one transaction (<https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/#transactionsync>).

## 6. Edition limits

- Workers Free allows 10 ms CPU time and 50 subrequests per request; Workers
  Paid defaults to 30 seconds CPU time (configurable to 5 minutes) and
  10,000 subrequests per request
  (<https://developers.cloudflare.com/workers/platform/limits/#account-plan-limits>).
- Per-key rate budgets are exact inside an object but are per key and per
  network, because every network has its own object. Counters reset when the
  object is evicted, just as native in-process counters reset on restart.
- The client-prefix `CLIENT_LIMITER` is approximate and per Cloudflare
  location, not a strict global counter. In the deployed preview it
  over-admitted about 20× at `limit = 5` from one location: 88 of 120
  sequential requests were allowed in one minute, and about 100 of 300 were
  allowed in a 4 s burst (evidence kept in the lane log). Operators needing a
  strict prefix limit must front the Worker with Cloudflare WAF rate limiting
  rules or accept the approximation.
- There is no graceful drain and no `/metrics` listener. `/healthz` remains
  process liveness and `/readyz` is computed on demand.
- Metrics are JSON log lines and fire-and-forget Analytics Engine data
  points; the Worker does not retry or batch writes.
- workerd cannot distinguish a refused connection from some uncertain fetch
  failures. Sends whose outcome is unknown fail over by rebroadcasting the
  identical signed transaction to the next configured endpoint; they are
  never retried on the same endpoint. If every outcome is unknown, settlement
  faults and the same-key retry reconciles the recorded transaction.
- There is no alarm reconciler. Reconciliation is driven by client retries
  and later requests.
- `settle.shutdown_grace`, `server.listen` and `server.metrics_listen` are
  accepted only because the configuration schema is shared; they have no
  Workers effect.

### Measured resource use (deployed preview, 2026-12-09)

CPU time per invocation from `wrangler tail` (`cpuTime`), two remote conformance runs (10 and 20 repeated
payments):

| Invocation | median | p90 | max |
|---|---:|---:|---:|
| object `/settle` EVM | 12–13 ms | 13–14 ms | 18 ms |
| object `/settle` SVM | 9–10 ms | 9–13 ms | 19 ms |
| object `/verify` EVM | 5 ms | 5–6 ms | 8 ms |
| object `/verify` SVM | 2–4 ms | 2–4 ms | 16 ms |
| entry `/verify`, `/settle` (forwarding) | 2–3 ms | 3–7 ms | 10 ms |
| entry first `/supported` of an isolate (builds the supported-only engine) | 40–45 ms | — | 85 ms |

Worker start-up time reported by `wrangler deploy`: 11–42 ms over 10 uploads (platform cap 1 s). The Free plan
allows 10 ms CPU per request; settlements and cold isolates exceed it, so the Workers edition needs the Workers
Paid plan (default 30 s per request). Analytics Engine must be enabled on the account before the first deploy
(otherwise the upload fails with API error 10089).

## 7. Local conformance

Run the black-box suite against either edition:

```bash
crates/facilitator-conformance/run.sh native
crates/facilitator-conformance/run.sh worker
```

For an already deployed instance, use remote mode. The harness still starts
its local anvil and Solana validator, writes the generated configuration and
secret values with mode 0600, and waits for the `FACILITATOR_REMOTE_READY`
file before running the cases that do not need process control:

```bash
FACILITATOR_URL=https://facilitator.example.com \
FACILITATOR_REMOTE_READY=/tmp/facilitator-remote-ready \
FACILITATOR_CONFORMANCE_RPC_EVM=https://tunnel.example/evm \
FACILITATOR_CONFORMANCE_RPC_SVM=https://tunnel.example/svm \
crates/facilitator-conformance/run.sh remote
```

The RPC overrides are written only into the generated deployment
configuration; the harness itself continues to use 127.0.0.1. Set
`FACILITATOR_CONFORMANCE_REPEAT=<n>` to repeat the EVM and SVM verify/settle
flow `n` times with fresh payments.
