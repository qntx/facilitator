# facilitator-worker

`facilitator-worker` — the Cloudflare Workers edition of the facilitator.

A stateless entry Worker forwards `/verify` and `/settle` to one
SQLite-backed Durable Object per configured network. The crate builds only for
`wasm32-unknown-unknown`.

Substitutions from the native edition: configuration is the single
`FACILITATOR_CONFIG` var (limited by Workers environment-variable size);
signer keys and RPC URLs are Workers secrets; the ledger is Durable Object
SQLite. `/supported`, fan-out `/readyz`, client-prefix limiting and metrics
export are not wired in the entry yet. Per-key rate limits are not enforced
in this edition yet.

Crash semantics match the native write-ahead ledger: an eviction or process
death can leave a broadcast pending, and retry reconciles by observing the
recorded transaction. Durable Objects are reachable through namespace
bindings rather than as internet-facing listeners
(<https://developers.cloudflare.com/durable-objects/>).

## License

Licensed under either of MIT or Apache-2.0 at your option.
