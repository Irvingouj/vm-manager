#!/usr/bin/env bash
# Run from the repository root. Only the measured rows go to stdout.
set -euo pipefail
export CARGO_BUILD_JOBS=1 CARGO_NET_OFFLINE=true VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=6G
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false
root=$(git rev-parse --show-toplevel)
probe="$root/docs/research/history-include-cost"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export CARGO_TARGET_DIR="$scratch/target" RUNTIME_SNAPSHOT_PATH="$scratch/target/runtime-snapshot.bin"
scope=(nice -n 18 "$root/scripts/test-scope.sh")
a=2d13e262bdca0a42794247f2cd190414f8803e0d
b=542a9861055deed67c5ca93778ef1f141ddd3f13

for commit in "$a" "$b"; do
  rev=${commit:0:8}
  tree="$scratch/$rev"
  mkdir "$tree"
  git -C "$root" archive "$commit" | tar -xf - -C "$tree"
  cd "$tree"
  # The archives share Cargo artifacts. Refresh the embedded SQL inputs
  # even when the commit timestamps predate the first build.
  touch crates/vibe/src/own_db_schema.sql crates/vibe/src/own_db/history.rs
  "${scope[@]}" timeout 410 cargo build --offline --locked -p vibe --bin vibe >&2
  cp "$CARGO_TARGET_DIR/debug/vibe" "$scratch/vibe-$rev"
done

# Build the common rig from B using the toolchain pinned by its checkout.
"${scope[@]}" timeout 120 cargo build --offline --locked -p blackbox --lib >&2
debug="$CARGO_TARGET_DIR/debug"
"${scope[@]}" timeout 60 rustc --edition=2024 --test "$probe.rs" \
  --extern blackbox="$debug/libblackbox.rlib" -L "dependency=$debug/deps" \
  -C codegen-units=1 -o "$scratch/probe"
export CARGO_MANIFEST_DIR="$tree/blackbox"
cd "$scratch"
for arm in A1 B1 B2 A2; do
  case "$arm" in A*) rev=${a:0:8} ;; B*) rev=${b:0:8} ;; esac
  ARM=$arm REV=$rev VIBE_BIN="$scratch/vibe-$rev" \
    "${scope[@]}" timeout 25 ./probe --nocapture --test-threads=1 >"$arm.log" || {
      tail -12 "$arm.log" >&2
      exit 1
    }
done
python3 "$probe.py" --collect "$scratch"
