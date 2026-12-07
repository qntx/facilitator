# facilitator

A long-running server that hosts the [`r402`](https://github.com/qntx/r402)
facilitator engine with a durable SQLite settlement ledger, bearer
authentication, rate limits, readiness probes, Prometheus metrics and
JSON logs. The x402 protocol comes from r402; this product adds
configuration, secrets, wiring, auth, limits, readiness, metrics, logs
and lifecycle — nothing else.

This branch, `next`, is the 1.0 rewrite. The 0.8 tree on `main` is
end-of-life and is removed here; the old tree stays reachable at tag
`v0.8.0`.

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

One TOML file. The schema, validation rules and example configurations
land in a later handoff; until then `check` and `serve` parse and log
their arguments. See [DESIGN.md](../../lane-work/fac1/DESIGN.md) §4 for
the authoritative schema.

## Quick links

- [AGENTS.md](AGENTS.md) — binding principles, the local gate, invariants
- [CONTRIBUTING.md](CONTRIBUTING.md) — development, testing and commits
- [SECURITY.md](SECURITY.md) — supported versions and threat model

## License

Licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE) at your option.
