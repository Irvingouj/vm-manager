# Zonky Windows AMD64 archive: Linux source unpack exercise

2026-12-26 · #40 · Linux-only source exercise; no Windows behavior claim and no
product changes

The verified jar was unpacked on Linux by the product's current Rust unpack
logic, extracted mechanically from `e40b2084262da05ed007d190d4e1adf2ed40bea9`
into a disposable offline scratch crate. No extracted program was installed or
executed.

## Source boundaries

Source files were checked byte-for-byte against `e40b2084` before extraction:

- `crates/vibe/src/tool/local/download.rs` —
  `87235ca48926deb1f77b205136bbe08d2b67d8cf1bcba1ccd4c56c2140cd654d`
- `crates/vibe/src/disk.rs` —
  `a110d1b01acaf40576a6f3674579d1f4fcab6af966a99fbf8fcc360d3d14733e`

Sliced by fixed line ranges from the hash-pinned files, without parsing or
rewriting:

| Source item | Lines |
|---|---|
| `MAX_UNPACKED_BYTES`, `MAX_ENTRIES` | `download.rs` 121, 124 |
| `Refused` | `download.rs` 317–344 |
| `Unpacking` and `Drop for Unpacking` | `download.rs` 167–171, 175–179 |
| `unpack` | `download.rs` 687–772 |
| `depth_of`, `stays_inside` | `download.rs` 775–785, 788–802 |
| `PRIVATE_FOLDER`, `create_private_folder` | `disk.rs` 46, 109–111 |

The Rust harness adds a reduced `Failed` enum and its `Display` implementation,
argument handling and two markers. It prints `unpacked` while holding the
`Unpacking` guard, waits for a release message and prints `cleaned` after
dropping the guard.
Python owns the copied-input hash check, tree/metadata/JSON checks, bounded
waits and scratch cleanup. The scratch crate used the workspace versions of
`zip` 9.5.1, `liblzma` 0.4.9, `tar` 0.4.46, `flate2` 1.1.11 and `thiserror`
2.0.21 with the same crate features.

Not exercised: `download`, `fetch`/HTTP redirect/TLS, archive platform mapping
and checksum pin tables, Tokio worker ownership and stop/timeout wiring,
`program_path`, `Leftover`, move-to-home, and stale-leftover removal. The
harness passed an unset stop flag and a long deadline to `unpack` directly.

## Run and result

The script in
[windows-postgres-18.6.0-unpack-check.py](windows-postgres-18.6.0-unpack-check.py)
ran with:

- copied jar input SHA-256 checked before processing:
  `b7ef2d03588e0439f0d0a2250f43905f7464f1e96ace47703ceaf79094198150`
  (25,366,735 bytes);
- no networking: the script makes no network calls, Cargo ran with `--offline`
  and `CARGO_NET_OFFLINE=true`;
- a private `0700` scratch directory under `~/.cache`, removed at the end;
- systemd user scope `MemoryMax=2G`, `MemorySwapMax=0`, nice 19, one Cargo job
  (`CARGO_BUILD_JOBS=1`), and a 420 s outer timeout (Rust 1.99.1).

Python waited at most 60 s for the Rust child's `unpacked` marker, inspected
the tree while the child held the guard, sent `release` and waited at most
30 s for `cleaned`. It checked cleanup before printing the JSON results.
The harness kills a child still running after a timeout or failure.

`unpack` succeeded and produced:

- **1,495 files**, **109,426,239 bytes**, **76 directories** excluding the
  staging root. The archive has 74 tar directory entries; it has no explicit
  `bin/` or `lib/` entries, so `tar::Entry::unpack_in` created those two parent
  directories. All files were mode `0644`; all extracted directories were mode
  `0755`; the staging root created by `create_private_folder` was mode `0700`.
- **3 `.exe` and 120 `.dll` files.** The three required files were present as
  regular files under the staging root: `bin/postgres.exe` (10,266,624 bytes),
  `bin/initdb.exe` (246,784), and `bin/pg_ctl.exe` (133,120). Their Unix mode
  was `0644`; nothing was executed.
- **0 symlinks or other entry types**, **0 confinement violations** (every
  canonicalized path stayed inside the staging root, no path component was
  `..`), and the work parent contained only `stage`.
- **Cleanup verified:** after `release`, dropping the extracted `Unpacking`
  guard removed the staging tree, the work parent was empty, and the script
  removed the whole scratch directory (`scratch_removed=true`).

These observations are Linux filesystem/source-exercise results only. They
make no claim about Windows path handling, permissions/ACLs, DLL loading, or
execution of the extracted programs.

## Reproduce

Use the [verified jar](windows-postgres-18.6.0-static-validation.md#reproducible-commands)
and a checkout with the two source files at `e40b2084`. Cargo needs the
dependencies in its local cache.

```sh
JAR=/path/to/embedded-postgres-binaries-windows-amd64-18.6.0.jar
systemd-run --user --scope --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- \
  nice -n 19 timeout 420s \
  env CARGO_BUILD_JOBS=1 CARGO_NET_OFFLINE=true \
  python3 docs/research/windows-postgres-18.6.0-unpack-check.py \
    --jar "$JAR" \
    --expected-sha256 b7ef2d03588e0439f0d0a2250f43905f7464f1e96ace47703ceaf79094198150
```

The script rechecks the product source hashes, copied jar hash, nice 19 and
cgroup limits, builds offline in the scratch directory, runs the extracted
`unpack` and synchronizes with it while checking the tree, verifies cleanup,
then deletes the scratch directory.
