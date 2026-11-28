#!/usr/bin/env bash
# Runs black-box test files one at a time, each in a systemd scope of its own
# with a hard memory limit and no swap, so that a test of hostile code that is
# still red (a program that allocates without bound) is ended by the kernel
# inside that scope and does not take the machine with it. AGENTS.md, "How code
# gets written".
#
#   scripts/test-capped.sh <test file> [<test file>...]
#
# VIBE_TEST_SCOPE_CAP (default 6G) is the scope's limit, VIBE_TEST_THREADS
# (default 4) the number of tests of one file run side by side. The build runs
# outside the scope. Needs systemd (Linux); it refuses to run a test without it.
set -u
export PATH="$HOME/.cargo/bin:$PATH"

cap=${VIBE_TEST_SCOPE_CAP:-6G}
threads=${VIBE_TEST_THREADS:-4}

if [ $# -eq 0 ]; then
    echo "usage: scripts/test-capped.sh <test file> [<test file>...]" >&2
    exit 2
fi

if ! command -v systemd-run > /dev/null; then
    echo "test-capped: no systemd-run on this machine; nothing was run" >&2
    exit 2
fi

cd "$(dirname "$0")/.." || exit 2

failed=0

for file in "$@"; do
    if ! cargo test -p blackbox --test "$file" --no-run; then
        echo "test-capped: $file did not build" >&2
        failed=1
        continue
    fi

    if ! systemd-run --user --scope --quiet -p MemoryMax="$cap" -p MemorySwapMax=0 -- \
        cargo test -p blackbox --test "$file" -- --test-threads="$threads"; then
        echo "test-capped: $file failed (limit $cap)" >&2
        failed=1
    fi
done

exit "$failed"
