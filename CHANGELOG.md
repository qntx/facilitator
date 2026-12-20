# Changelog

All notable changes to `facilitator` are documented in this file.

The format is based on [Keep a Changelog]; this project follows
[Semantic Versioning].

[Keep a Changelog]: https://keepachangelog.com/en/1.1.0/
[Semantic Versioning]: https://semver.org/spec/v2.0.0.html

## [Unreleased]

### Added

- EVM networks serve and advertise the `eip2612GasSponsoring` extension.
  A payer with a token balance but no native gas or prior Permit2 allowance
  can settle exact and upto Permit2 payments through r402's atomic
  permit-plus-settlement path; `/supported.extensions` never advertises the
  unimplemented `erc20ApprovalGasSponsoring` extension.

- EVM networks can serve the x402 `upto` scheme beside or instead of `exact`
  in the native and Workers editions. The mechanisms share the network's
  signer account pool and transaction submitter, support the Permit2 and
  EIP-3009 asset-transfer methods through r402, and are covered by black-box
  full, partial, zero-charge, over-maximum and facilitator-binding
  conformance cases.

### Changed

- CI runs the upstream x402 end-to-end matrix for TypeScript, Go and Python,
  including local-chain exact and upto Permit2 rows.
- r402 is pinned at `9a9b6897e52926b7d195d5bb5d8273525bbf964a`; randomness
  now uses r402's centralized entropy seam, injected once at each edition's
  engine-entry service construction point.
- The CI workflows are pinned to qntx/workflows v4.1.1 and the required
  gate enforces the org repository conformance checks.
- Product quick-start, configuration, deployment and operations
  documentation moved from the README into the Fumadocs tree in `docs/`;
  the README now follows the org minimal house style.
- `main` is the 1.0 development line and pull requests target it. The
  version line continues as `1.0.0-alpha.N`; `1.0.0` is a release from
  `main`. The legacy 0.x line is archived at `archive/legacy-main` and
  unmaintained. `next` is kept at its pre-cutover tip (`50f9dca`) and
  receives no new work.
