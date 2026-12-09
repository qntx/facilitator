//! `facilitator-worker` — the future Cloudflare Workers edition of the facilitator.
//!
//! This crate is intentionally empty in the crate-split pull request. Its
//! wasm32 target dependencies prove that the runtime-independent core links as
//! a final WebAssembly binary with every getrandom JavaScript backend enabled.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use facilitator_core as _;
#[cfg(target_arch = "wasm32")]
use getrandom as _;
#[cfg(target_arch = "wasm32")]
use getrandom02 as _;
#[cfg(target_arch = "wasm32")]
use getrandom03 as _;
