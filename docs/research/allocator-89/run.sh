#!/usr/bin/env bash
# Run from the repository root. Use only binaries already present on this host.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=6G
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false
export VIBE_TEST_PG_BIN="${VIBE_TEST_PG_BIN:-$HOME/.cache/vm-blackbox/postgres-18.6.0-linux-amd64/bin}"
export VIBE_BIN="$PWD/target/debug/vibe"
dir=docs/research/allocator-89
if [[ ${1:-} != scoped ]]; then
    exec nice -n 19 scripts/test-scope.sh timeout -k 10 1200 bash "$dir/run.sh" scoped "${1:-both}"
fi
scope="/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)"
[[ $(<"$scope/memory.max") == 6442450944 && $(<"$scope/memory.swap.max") == 0 ]]
[[ $(ps -o ni= -p $$) -eq 19 ]]
[[ -x "$VIBE_TEST_PG_BIN/postgres" && -r /usr/lib/libjemalloc.so.2 ]]
for var in LD_PRELOAD GLIBC_TUNABLES MALLOC_CONF ${!MALLOC_@}; do
    unset "$var"
done
cargo build --locked --offline -p vibe -p blackbox
rustc --edition=2024 "$dir/serve.rs" -L dependency=target/debug/deps \
    --extern blackbox=target/debug/libblackbox.rlib -o target/allocator89
echo 'case,warm_KiB,small1_s,small2_s,small3_s,put_s,get_s,stream_KiB,strings_s,hwm_KiB,end_KiB,idle30_KiB,cpu_small1_s,cpu_small2_s,cpu_small3_s,cpu_put_s,cpu_get_s,cpu_strings_s'
target/allocator89 "$2"
echo "Scope peak bytes including build and cache: $(<"$scope/memory.peak")" >&2
