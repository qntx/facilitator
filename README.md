# facilitator

A long-running server that hosts the [`r402`](https://github.com/qntx/r402)
facilitator engine with a durable SQLite settlement ledger, bearer
authentication, rate limits, readiness probes, Prometheus metrics and
JSON logs. The x402 protocol comes from r402; this product adds
configuration, secrets, wiring, auth, limits, readiness, metrics, logs
and lifecycle — nothing else.

`main` is the 1.0 development line and pull requests target it. The
version line continues as `1.0.0-alpha.N`; `1.0.0` is a release from
`main`. The legacy 0.x line is archived at `archive/legacy-main` and is
unmaintained. `next` is kept at its pre-cutover tip (`50f9dca`) and
receives no new work; the old tree stays reachable at tag `v0.8.0`.

## Quick start

```bash
just ci          # run the full local gate
cargo run -p facilitator -- check --config config/local-evm.toml
cargo run -p facilitator -- serve  --config config/local-evm.toml
```

`facilitator check` validates the configuration, loads the secrets and
(with `--probe`) opens the ledger, builds the mechanisms and runs every
startup probe. `facilitator serve` does the same and then serves the
x402 facilitator endpoints on `server.listen` and the metrics on
`server.metrics_listen`.

## Configuration

One TOML file. `config/local-evm.toml` is a complete local EVM example;
`config/local-svm.toml` and `config/production.toml` show the Solana and
dual-network shapes. The typed schema, cross-field validation rules,
secret-source rules and exact validation errors are documented in the
crate documentation (`cargo doc -p facilitator`) and enforced by
`facilitator check`.

## Deploy

`deploy/` contains the pinned distroless container build, a hardened Docker
Compose/Caddy example and a hardened systemd unit. The operational runbook —
first-run checks, probes, rotation, upgrades, backup/restore and alerting — is
[docs/operations.mdx](docs/operations.mdx). The Cloudflare Workers deployment guide is
[docs/workers.mdx](docs/workers.mdx).

## Quick links

- [AGENTS.md](AGENTS.md) — binding principles, the local gate, invariants
- [CONTRIBUTING.md](CONTRIBUTING.md) — development, testing and commits
- [SECURITY.md](SECURITY.md) — supported versions and threat model

## License

Licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE) at your option.
