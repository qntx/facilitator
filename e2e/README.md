# Upstream x402 e2e matrix

This directory runs the upstream x402 end-to-end harness, pinned to
`x402-foundation/x402` commit `ab40a491a32de8378f86017e680190c52ebb6bfb`,
against this repository's `facilitator` binary. The upstream checkout itself is
not vendored. `upstream.sh` keeps a mutable cache checkout in
`${FACILITATOR_E2E_CACHE:-~/.cache/facilitator-e2e}`, applies `upstream.patch`,
and copies `facilitator/run.sh` and `facilitator/test.config.json` into it as
the `rust` facilitator component.

## Scope

The matrix is v2 over HTTP with the `exact` scheme on local EVM and SVM chains.
The only real facilitator is `rust`; the harness's mock facilitator is present
only because upstream servers use it as a fallback while starting. TypeScript,
Go, and Python clients and servers are selected locally. CI selects TypeScript
and Go; Python is run locally because it requires `uv` and a Python 3.10
installation that the repository does not otherwise use.

The EVM chain is anvil chain 31337 with the repository's `TestUSDC` fixture
deployed with EIP-712 name `USDC` and version `2`. The SVM chain is a fresh
`solana-test-validator` ledger with a six-decimal mint, a funded client token
account, a merchant token account, and a funded facilitator fee payer. Both
chains use fresh throwaway keys on every run.

Permit2 routes are included in the generated matrix. A fresh anvil chain does
not have the canonical Permit2 and x402 proxy contracts, so failures confined
to those routes are local-chain limitations, not product defects. This PR does
not deploy upstream contracts at canonical addresses.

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
makes the worst SVM RPC budget about 3.2 seconds; `settle.timeout` is 3.5
seconds, and `settle.shutdown_grace` is 3.6 seconds so it exceeds that RPC
budget as the product configuration requires. `run.sh` validates each generated
file with `facilitator check --config` before starting `serve`.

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
or `environment`. Regexes are full matches against the route, client, and
server names. The file starts with no expectation rows. A matched failure is
an expected failure; a matched pass is an unexpected pass and fails the run.
The driver exits zero only when every unmatched scenario is verified and every
matched scenario is not verified, regardless of upstream's own process exit
code. `summary.txt` ends with counts of total, verified, expected-failure,
unexpected-failure, unexpected-pass, and false-harness-pass scenarios. A false
harness pass is an upstream pass that fails the transaction/network
verification.

A scenario failure is classified as a product defect, an r402 defect, an
upstream harness assumption, or a local-chain limitation before it is added
to the expectations file. Permit2 failures caused only by the missing
canonical contracts on fresh anvil are the expected local-chain limitation
described above.

Current local results are recorded in the PR description rather than duplicated
here; regenerate them with the command above when the harness or product
changes.
