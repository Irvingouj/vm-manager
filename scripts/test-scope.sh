#!/usr/bin/env bash
# Also Cargo's native target runner: Cargo supplies the executable and its
# arguments. Never retry a refused launch outside the scope.
set -euo pipefail

cap=${VIBE_TEST_SCOPE_CAP:-6G}
if [[ ! $cap =~ ^[1-9][0-9]{0,17}[KMGTPE]?$ ]]; then
  echo "VIBE_TEST_SCOPE_CAP must be a finite positive size (for example 6G or 892M)" >&2
  exit 2
fi
if ! command -v systemd-run >/dev/null; then
  echo "test-scope: systemd-run is required for memory-limited tests" >&2
  exit 2
fi
if [[ ${1:-} == --check ]]; then
  if [[ ${2:-} == --print-cap ]]; then
    printf '%s\n' "$cap"
  fi
  exit 0
fi

exec systemd-run --user --scope --quiet -p MemoryMax="$cap" -p MemorySwapMax=0 -- "$@"
