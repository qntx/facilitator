#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
UPSTREAM_COMMIT=b2028c6ab75149c8baaf6bcb9195bbd74452bcdf
CACHE="${FACILITATOR_E2E_CACHE:-$HOME/.cache/facilitator-e2e}"
UPSTREAM="$CACHE/upstream"
LOG_DIR="${FACILITATOR_E2E_LOG_DIR:-$ROOT/target/e2e-upstream}"
LANGUAGES="${FACILITATOR_E2E_LANGUAGES:-typescript,go}"
VALIDATOR_BIN="${FACILITATOR_SOLANA_TEST_VALIDATOR:-/tmp/agave/solana-release/bin/solana-test-validator}"
ANVIL_PORT=18650
VALIDATOR_RPC_PORT=18652
VALIDATOR_FAUCET_PORT=18654
VALIDATOR_GOSSIP_PORT=18655
VALIDATOR_DYNAMIC_RANGE=18656-18682
export E2E_PORT_BASE=18683
export E2E_PORT_LIMIT=18699
export GOCACHE="$CACHE/go-build"
export GOMODCACHE="$CACHE/go-mod"
export UV_CACHE_DIR="$CACHE/uv"
export UV_TOOL_DIR="$CACHE/uv-tools"
export UV_TOOL_BIN_DIR="$CACHE/bin"
export UV_PYTHON_INSTALL_DIR="$CACHE/uv-python"
export E2E_SETUP_LANGUAGES="$LANGUAGES"
export E2E_SETUP_TRANSPORTS=http
export E2E_SETUP_FACILITATORS=false
export TURBO_CONCURRENCY=4
export GOTOOLCHAIN=auto

existing_no_proxy="${NO_PROXY:-}"
if [ -n "${no_proxy:-}" ] && [ "${no_proxy}" != "$existing_no_proxy" ]; then
  if [ -n "$existing_no_proxy" ]; then
    existing_no_proxy="$existing_no_proxy,$no_proxy"
  else
    existing_no_proxy="$no_proxy"
  fi
fi
loopback_no_proxy="localhost,127.0.0.1,::1"
if [ -n "$existing_no_proxy" ]; then
  loopback_no_proxy="$existing_no_proxy,$loopback_no_proxy"
fi
export NO_PROXY="$loopback_no_proxy"
export no_proxy="$loopback_no_proxy"

mkdir -p "$CACHE" "$LOG_DIR" "$GOCACHE" "$GOMODCACHE" "$UV_CACHE_DIR" "$UV_TOOL_DIR" "$UV_TOOL_BIN_DIR" "$UV_PYTHON_INSTALL_DIR"
cd "$ROOT"

check_disk() {
  local available
  available="$(df -Pk "$HOME" | awk 'NR == 2 { print $4 }')"
  if [ "$available" -lt $((13 * 1024 * 1024)) ]; then
    echo "insufficient free disk space: ${available} KiB remains; need at least 13 GiB" >&2
    exit 1
  fi
}

for port in $(seq 18650 18699); do
  if python3 -c 'import socket,sys; s=socket.socket(); s.settimeout(0.1); raise SystemExit(0 if s.connect_ex(("127.0.0.1", int(sys.argv[1]))) == 0 else 1)' "$port"; then
    echo "required upstream e2e port 127.0.0.1:$port is already bound" >&2
    exit 1
  fi
done

echo "== upstream checkout =="
if [ ! -d "$UPSTREAM/.git" ]; then
  git clone --filter=blob:none https://github.com/x402-foundation/x402 "$UPSTREAM"
fi
git -C "$UPSTREAM" remote set-url origin https://github.com/x402-foundation/x402
if ! git -C "$UPSTREAM" cat-file -e "$UPSTREAM_COMMIT" 2>/dev/null; then
  git -C "$UPSTREAM" fetch origin "$UPSTREAM_COMMIT"
fi
git -C "$UPSTREAM" checkout --force --detach "$UPSTREAM_COMMIT"
git -C "$UPSTREAM" reset --hard "$UPSTREAM_COMMIT"
git -C "$UPSTREAM" clean -fd -- e2e
[ "$(git -C "$UPSTREAM" rev-parse HEAD)" = "$UPSTREAM_COMMIT" ]
git -C "$UPSTREAM" apply --check "$ROOT/e2e/upstream.patch"
git -C "$UPSTREAM" apply "$ROOT/e2e/upstream.patch"
mkdir -p "$UPSTREAM/e2e/facilitators/rust"
cp e2e/facilitator/run.sh e2e/facilitator/test.config.json "$UPSTREAM/e2e/facilitators/rust/"
chmod +x "$UPSTREAM/e2e/facilitators/rust/run.sh"

echo "== product build =="
check_disk
cargo build --release --locked -p facilitator
export FACILITATOR_BIN="$ROOT/target/release/facilitator"

command -v anvil >/dev/null
command -v cast >/dev/null
[ -x "$VALIDATOR_BIN" ]
BIN_DIR="$(cd -- "$(dirname -- "$VALIDATOR_BIN")" && pwd)"
SOLANA="$BIN_DIR/solana"
KEYGEN="$BIN_DIR/solana-keygen"
SPL_TOKEN="$BIN_DIR/spl-token"
[ -x "$SOLANA" ] && [ -x "$KEYGEN" ] && [ -x "$SPL_TOKEN" ]

CHAIN_DIR="$(mktemp -d "${TMPDIR:-/tmp}/facilitator-e2e-chains.XXXXXX")"
chmod 0700 "$CHAIN_DIR"
ANVIL_PID=""
VALIDATOR_PID=""
# shellcheck disable=SC2329 # invoked through the EXIT trap
cleanup() {
  [ -n "$ANVIL_PID" ] && kill "$ANVIL_PID" 2>/dev/null || true
  [ -n "$VALIDATOR_PID" ] && kill "$VALIDATOR_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$CHAIN_DIR" 2>/dev/null || true
}
trap cleanup EXIT

echo "== evm chain =="
EVM_RPC="http://127.0.0.1:$ANVIL_PORT"
anvil --port "$ANVIL_PORT" --chain-id 31337 --silent >"$LOG_DIR/anvil.log" 2>&1 &
ANVIL_PID=$!
for _ in $(seq 1 100); do
  cast block-number --rpc-url "$EVM_RPC" >/dev/null 2>&1 && break
  sleep 0.05
done
cast block-number --rpc-url "$EVM_RPC" >/dev/null

wallet_new() {
  cast wallet new --json | python3 -c 'import json,sys; x=json.load(sys.stdin)["data"][0]; print(x["private_key"],x["address"])'
}
deploy_create2() {
  local artifact="$1"
  local salt="$2"
  local expected="$3"
  local initcode data code
  initcode="$(tr -d ' \n' < "crates/facilitator/tests/fixtures/$artifact")"
  local computed
  computed="$(cast create2 --salt "0x$salt" --init-code "0x$initcode" --deployer "$CREATE2_DEPLOYER" | awk 'NR == 1 { print $1 }')"
  [ "$computed" = "$expected" ] || {
    echo "$artifact CREATE2 address $computed does not match $expected" >&2
    exit 1
  }
  code="$(cast code "$expected" --rpc-url "$EVM_RPC" 2>/dev/null || echo 0x)"
  if [ "$code" != "0x" ]; then
    return 0
  fi
  data="0x${salt}${initcode}"
  cast send "$CREATE2_DEPLOYER" --private-key "$DEPLOYER_KEY" --rpc-url "$EVM_RPC" \
    --gas-limit 8000000 --data "$data" >/dev/null
  code="$(cast code "$expected" --rpc-url "$EVM_RPC")"
  [ "$code" != "0x" ] || { echo "$artifact was not deployed at $expected" >&2; exit 1; }
}
read -r DEPLOYER_KEY DEPLOYER_ADDR <<<"$(wallet_new)"
read -r FACILITATOR_EVM_PRIVATE_KEY FACILITATOR_EVM_ADDR <<<"$(wallet_new)"
read -r CLIENT_EVM_PRIVATE_KEY CLIENT_EVM_ADDR <<<"$(wallet_new)"
read -r COLDSTART_FUNDER_EVM_PRIVATE_KEY COLDSTART_FUNDER_EVM_ADDR <<<"$(wallet_new)"
read -r _ SERVER_EVM_ADDRESS <<<"$(wallet_new)"
for addr in "$DEPLOYER_ADDR" "$FACILITATOR_EVM_ADDR" "$CLIENT_EVM_ADDR" "$COLDSTART_FUNDER_EVM_ADDR"; do
  cast rpc anvil_setBalance "$addr" 0x56bc75e2d63100000 --rpc-url "$EVM_RPC" >/dev/null
done
creation="$(tr -d ' \n' < crates/facilitator/tests/fixtures/TestUSDCPermit.hex)"
args="$(cast abi-encode 'constructor(string,string)' USDC 2 | sed 's/^0x//')"
EVM_ASSET="$(cast send --private-key "$DEPLOYER_KEY" --rpc-url "$EVM_RPC" --gas-limit 8000000 --json --create "${creation}${args}" | python3 -c 'import json,sys; print(json.load(sys.stdin)["contractAddress"])')"
cast send --private-key "$DEPLOYER_KEY" --rpc-url "$EVM_RPC" --json "$EVM_ASSET" 'mint(address,uint256)' "$CLIENT_EVM_ADDR" 100000000 >/dev/null
CREATE2_DEPLOYER=0x4e59b44847b379578588920cA78FbF26c0B4956C
PERMIT2=0x000000000022D473030F116dDEE9F6B43aC78BA3
UPTO_PROXY=0x4020A4f3b7b90ccA423B9fabCc0CE57C6C240002
UPTO_ERC3009_PROXY=0x4020ddd34dA855d0f7C1ab62f92C304015840006
EXACT_PROXY=0x402085c248EeA27D92E8b30b2C58ed07f9E20001
MULTICALL3=0xcA11bde05977b3631167028862bE2a173976CA11
deploy_create2 Permit2.hex \
  0000000000000000000000000000000000000000d3af2663da51c10215000000 "$PERMIT2"
deploy_create2 ExactProxy.hex \
  0000000000000000000000000000000000000000000000003000000007263b0e "$EXACT_PROXY"
deploy_create2 UptoProxy.hex \
  000000000000000000000000000000000000000000000000b000000001db633d "$UPTO_PROXY"
deploy_create2 UptoERC3009Proxy.hex \
  00000000000000000000000000000000000000000000000080000000107b139b "$UPTO_ERC3009_PROXY"
if [ "$(cast code "$MULTICALL3" --rpc-url "$EVM_RPC" 2>/dev/null || echo 0x)" = "0x" ]; then
  multicall_runtime="$(tr -d ' \n' < crates/facilitator/tests/fixtures/Multicall3-runtime.hex)"
  cast rpc anvil_setCode "$MULTICALL3" "0x$multicall_runtime" --rpc-url "$EVM_RPC" >/dev/null
fi
[ "$(cast code "$MULTICALL3" --rpc-url "$EVM_RPC")" != "0x" ] || {
  echo "Multicall3 runtime was not installed at $MULTICALL3" >&2
  exit 1
}
cast send --private-key "$CLIENT_EVM_PRIVATE_KEY" --rpc-url "$EVM_RPC" --json "$EVM_ASSET" \
  'approve(address,uint256)' "$PERMIT2" \
  115792089237316195423570985008687907853269984665640564039457584007913129639935 \
  >/dev/null
EVM_NETWORK=eip155:31337

echo "== svm chain =="
SVM_RPC="http://127.0.0.1:$VALIDATOR_RPC_PORT"
"$VALIDATOR_BIN" --ledger "$CHAIN_DIR/ledger" --reset --quiet --bind-address 127.0.0.1 \
  --rpc-port "$VALIDATOR_RPC_PORT" --faucet-port "$VALIDATOR_FAUCET_PORT" \
  --gossip-port "$VALIDATOR_GOSSIP_PORT" --dynamic-port-range "$VALIDATOR_DYNAMIC_RANGE" \
  --ticks-per-slot 32 >"$LOG_DIR/validator.log" 2>&1 &
VALIDATOR_PID=$!
rpc_call() {
  curl -fsS --max-time 5 -H 'content-type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":${2:-[]}}" "$SVM_RPC"
}
for _ in $(seq 1 240); do
  if rpc_call getHealth >/dev/null 2>&1; then
    slot="$(rpc_call getSlot 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("result") or 0)' 2>/dev/null || echo 0)"
    [ "${slot:-0}" -gt 0 ] && break
  fi
  sleep 0.25
done
rpc_call getHealth >/dev/null

"$KEYGEN" new --no-bip39-passphrase --force -o "$CHAIN_DIR/fee-payer.json" >/dev/null
"$KEYGEN" new --no-bip39-passphrase --force -o "$CHAIN_DIR/client.json" >/dev/null
"$KEYGEN" new --no-bip39-passphrase --force -o "$CHAIN_DIR/merchant.json" >/dev/null
FEE_PAYER_ADDR="$("$KEYGEN" pubkey "$CHAIN_DIR/fee-payer.json")"
CLIENT_SVM_ADDR="$("$KEYGEN" pubkey "$CHAIN_DIR/client.json")"
SERVER_SVM_ADDRESS="$("$KEYGEN" pubkey "$CHAIN_DIR/merchant.json")"
cat > "$CHAIN_DIR/cli-config.yml" <<YAML
json_rpc_url: $SVM_RPC
websocket_url: ""
keypair_path: $CHAIN_DIR/fee-payer.json
commitment: confirmed
YAML
"$SOLANA" -C "$CHAIN_DIR/cli-config.yml" airdrop 10 "$FEE_PAYER_ADDR" >/dev/null
"$SOLANA" -C "$CHAIN_DIR/cli-config.yml" airdrop 1 "$CLIENT_SVM_ADDR" >/dev/null
SVM_ASSET="$("$SPL_TOKEN" -C "$CHAIN_DIR/cli-config.yml" create-token --decimals 6 --output json-compact | python3 -c 'import json,sys; print(json.loads(sys.stdin.read().strip().splitlines()[-1])["commandOutput"]["address"])')"
ata_of() {
  "$SPL_TOKEN" -C "$CHAIN_DIR/cli-config.yml" address --verbose --owner "$1" --token "$SVM_ASSET" --output json-compact | python3 -c 'import json,sys; print(json.loads(sys.stdin.read().strip().splitlines()[-1])["associatedTokenAddress"])'
}
CLIENT_ATA="$(ata_of "$CLIENT_SVM_ADDR")"
"$SPL_TOKEN" -C "$CHAIN_DIR/cli-config.yml" create-account "$SVM_ASSET" --owner "$CLIENT_SVM_ADDR" --fee-payer "$CHAIN_DIR/fee-payer.json" >/dev/null
"$SPL_TOKEN" -C "$CHAIN_DIR/cli-config.yml" mint "$SVM_ASSET" 100 "$CLIENT_ATA" --mint-authority "$CHAIN_DIR/fee-payer.json" --fee-payer "$CHAIN_DIR/fee-payer.json" >/dev/null
"$SPL_TOKEN" -C "$CHAIN_DIR/cli-config.yml" create-account "$SVM_ASSET" --owner "$SERVER_SVM_ADDRESS" --fee-payer "$CHAIN_DIR/fee-payer.json" >/dev/null
b58encode() {
  python3 - "$1" <<'PY'
import json,sys
data=bytes(json.load(open(sys.argv[1])))
a="123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
n=int.from_bytes(data,"big"); out=""
while n:
 n,r=divmod(n,58); out=a[r]+out
for b in data:
 if b==0: out="1"+out
 else: break
print(out)
PY
}
FACILITATOR_SVM_PRIVATE_KEY="$(b58encode "$CHAIN_DIR/fee-payer.json")"
CLIENT_SVM_PRIVATE_KEY="$(b58encode "$CHAIN_DIR/client.json")"
GENESIS="$("$SOLANA" -C "$CHAIN_DIR/cli-config.yml" genesis-hash)"
SVM_NETWORK="solana:${GENESIS:0:32}"

export EVM_TESTNET_CAIP2="$EVM_NETWORK" SVM_TESTNET_CAIP2="$SVM_NETWORK"
export EVM_TESTNET_RPC_URL="$EVM_RPC" SVM_TESTNET_RPC_URL="$SVM_RPC"
export EVM_ASSET SVM_ASSET EVM_PERMIT2_ASSET="$EVM_ASSET"
export SERVER_EVM_ADDRESS SERVER_SVM_ADDRESS CLIENT_EVM_PRIVATE_KEY CLIENT_SVM_PRIVATE_KEY
export FACILITATOR_EVM_PRIVATE_KEY FACILITATOR_SVM_PRIVATE_KEY COLDSTART_FUNDER_EVM_PRIVATE_KEY

echo "== upstream dependencies =="
check_disk
(cd "$UPSTREAM/e2e" && corepack pnpm install --frozen-lockfile --store-dir "$CACHE/pnpm-store")
case ",$LANGUAGES," in
  *,python,*)
    uv tool install --force uv==0.13.4 >/dev/null
    export PATH="$UV_TOOL_BIN_DIR:$PATH"
    uv python install 3.10
    ;;
esac
check_disk
(cd "$UPSTREAM/typescript" && corepack pnpm install --frozen-lockfile --store-dir "$CACHE/pnpm-store" && corepack pnpm turbo run build --filter='!site')
check_disk
(cd "$UPSTREAM/e2e" && ./setup.sh)
check_disk

append_csv() {
  if [ -n "$1" ]; then
    printf '%s,%s' "$1" "$2"
  else
    printf '%s' "$2"
  fi
}

servers=''
clients=''
IFS=',' read -r -a selected <<<"$LANGUAGES"
for language in "${selected[@]}"; do
  case "$language" in
    typescript)
      servers="$(append_csv "$servers" 'typescript/http/express,typescript/http/fastify,typescript/http/hono,typescript/http/next')"
      clients="$(append_csv "$clients" 'typescript/http/axios,typescript/http/fetch,typescript/http/svm-v0')"
      ;;
    go)
      servers="$(append_csv "$servers" 'go/http/echo,go/http/gin,go/http/nethttp')"
      clients="$(append_csv "$clients" 'go/http/go-http,go/http/svm-v0')"
      ;;
    python)
      servers="$(append_csv "$servers" 'python/http/fastapi,python/http/flask')"
      clients="$(append_csv "$clients" 'python/http/httpx,python/http/requests,python/http/svm-v0')"
      ;;
    *)
      echo "unsupported language: $language" >&2
      exit 2
      ;;
  esac
done

echo "== harness matrix =="
parallel_args=()
if [ "${FACILITATOR_E2E_PARALLEL:-0}" = "1" ]; then
  parallel_args=(--parallel)
fi
set +e
(cd "$UPSTREAM/e2e" && corepack pnpm test --testnet --versions=2 --transport=http \
  --families=evm,svm --schemes=exact,upto --facilitators=rust \
  --servers="$servers" --clients="$clients" ${parallel_args[@]+"${parallel_args[@]}"} -v \
  --log="$LOG_DIR/e2e.log" --output-json="$LOG_DIR/results.json" "$@") \
  >"$LOG_DIR/harness.log" 2>&1
overall=$?
set -e
cp "$UPSTREAM/e2e/facilitators/rust"/facilitator-*.log "$LOG_DIR"/ 2>/dev/null || true
echo "harness exit_code=$overall" | tee "$LOG_DIR/summary.txt"
python3 - "$LOG_DIR" "$EVM_NETWORK" "$SVM_NETWORK" "$ROOT/e2e/expected-failures.tsv" <<'PYSUMMARY'
import json
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
local_networks = {'evm': sys.argv[2], 'svm': sys.argv[3]}
expectations_path = pathlib.Path(sys.argv[4])
expectations = []
if expectations_path.exists():
    for line_number, line in enumerate(expectations_path.read_text().splitlines(), 1):
        if not line.strip() or line.startswith('#'):
            continue
        parts = line.split('\t', 4)
        if parts == ['route_regex', 'client_regex', 'server_regex', 'class', 'reason']:
            continue
        if len(parts) != 5:
            raise SystemExit(f'{expectations_path}:{line_number}: expected five TSV columns')
        route_re, client_re, server_re, klass, reason = parts
        if klass not in {'local-chain', 'upstream', 'environment', 'capability'}:
            raise SystemExit(f'{expectations_path}:{line_number}: invalid class: {klass}')
        try:
            compiled = tuple(re.compile(pattern) for pattern in (route_re, client_re, server_re))
        except re.error as exc:
            raise SystemExit(f'{expectations_path}:{line_number}: invalid regex: {exc}')
        expectations.append((compiled, klass, reason))

def clean(value):
    return re.sub(r'\s+', ' ', str(value or '')).strip()

def expectation_route(route):
    if route.startswith('/api/') and route.endswith('/withx402'):
        return '/' + route[len('/api/'):-len('/withx402')]
    return route

def expectation_for(item):
    route = expectation_route(str(item.get('endpoint', '')))
    client = str(item.get('client', ''))
    server = str(item.get('server', ''))
    for compiled, klass, reason in expectations:
        route_re, client_re, server_re = compiled
        if route_re.search(route) and client_re.search(client) and server_re.search(server):
            return klass, reason
    return None, ''

rows = []
counts = {
    'total': 0,
    'verified': 0,
    'expected-failure': 0,
    'unexpected-failure': 0,
    'unexpected-pass': 0,
    'false-harness-pass': 0,
}
matrix_error = ''
try:
    data = json.loads((root / 'results.json').read_text())
    results = data.get('results', [])
except Exception as exc:
    results = []
    matrix_error = f'unparseable-json: {exc}'

for item in results:
    counts['total'] += 1
    harness_pass = bool(item.get('passed'))
    family = str(item.get('protocolFamily', ''))
    expected_network = local_networks.get(family, '')
    transaction = str(item.get('transaction') or item.get('refundTransaction') or item.get('depositTransaction') or '')
    network = str(item.get('network') or '')
    verified = harness_pass and bool(transaction) and network == expected_network
    klass, reason = expectation_for(item)
    matched = klass is not None
    if verified:
        counts['verified'] += 1
    if harness_pass and not verified:
        counts['false-harness-pass'] += 1
    if matched and verified:
        counts['unexpected-pass'] += 1
    elif matched:
        counts['expected-failure'] += 1
    elif not verified:
        counts['unexpected-failure'] += 1
    fields = [
        item.get('testNumber', ''),
        item.get('client', ''),
        item.get('server', ''),
        item.get('endpoint', ''),
        item.get('facilitator', ''),
        network,
        'true' if harness_pass else 'false',
        'true' if verified else 'false',
        reason if matched else '',
        clean(item.get('error', '')),
    ]
    rows.append('\t'.join(str(field) for field in fields))

if counts['total'] == 0 and not matrix_error:
    matrix_error = 'results.json contained no scenarios'

with (root / 'summary.txt').open('a') as out:
    out.write('\n== scenarios ==\n')
    out.write('number\tclient\tserver\troute\tfacilitator\tnetwork\tharness_pass\tverified\texpected\terror\n')
    for row in rows:
        out.write(row + '\n')
    out.write('\n== counts ==\n')
    if matrix_error:
        out.write(f'matrix_error={matrix_error}\n')
    for key in ('total', 'verified', 'expected-failure', 'unexpected-failure', 'unexpected-pass', 'false-harness-pass'):
        out.write(f'{key}={counts[key]}\n')

verdict_ok = (
    not matrix_error
    and counts['total'] > 0
    and counts['unexpected-failure'] == 0
    and counts['unexpected-pass'] == 0
)
with (root / 'summary.txt').open('a') as out:
    out.write('driver_verdict=' + ('pass' if verdict_ok else 'fail') + '\n')
sys.exit(0 if verdict_ok else 1)
PYSUMMARY
