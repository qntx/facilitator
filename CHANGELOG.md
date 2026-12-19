# Changelog

All notable changes to `facilitator` are documented in this file.

The format is based on [Keep a Changelog]; this project follows
[Semantic Versioning].

[Keep a Changelog]: https://keepachangelog.com/en/1.1.0/
[Semantic Versioning]: https://semver.org/spec/v2.0.0.html

## [Unreleased]

### Changed

- CI runs the upstream x402 end-to-end matrix for TypeScript, Go and Python.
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
