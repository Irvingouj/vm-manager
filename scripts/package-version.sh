#!/usr/bin/env bash
# Prints the version of the package `vibe` (crates/vibe/Cargo.toml), the one
# every release script compares against. Run from anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."
awk '/^\[/ { p = ($0 == "[package]") } p && /^version *=/ { sub(/^version *= *"/, ""); sub(/".*/, ""); print; exit }' crates/vibe/Cargo.toml
