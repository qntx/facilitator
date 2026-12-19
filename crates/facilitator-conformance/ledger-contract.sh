#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
WORKER="$ROOT/crates/facilitator-worker"
OUT=${1:-"$ROOT/target/ledger-contract"}
PORT=${PORT:-18634}
INSPECTOR_PORT=${INSPECTOR_PORT:-18635}
EQ_BATCHES=${EQ_BATCHES:-20}
DIFF_BATCHES=${DIFF_BATCHES:-100}
BATCH=100
CONFIG="$WORKER/wrangler-ledger-contract.toml"
WRANGLER_LOG=${WRANGLER_LOG:-"$OUT/wrangler.log"}

mkdir -p "$OUT"
cat > "$CONFIG" <<'EOF'
name = "facilitator-ledger-contract"
main = "build/index.js"
compatibility_date = "2026-11-17"

[durable_objects]
bindings = [{ name = "LEDGER_CONTRACT", class_name = "LedgerContract" }]

[[migrations]]
tag = "v1"
new_sqlite_classes = ["LedgerContract"]
EOF
cp "$CONFIG" "$OUT/wrangler-ledger-contract.toml"

wrangler_pid=
cleanup() {
    if [ -n "$wrangler_pid" ]; then
        kill "$wrangler_pid" 2>/dev/null || true
    fi
    pkill -f "wrangler.*--port $PORT" 2>/dev/null || true
    pkill -f "workerd serve.*socket-addr=entry=localhost:$PORT" 2>/dev/null || true
    rm -f "$CONFIG"
}
trap cleanup EXIT

(
    cd "$ROOT"
    nice -n 10 env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
        worker-build --release crates/facilitator-worker --features ledger-contract
) > "$OUT/worker-build.log" 2>&1

(
    cd "$WORKER"
    exec npx --yes wrangler@4.164.0 dev --local \
        --port "$PORT" --inspector-port "$INSPECTOR_PORT" \
        --config "$(basename "$CONFIG")"
) > "$WRANGLER_LOG" 2>&1 &
wrangler_pid=$!

ready=0
for _ in $(seq 1 100); do
    if curl -sS --max-time 1 -o /dev/null "http://127.0.0.1:$PORT/" 2>/dev/null; then
        ready=1
        break
    fi
    sleep 0.2
done
if [ "$ready" -ne 1 ]; then
    echo "wrangler did not become ready; log: $WRANGLER_LOG" >&2
    exit 1
fi

EQ_BATCHES="$EQ_BATCHES" DIFF_BATCHES="$DIFF_BATCHES" BATCH="$BATCH" PORT="$PORT" OUT="$OUT" \
python3 - <<'PY'
import json
import os
import time
import urllib.error
import urllib.request

opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

port = int(os.environ["PORT"])
out = os.environ["OUT"]
batch = int(os.environ["BATCH"])
eq_batches = int(os.environ["EQ_BATCHES"])
diff_batches = int(os.environ["DIFF_BATCHES"])
base = f"http://127.0.0.1:{port}"


def post(path, payload=None):
    body = b"" if payload is None else json.dumps(payload).encode()
    request = urllib.request.Request(
        base + path,
        data=body,
        method="POST",
        headers={"content-type": "application/json"},
    )
    try:
        with opener.open(request, timeout=120) as response:
            return json.loads(response.read())
    except urllib.error.HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise RuntimeError(f"{path} HTTP {error.code}: {detail}") from error


started = time.monotonic()
suite = post("/contract/suite")
suite_wall = time.monotonic() - started
if suite.get("cases") != 14:
    raise RuntimeError(f"suite cases mismatch: {suite}")

started = time.monotonic()
sequences = 0
for _ in range(eq_batches):
    result = post("/contract/equivalence", {"count": batch})
    sequences += result["sequences"]
equivalence_wall = time.monotonic() - started
if sequences != eq_batches * batch:
    raise RuntimeError(f"equivalence count mismatch: {sequences}")

started = time.monotonic()
schedules = 0
counts = {}
for _ in range(diff_batches):
    result = post("/contract/differential", {"count": batch})
    schedules += result["schedules"]
    for name, count in result["counts"].items():
        counts[name] = counts.get(name, 0) + count
differential_wall = time.monotonic() - started
if schedules != diff_batches * batch:
    raise RuntimeError(f"differential count mismatch: {schedules}")
missing = sorted(name for name, count in counts.items() if count == 0)

report = {
    "suite_cases": suite["cases"],
    "suite_wall_seconds": suite_wall,
    "equivalence_sequences": sequences,
    "equivalence_wall_seconds": equivalence_wall,
    "differential_schedules": schedules,
    "differential_wall_seconds": differential_wall,
    "differential_counts": counts,
    "differential_missing": missing,
}
with open(os.path.join(out, "results.json"), "w", encoding="utf-8") as file:
    json.dump(report, file, indent=2, sort_keys=True)
    file.write("\n")

print(f"suite_cases={suite['cases']}")
print(f"suite_wall_seconds={suite_wall:.3f}")
print(f"equivalence_sequences={sequences}")
print(f"equivalence_wall_seconds={equivalence_wall:.3f}")
print(f"differential_schedules={schedules}")
print(f"differential_wall_seconds={differential_wall:.3f}")
print(f"differential_missing={len(missing)}")
if missing:
    print("missing_classes=" + ",".join(missing))
    raise RuntimeError("differential coverage is incomplete")
PY

echo "ledger_contract=pass"
echo "results=$OUT/results.json"
