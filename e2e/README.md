# Upstream x402 e2e matrix

This directory runs the upstream x402 end-to-end harness, pinned to
`x402-foundation/x402` commit `b2028c6ab75149c8baaf6bcb9195bbd74452bcdf`,
against this repository's `facilitator` binary. The upstream checkout itself is
not vendored. `upstream.sh` keeps a mutable cache checkout in
`${FACILITATOR_E2E_CACHE:-~/.cache/facilitator-e2e}`, applies `upstream.patch`,
and copies `facilitator/run.sh` and `facilitator/test.config.json` into it as
the `rust` facilitator component.

## Scope

The matrix is v2 over HTTP with the `exact` and `upto` schemes on local EVM
and SVM chains. The only real facilitator is `rust`; the harness's mock
facilitator is present only because upstream servers use it as a fallback while
starting. TypeScript, Go, and Python clients and servers are available locally,
and CI runs all three languages. The driver default remains TypeScript and Go
so the minimal local matrix does not install a Python toolchain; select Python
explicitly when its components are needed.

The EVM chain is anvil chain 31337 with the repository's `TestUSDCPermit`
fixture deployed with EIP-712 name `USDC` and version `2`. The driver installs
the same canonical contracts as r402's chain harness: Permit2, the exact
Permit2 proxy, both upto proxies (with their artifacts, CREATE2 salts and
addresses verified), and the Multicall3 runtime. The client receives a
local-token balance and an unlimited Permit2 allowance before the matrix
starts. The SVM chain is a fresh `solana-test-validator` ledger with a
six-decimal mint, a funded client token account, a merchant token account, and
a funded facilitator fee payer. Both chains use fresh throwaway keys on every
run.

Direct exact-Permit2 and upto-Permit2 routes execute end to end on that chain.
The exact and upto EIP-2612 gas-sponsoring routes also execute end to end after
the harness revokes the client's Permit2 allowance and drains its native ETH.
The ERC-20 approval gas-sponsoring routes remain outside the product's
capability: r402 does not implement that extension, so it is ignored and the
cold-start zero-allowance payment cannot settle. Those rows are expected
failures with per-row reasons rather than hidden matrix skips.

## Ports

The driver owns the whole loopback process-test window `127.0.0.1:18650-18699`
exclusively while it runs. It checks every port before starting and fails fast
if any is bound. Do not run it concurrently with the process-level or container
tests.

- 18650: anvil
- 18651: product metrics listener
- 18652-18655: validator RPC, pubsub, faucet, and gossip
- 18656-18682: validator dynamic port range (the 27 ports Agave requires)
- 18683-18699: upstream harness allocator (`E2E_PORT_BASE`/`E2E_PORT_LIMIT`)

The full TypeScript + Go + Python matrix uses eleven allocator ports: nine
server/facilitator combinations, the Rust facilitator, and the mock
facilitator. Clients are one-shot processes and do not bind harness component
ports, so no language partitioning is needed.

## Running

Required local tools are Rust, Node.js 22 or newer with corepack, pnpm 11.1.1
through the upstream `packageManager` pin, Go, uv for Python components,
`anvil` and `cast`, Python 3, and the Agave release containing
`solana-test-validator`, `solana`, `solana-keygen`, and `spl-token`.

```bash
FACILITATOR_E2E_LANGUAGES=typescript,go,python bash e2e/upstream.sh
```

Additional positional arguments are forwarded to the upstream `pnpm test`
command. For example, a focused gas-sponsoring matrix is:

```bash
FACILITATOR_E2E_LANGUAGES=go bash e2e/upstream.sh '--endpoints=/.*GasSponsoring'
```

Optional environment variables:

- `FACILITATOR_E2E_CACHE`: upstream/cache directory, default
  `~/.cache/facilitator-e2e`
- `FACILITATOR_E2E_LOG_DIR`: result directory, default `target/e2e-upstream`
- `FACILITATOR_E2E_LANGUAGES`: comma-separated subset of
  `typescript,go,python`, default `typescript,go`
- `FACILITATOR_SOLANA_TEST_VALIDATOR`: path to `solana-test-validator`, default
  `/tmp/agave/solana-release/bin/solana-test-validator`
- `FACILITATOR_E2E_PARALLEL`: set to `1` to pass the upstream harness's
  `--parallel` flag. Local matrix runs are sequential by default.

Go and Python build caches are inside the cache directory (`go-build`,
`go-mod`, `uv`, `uv-tools`, `uv-python`, and `bin`) so they can be measured
and removed. The pnpm store is `pnpm-store` in the same directory. Python
components need uv 0.13.4 or newer; when they are selected the driver installs
a pinned uv 0.13.4 into the cache directory rather than changing the host uv.

The TypeScript workspace build uses `turbo run build --filter='!site'`. The
upstream `site` documentation application is not an e2e component dependency
and its Next/Turbopack build is therefore outside this matrix. Component setup
is likewise restricted to HTTP servers/clients; unused MCP components and the
upstream TypeScript/Go/Python facilitators are not built because the only
facilitator under test is the Rust product component.

The driver always appends `localhost,127.0.0.1,::1` to both `NO_PROXY` and
`no_proxy` so loopback chain, server, and facilitator traffic cannot be sent
through a proxy. It does not hard-code a proxy: on a machine that needs one
for package downloads, export `HTTP_PROXY` and `HTTPS_PROXY` explicitly before
running the driver.

The upstream harness's coldstart helper originally spends the facilitator
wallet directly when funding the client's revocation gas. That is valid only
for externally hosted facilitators whose nonce management is unknown to the
harness; r402 explicitly owns and caches the service account's signing nonce
sequence. The local patch therefore uses a separate
`COLDSTART_FUNDER_EVM_PRIVATE_KEY`. The driver generates and funds that key on
every run, and the harness funds and drains the client through it. This keeps
the product facilitator account exclusive to the product while preserving the
upstream coldstart sequence exactly.

## Facilitator component contract

The upstream harness has no product-specific bearer token, so the generated
product configuration sets `auth.required = false` and
`allow_anonymous = true`. This is the one product setting the harness forces.
Keys and RPC URLs are still written as mode-0600 files in a private temporary
directory; they never appear as command-line arguments or literal config
secrets.

The product has no `/close` endpoint. When the harness's close request fails it
sends SIGTERM, then SIGKILL five seconds later if the component has not exited.
`run.sh` forwards SIGTERM to the product and exits with the product's status.
The harness stops components between scenarios, so the product is normally idle
and exits at once. If a settlement were in flight, the forced kill would be a
crash the product ledger is built to survive. The generated 400 ms RPC timeout
makes the worst SVM RPC budget 3.147 seconds; `settle.timeout` is 3.5 seconds,
and `settle.shutdown_grace` is 3.6 seconds so it exceeds that RPC budget as the
product configuration requires. `server.request_timeout` is 4 seconds so it
exceeds the settle budget. `run.sh` validates each generated file with
`facilitator check --config` before starting `serve`.

## Results

The harness writes `results.json` and `e2e.log`. `summary.txt` is a
machine-readable table with one row per generated scenario:

```text
number  client  server  route  facilitator  network  harness_pass  verified  expected  error
```

`harness_pass` is upstream's process-level result. `verified` additionally
requires a returned transaction identifier and the payment response network to
equal the local chain's CAIP-2 network for the scenario family. The `expected`
column carries the reason from `expected-failures.tsv` when a row matches that
scenario, and is empty otherwise.

`expected-failures.tsv` has the columns `route_regex`, `client_regex`,
`server_regex`, `class`, and `reason`; `class` is `local-chain`, `upstream`,
`environment`, or `capability`. Regexes are applied with search semantics and
the first matching row wins. For expectation matching only, the Next.js wrapper
route `/api/<route>/withx402` is canonicalised to `<route>`; the summary still
reports the concrete upstream endpoint path. A matched failure is an expected
failure; a matched pass is an unexpected pass and fails the run. The driver
exits zero only when every unmatched scenario is verified and every matched
scenario is not verified, regardless of upstream's own process exit code.
`summary.txt` ends with counts of total, verified, expected-failure,
unexpected-failure, unexpected-pass, and false-harness-pass scenarios. A false
harness pass is an upstream pass that fails the transaction/network
verification.

The local TypeScript + Go + Python run has 621 scenarios in these groups:

| Group | Routes | Clients/servers | Count | Class | Reason |
| --- | --- | --- | ---: | --- | --- |
| Verified EVM EIP-3009 | `/exact/evm/eip3009`, `/exact/evm/eip3009/upfront` | five EVM-capable client slots against all nine servers | 90 | — | End-to-end settlement verified on `eip155:31337`. |
| Verified EVM exact Permit2 | `/exact/evm/permit2`, `/exact/evm/permit2/upfront` | five EVM-capable client slots against all nine servers | 90 | — | End-to-end settlement verified through the canonical exact proxy. |
| Verified EVM upto Permit2 | `/upto/evm/permit2` | five EVM-capable client slots against all nine servers | 45 | — | End-to-end upto settlement verified through the canonical upto proxy. |
| Verified EVM EIP-2612 gas sponsoring | `/exact/evm/permit2-eip2612GasSponsoring`, `/upto/evm/permit2-eip2612GasSponsoring` | five EVM-capable client slots against all nine servers | 90 | — | End-to-end gasless settlement verified on `eip155:31337` after the coldstart allowance revoke and native-gas drain. |
| EVM ERC-20 approval gas sponsoring | `/exact/evm/permit2-erc20ApprovalGasSponsoring`, `/upto/evm/permit2-erc20ApprovalGasSponsoring` | five EVM-capable client slots against all nine servers | 90 | `capability` | r402 implements no ERC-20 approval gas-sponsoring extension, so the extension is ignored and the cold-start zero-allowance payment cannot settle. |
| Go server SVM | `/exact/svm*` | all eight client slots against Go echo/gin/nethttp | 72 | `upstream` | `go/mechanisms/svm/exact/server/scheme.go` L114-123 resolves a default asset before honouring an explicit price; `default_assets.go` knows only public Solana networks. |
| SVM splits | `/exact/svm/splits` | all eight client slots against Python and TypeScript servers | 48 | `capability` | r402 `Policy::max_splits` defaults to 0 and the product schema has no splits limit, so `/supported` carries no `maxSplits`; upstream servers correctly refuse split routes (`typescript/packages/mechanisms/svm/src/exact/splits.ts` L203-229). |
| Other SVM | `/exact/svm`, `/exact/svm/upfront` | all eight client slots against Python and TypeScript servers | 96 | `upstream` | TypeScript, Go, and Python SVM clients accept only public Solana CAIP-2 identifiers (`typescript/packages/mechanisms/svm/src/constants.ts` L127-141, `go/mechanisms/svm/utils.go` L28-34 via `types.go` L498-500, `python/x402/mechanisms/svm/utils.py` L96-106). |

Expected failures are therefore deterministic capability or upstream-SDK rows,
not hidden skips. The exact and upto EIP-2612 rows are verified passes: the
client signs the Permit2 authorization plus an EIP-2612 permit after the
coldstart helper has revoked the unlimited allowance and drained native gas,
and the facilitator settles the transfer without any payer gas. Exact permits
are fully consumed by the exact payment; upto permits leave the signed maximum
minus the settled partial charge, which the next coldstart setup explicitly
revokes. The ERC-20 approval rows remain capability failures because r402 does
not implement that extension: the extension data is ignored and the zero-
allowance Permit2 verification returns `permit2_allowance_required`. Depending
on the SDK, that 412 is either a thrown client error or an exit-0 JSON response;
the latter is one of the upstream false passes described below, but it has no
transaction and is not verified. Every Go-server SVM row logs
`no default asset configured for network solana:<local>`. Every split row for a
Python or TypeScript server is refused by that server with
`split_count_exceeded: 1 splits, facilitator accepts 0`; clients then observe
HTTP 500 or the missing settlement header. Every non-split SVM row for a
Python or TypeScript server is rejected client-side as an unsupported local
CAIP-2 network: Go clients emit
`invalid_exact_solana_client_unsupported_network`, and the TypeScript and
Python SDK source paths perform the same network validation before payload
construction.

The upstream clients' hard-coded network list means this matrix cannot exercise
the product's SVM verify/settle path on local chains: a local validator's
genesis-derived CAIP-2 network is rejected before any client builds a payment
payload, although specification v2 §11.1 defines `network` as any CAIP-2
`namespace:reference`. Impersonating devnet is not an acceptable workaround
because r402 fences endpoints by genesis hash and the product is not weakened
for a test. The product's own S1-S5 process tests cover real SVM settlement,
RPC failover, and ATA sponsorship on `solana-test-validator`; the upstream
matrix can cover its SVM path only on public devnet with funded keys, which is
outside this lane.

Upstream false passes are a harness defect, not product evidence.
`e2e/src/proxy-base.ts` L173-196 treats exit code 0 plus any JSON line as
process success, `e2e/src/clients/generic-client.ts` L62-69 forwards that
without reading the JSON's own `success`, and `e2e/test.ts` L1701 uses only
the outer process result. Consequently a client printing an error payload with
exit code 0 can be reported as `✅ Test passed`. This includes both
`{"success":false,"status_code":500}` and Python's outer `success:true`
wrapper around a nested 412 error. The `verified` column is the matrix verdict.

The owner's three spec-over-reference decisions are not exercised by this
matrix: it has no Rust client or server, and no upstream component sends a
malformed payment header or a duplicate settlement. Therefore it provides no
evidence about malformed-header 400 handling, facilitator-internal settlement
reconciliation, or `/supported` caching.

Regenerate results with the command above when the harness or product changes.
