#!/usr/bin/env bash
# Replay docs/research/history-session-cost/README.md into an empty directory.
# Never overwrites existing output; temporary blackbox test is removed on exit.
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <empty-output-directory>" >&2
  exit 2
fi
out=$1
if [ -e "$out" ]; then
  if [ ! -d "$out" ]; then
    echo "output path exists and is not a directory: $out" >&2
    exit 2
  fi
  if [ -n "$(find "$out" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    echo "output directory must be empty: $out" >&2
    exit 2
  fi
else
  mkdir -p "$out"
fi
out=$(cd "$out" && pwd)

root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"

test_file=blackbox/tests/history_session_cost_probe.rs
# Atomic exclusive creation: ln fails if any target entry exists, so a
# concurrent file, symlink or directory cannot be overwritten or replaced.
src=docs/research/history-session-cost/history_session_cost_probe.rs
if ! ln -T -- "$src" "$test_file" 2>/dev/null; then
  if [ -e "$test_file" ] || [ -L "$test_file" ]; then
    echo "refusing to overwrite existing $test_file" >&2
  else
    echo "could not create $test_file" >&2
  fi
  exit 2
fi
cleanup() { rm -f -- "$test_file"; }
trap cleanup EXIT

unset VIBE_BIN
export CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=4G

timeout 600 nice -n 19 scripts/test-scope.sh cargo build --locked -p vibe --bin vibe --quiet
timeout 480 nice -n 19 env SESSION_COST_OUT="$out" scripts/test-capped.sh history_session_cost_probe

{
  echo "commit=$(git rev-parse HEAD)"
  echo "branch=$(git rev-parse --abbrev-ref HEAD)"
  echo "rustc=$(rustc --version)"
  echo "cargo=$(cargo --version)"
  echo "server_version=see server_info.txt"
  echo "scope=VIBE_TEST_SCOPE_CAP=4G; CARGO_BUILD_JOBS=1; VIBE_TEST_THREADS=1; nice -n 19; timeout build=600s test=480s"
  echo "command=docs/research/history-session-cost/run.sh <empty-output-directory>"
} > "$out/environment.txt"

python3 docs/research/history-session-cost/analyze.py "$out"
