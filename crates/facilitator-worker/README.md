# facilitator-worker

`facilitator-worker` — the future Cloudflare Workers edition of the facilitator.

This crate is intentionally empty in the crate-split pull request. Its
wasm32 target dependencies prove that the runtime-independent core links as
a final WebAssembly binary with every getrandom JavaScript backend enabled.

## License

Licensed under either of MIT or Apache-2.0 at your option.
