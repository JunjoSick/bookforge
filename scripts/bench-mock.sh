#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Keep the caller's working directory for relative input and export overrides.
(
  cd "$root"
  cargo build --locked --release -p bookforge-cli
)
exec python3 -B "$root/scripts/bench_mock.py"
