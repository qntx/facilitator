# Facilitator operations

This guide operates the binary built from this repository. It uses the real
CLI, configuration and metric names; adjust paths and network IDs for the
deployment. There is no hot reload: restart the process after changing the
configuration, signer list or bearer keys.

## First run

1. Install the binary as `/usr/local/bin/facilitator` or use the container
   image described below.
2. Write `/etc/facilitator/facilitator.toml`. `config/production.toml` is a
   complete dual-network example; `deploy/facilitator.toml` is the compose
   example.
3. Prepare every file secret before starting the service. The file must be a
   regular file, readable by the facilitator user, and have no group or other
   permission bits:

   ```bash
   install -m 0400 -o 65532 -g 65532 evm-signer.key /run/secrets/evm-signer.key
   install -m 0400 -o 65532 -g 65532 evm-rpc-url /run/secrets/evm-rpc-url
   ```

   On a host systemd installation use root-owned source files under
   `/etc/facilitator/credentials/` and let `LoadCredential` create the
   process-owned 0400 copies described in the systemd section.
4. Validate the file and every secret without touching the chains:

   ```bash
   facilitator check --config /etc/facilitator/facilitator.toml
   ```

   The output starts with `configuration: ok`, then prints one signer line
   (`family` and public address) and one line per network with the number of
   RPC endpoint secrets loaded. Exit code 0 means validation and secret
   loading succeeded; exit code 1 means the printed error must be fixed.
5. Probe the real deployment inputs:

   ```bash
   facilitator check --config /etc/facilitator/facilitator.toml --probe
   ```

   In addition to the lines above, this opens the ledger and any sponsorship
   store, then prints `ledger probe: ok` and one line per network. In the
   network line, `chain=ok` means an endpoint proved the configured chain
   identity; the endpoint list uses `ok`, `mismatch`, `unreachable` or `timeout` (an
   endpoint that is not `ok` fails `check --probe`). Each signer line prints
   its current native balance, the configured minimum and `ok`, `low` or
   `unavailable`. `sponsorship store: ok` appears when Solana ATA sponsorship
   is configured. Exit code 0 means every probe passed; exit code 1 means at
   least one ledger, store or endpoint probe failed. A low signer balance is a
   warning in the line, not a probe failure.
6. Start the service only after both checks pass.

## Container image and compose

`deploy/Dockerfile` builds a distroless, non-root image. The binary is
`/usr/local/bin/facilitator`, the process uid/gid are 65532, the default
command is `serve --config /etc/facilitator/facilitator.toml`, and the image
sets `FACILITATOR_LISTEN=0.0.0.0:8402` and
`FACILITATOR_METRICS_LISTEN=0.0.0.0:9402`.

The image deliberately has no `HEALTHCHECK`: distroless contains no shell and
the facilitator binary is not an HTTP client. Configure orchestrator probes
instead:

- liveness: HTTP `GET /healthz` on port 8402; it returns 200 while the process
  runs, including while draining;
- readiness: HTTP `GET /readyz` on port 8402; it returns 503 while draining or
  when the ledger, engine or every network is not ready.

A minimal Kubernetes probe shape is:

```yaml
livenessProbe:
  httpGet: {path: /healthz, port: 8402}
readinessProbe:
  httpGet: {path: /readyz, port: 8402}
```

The compose stack in `deploy/` contains the facilitator and Caddy. Only Caddy
publishes 80/443; the facilitator x402 port stays on the compose network and
the metrics port is published on `127.0.0.1` only. Non-swarm Compose file
secrets are bind mounts of the host files; Compose ignores their `uid`, `gid`
and `mode` fields and warns. Prepare each host file as a regular 0400 file
owned by uid/gid 65532:

```bash
mkdir -p deploy/secrets
sudo install -o 65532 -g 65532 -m 0400 signer.key \
  deploy/secrets/evm-signer.key
printf '%s' 'https://rpc.example' > rpc-url.tmp
sudo install -o 65532 -g 65532 -m 0400 rpc-url.tmp \
  deploy/secrets/evm-rpc-url
rm rpc-url.tmp
```

Docker Desktop and OrbStack on macOS map bind-mount ownership differently;
the Linux preparation above is the production-correct one. Then build and run:

```bash
FACILITATOR_DOMAIN=facilitator.example.com docker compose \
  -f deploy/compose.yaml up -d --build
docker compose -f deploy/compose.yaml logs -f facilitator
```

Caddy actively checks `GET /readyz` every five seconds and appends the client
address it sees to `X-Forwarded-For`. `deploy/facilitator.toml` therefore sets
`limits.trusted_proxy_hops = 1`: the product uses the rightmost entry of the
forwarded header. If another trusted proxy is placed in front of Caddy, raise
the hop count by one on both sides of the trust boundary documentation.

The service root filesystem is read-only. SQLite state belongs only in the
`ledger` named volume mounted at `/var/lib/facilitator`; WAL and shared-memory
files appear next to the database in that volume. `/tmp` is a tmpfs. Stop with
`docker compose stop facilitator`; do not use `docker compose kill` for a
normal upgrade or shutdown.

## systemd

`deploy/facilitator.service` is a hardened `Type=exec` unit. Install the
binary, unit, configuration and credentials, then:

```bash
install -m 0755 facilitator /usr/local/bin/facilitator
install -m 0644 deploy/facilitator.service /etc/systemd/system/facilitator.service
install -d -m 0700 /etc/facilitator/credentials
install -m 0400 signer.key /etc/facilitator/credentials/evm-signer.key
install -m 0400 rpc-url /etc/facilitator/credentials/evm-rpc-url
systemctl daemon-reload
facilitator check --config /etc/facilitator/facilitator.toml
systemctl enable --now facilitator
```

`DynamicUser=yes` and `StateDirectory=facilitator` create a dynamic user and
`/var/lib/facilitator` with mode 0700. `LoadCredential` makes each source
available under `/run/credentials/facilitator.service/`; systemd exposes those
files as 0440 in a confined per-service directory and uses ACLs to grant only
the service user access. The product accepts that single group-read bit only
below its `$CREDENTIALS_DIRECTORY`; ordinary secret files outside systemd
credentials must still have no group or other permission bits. The systemd
configuration must use the `/run/credentials/facilitator.service/` paths for
signer keys and RPC URL files.

`KillSignal=SIGTERM` starts the ordered drain. `TimeoutStopSec` must exceed
`settle.shutdown_grace + server.request_timeout` so systemd does not SIGKILL
the process before settlements and listeners finish. `Restart=on-failure`
does not restart a clean exit 0 after `systemctl stop`; the start limit keeps
a configuration error (exit 1 at startup) from restarting forever.

Before installing a changed unit, run:

```bash
systemd-analyze verify /etc/systemd/system/facilitator.service
systemd-analyze security /etc/systemd/system/facilitator.service
```

## Key rotation

Signer rotation uses overlap, not hot reload:

1. add the new signer secret under a new `[signer.<id>]` entry;
2. add that id to the network's `signers` list alongside the old signer;
3. restart the facilitator;
4. fund the new signer and confirm `facilitator_signer_native_balance` is
   above the configured minimum;
5. remove the old signer id and secret in a later restart.

Bearer-token rotation also uses overlap:

1. add a new `[[auth.key]]` with a distinct `id` and the SHA-256 digest of the
   new token;
2. restart the facilitator;
3. roll sellers to the new bearer token;
4. disable or remove the old `[[auth.key]]` and restart again.

## Upgrading and shutdown

A normal upgrade is a drain, not a kill:

1. send SIGTERM with `systemctl stop facilitator`, `docker compose stop
   facilitator` or an equivalent orchestrator stop;
2. `/readyz` turns 503 immediately while `/healthz` remains 200;
3. the engine refuses new verify/settle work with 503 and in-flight
   settlements receive up to `settle.shutdown_grace`;
4. keys still pending when grace ends are logged and reconcile when a later
   call uses the same claimant;
5. after exit 0, start the new version on the same ledger file.

A second termination signal exits immediately with code 1 and is not a clean
upgrade path. Do not run two versions against one ledger file when their r402
ledger schema versions differ; schema/version mismatches are refused at open.
Run one writer at a time even when the schema matches.

## Backup and restore

The ledger and the optional ATA sponsorship store are SQLite databases in WAL
mode. Never copy a live database file with `cp`; the result can be
inconsistent. Use SQLite's online backup API while the facilitator runs:

```bash
sqlite3 /var/lib/facilitator/ledger.db ".backup '/backup/ledger.db'"
sqlite3 /backup/ledger.db 'PRAGMA integrity_check;'
```

`VACUUM INTO '/backup/ledger.db'` is an equivalent consistent snapshot for a
new output file. Back up `limits.svm.ata_sponsorship.path` the same way when
sponsorship is configured.

Restore procedure:

1. stop the facilitator cleanly;
2. replace the database with the backup;
3. remove stale `<db>-wal` and `<db>-shm` files;
4. run `PRAGMA integrity_check` on the restored file;
5. start the facilitator.

Restoring an older snapshot means settlements recorded after that snapshot are
unknown to the restored ledger. When the claimant retries, verification and
chain state are evaluated again. On EVM, consumed authorisations/nonces on
chain prevent the same payment authorization from landing twice.

## Alerts

Alert on conditions, not only process absence. Example PromQL:

- readiness endpoint failing:

  ```promql
  up{job="facilitator"} == 0 or probe_success{instance=~"facilitator.*readyz"} == 0
  ```

  If blackbox probing is not used, alert directly on component readiness:

  ```promql
  facilitator_ready{component=~".+"} == 0
  ```

- pending settlements getting old:

  ```promql
  facilitator_ledger_oldest_pending_seconds > 300
  ```

- pending ledger records growing:

  ```promql
  facilitator_ledger_records{state="pending"} > 10
  ```

- chain, ledger or task faults:

  ```promql
  sum by (network, kind) (rate(facilitator_faults_total[5m])) > 0
  ```

- readiness probe failures:

  ```promql
  sum by (network, probe) (rate(facilitator_probe_failures_total[5m])) > 0
  ```

- signer balance below the configured minimum (example uses the Base example
  minimum; substitute the deployed value):

  ```promql
  facilitator_signer_native_balance < 10000000000000000
  ```

- sponsored ATA creation refusals:

  ```promql
  sum(rate(facilitator_ata_sponsorships_total{decision="refused"}[5m])) > 0
  ```

- authentication and rate-limit refusals:

  ```promql
  sum by (reason) (rate(facilitator_refusals_total[5m])) > 0
  ```

- settlement saturation near `settle.max_in_flight` (example uses 256):

  ```promql
  facilitator_in_flight{operation="settle"} / 256 > 0.8
  ```

Tune thresholds to the deployment. Metrics are exposed at
`GET /metrics` on `server.metrics_listen`; do not expose that listener to the
public internet.

## Release ownership prerequisites

The tag release workflow signs keylessly and uses only `GITHUB_TOKEN`; no
repository secrets are required. Before relying on it, the repository owner
must configure:

- GHCR package visibility and repository write permission for
  `ghcr.io/qntx/facilitator`;
- branch/tag protection for `v*` tags;
- optionally a GitHub environment named `release` with protection rules; the
  workflow names that environment so protection applies when it exists.
