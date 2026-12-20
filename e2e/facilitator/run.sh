#!/usr/bin/env bash
set -euo pipefail

: "${PORT:?PORT is required}"
: "${FACILITATOR_BIN:?FACILITATOR_BIN is required}"
: "${EVM_RPC_URL:?EVM_RPC_URL is required}"
: "${SVM_RPC_URL:?SVM_RPC_URL is required}"
: "${FACILITATOR_EVM_PRIVATE_KEY:?FACILITATOR_EVM_PRIVATE_KEY is required}"
: "${FACILITATOR_SVM_PRIVATE_KEY:?FACILITATOR_SVM_PRIVATE_KEY is required}"
: "${EVM_NETWORK:?EVM_NETWORK is required}"
: "${SVM_NETWORK:?SVM_NETWORK is required}"

component_dir="$(pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/facilitator-e2e.XXXXXX")"
chmod 0700 "$work"
# shellcheck disable=SC2329 # invoked through the EXIT trap
cleanup_work() {
  cat "$work/facilitator.log" >> "$component_dir/facilitator-$PORT.log" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup_work EXIT
printf '%s' "$FACILITATOR_EVM_PRIVATE_KEY" > "$work/evm.key"
printf '%s' "$FACILITATOR_SVM_PRIVATE_KEY" > "$work/svm.key"
printf '%s' "$EVM_RPC_URL" > "$work/evm-rpc-url"
printf '%s' "$SVM_RPC_URL" > "$work/svm-rpc-url"
chmod 0600 "$work"/*

cat > "$work/facilitator.toml" <<TOML
[server]
listen = "127.0.0.1:$PORT"
metrics_listen = "127.0.0.1:18651"
request_timeout = "4s"

[settle]
timeout = "3500ms"
backoff_initial = "50ms"
backoff_max = "250ms"
max_in_flight = 256
shutdown_grace = "3600ms"

[ledger]
backend = "sqlite"
path = "ledger.db"
capacity = 10000
busy_timeout = "200ms"

[auth]
required = false
allow_anonymous = true

[limits]
ip_rate = 100000
ip_prefix_v4 = 32
ip_prefix_v6 = 64
max_clients = 65536
trusted_proxy_hops = 0

[limits.svm.ata_sponsorship]
max_per_payer_per_day = 1000
path = "sponsorship.db"

[signer.evm-hot]
kind = "file"
path = "evm.key"

[signer.svm-hot]
kind = "file"
path = "svm.key"

[[network]]
id = "$EVM_NETWORK"
schemes = ["exact", "upto"]
signers = ["evm-hot"]
rpc = [{ url_file = "evm-rpc-url" }]
rpc_timeout = "400ms"

[network.evm]
confirmations = 1
legacy = false
max_fee_per_gas = "100000000000"
max_priority_fee_per_gas = "2000000000"
gas_cap = 2000000
min_native_balance = "1"

[[network]]
id = "$SVM_NETWORK"
schemes = ["exact"]
signers = ["svm-hot"]
rpc = [{ url_file = "svm-rpc-url" }]
rpc_timeout = "400ms"

[network.svm]
commitment = "confirmed"
max_compute_unit_price = 5000000
min_native_balance = 1
TOML

cd "$work"
"$FACILITATOR_BIN" check --config "$work/facilitator.toml" > facilitator.log 2>&1
"$FACILITATOR_BIN" serve --config "$work/facilitator.toml" >> facilitator.log 2>&1 &
child=$!
# shellcheck disable=SC2329 # invoked through the TERM/INT traps
shutdown() {
  kill -TERM "$child" 2>/dev/null || true
  wait "$child"
  exit "$?"
}
trap shutdown TERM INT

for _ in $(seq 1 200); do
  if ! kill -0 "$child" 2>/dev/null; then
    cat facilitator.log >&2 || true
    exit 1
  fi
  if curl -fsS --max-time 1 "http://127.0.0.1:$PORT/readyz" >/dev/null 2>&1; then
    break
  fi
  sleep 0.05
done
curl -fsS --max-time 2 "http://127.0.0.1:$PORT/readyz" >/dev/null
printf 'Facilitator listening on port %s\n' "$PORT"
set +e
wait "$child"
rc=$?
set -e
trap - TERM INT
exit "$rc"
