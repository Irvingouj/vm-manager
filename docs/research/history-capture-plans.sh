#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
unset VIBE_BIN
export CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=6G
test_file=blackbox/tests/history_capture_plans.rs
test ! -e "$test_file"
cp docs/research/history-capture-plans.rs "$test_file"
trap 'rm -f "$test_file"' EXIT
nice -n 18 scripts/test-scope.sh scripts/test-capped.sh history_capture_plans
