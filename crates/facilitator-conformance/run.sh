#!/usr/bin/env bash
set -euo pipefail
edition="${1:?usage: run.sh native|worker}"
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
case "$edition" in
  native) cargo build --release -p facilitator ;;
  worker) (cd crates/facilitator-worker && CARGO_PROFILE_RELEASE_STRIP=debuginfo worker-build --release) ;;
  *) echo "usage: run.sh native|worker" >&2; exit 2 ;;
esac
FACILITATOR_EDITION="$edition" cargo test -p facilitator-conformance --test conformance -- --ignored --test-threads 1 --nocapture
