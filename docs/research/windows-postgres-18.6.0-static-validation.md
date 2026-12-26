# Zonky Windows AMD64 PostgreSQL 18.6.0 archive: static validation

2026-12-26 · #40 · static validation only; no extraction/installation or
Windows binary execution

## Primary source and verified download

Fetched 2026-12-26 over HTTPS from Maven Central, with redirects disabled and
exact effective URLs checked (`sum_http=200`, `jar_http=200`):

- Jar: <https://repo1.maven.org/maven2/io/zonky/test/postgres/embedded-postgres-binaries-windows-amd64/18.6.0/embedded-postgres-binaries-windows-amd64-18.6.0.jar>
  — **25,366,735 bytes** (24.19 MiB).
- Published checksum:
  <https://repo1.maven.org/maven2/io/zonky/test/postgres/embedded-postgres-binaries-windows-amd64/18.6.0/embedded-postgres-binaries-windows-amd64-18.6.0.jar.sha256>
  — 64 bytes, exactly one 64-hex token:
  `b7ef2d03588e0439f0d0a2250f43905f7464f1e96ace47703ceaf79094198150`.
- Computed jar SHA-256: same value; verified **before** parsing.
- No alternate source or fallback checksum was used. The historical spike
  (`local-postgres-without-docker.md`, historical source `a506251`) used
  Maven's `.sha1` at download time; current code uses pinned SHA-256 from
  `.sha256`, and no Windows pin exists yet in either archive table.

## Static inspection (bounded, stream-only)

Commands and script: [windows-postgres-18.6.0-static-check.py](windows-postgres-18.6.0-static-check.py).
It reads the jar and nested xz/tar streams directly, never extracts a member
to disk or executes a binary. Bounds: 40 MiB jar, 256 MiB compressed `.txz`,
1 GiB decompressed stream, 1 GiB total member bytes, 20,000 entries, 64 MiB
per PE member. PE metadata is parsed in memory with `pefile`. Full output:
[windows-postgres-18.6.0-static-results.json](windows-postgres-18.6.0-static-results.json).

### Container and layout

| Check | Result |
|---|---|
| Jar entries | 3: `META-INF/`, `META-INF/MANIFEST.MF`, `postgres-windows-x86_64.txz` |
| Nested `.txz` | exactly one; compressed 25,358,604 bytes |
| Decompressed xz stream read | 110,602,240 bytes (105.48 MiB) |
| Tar entries | **1,569**: 1,495 files, 74 directories, **0** symlinks/hardlinks/other |
| Tar total member bytes | **109,426,239** (104.36 MiB) |
| Top-level tree | `bin/`, `lib/`, `share/` |
| Paths | all relative, ASCII-only, no control chars, no `..`/absolute/`\`/`:`/empty components/trailing dot-or-space/reserved Windows names |
| Duplicates / collisions | no exact duplicates, no case-fold collisions, no file-vs-directory conflicts |
| Longest path | 54 chars; max depth 5 |

**Source review only:** no actual unpack with the tool or rig was run.
Comparing these entries with the source rules in `download.rs`, no entry
leaves the folder; there are no link targets; only files/directories are
present; and 1,569 entries / 104.36 MiB are below `MAX_ENTRIES = 20,000` and
`MAX_UNPACKED_BYTES = 1 GiB`. The rig's `unpack` reads the same jar → `.txz` →
tar shape; unlike the tool it has no decompression/entry-count cap (only the
256 MiB compressed archive bound), and this archive is far below that.

### Executables and DLL layout

- **123 PE files** (3 `.exe`, 120 `.dll`), all parse cleanly and all are
  **AMD64 machine `0x8664`**; no non-AMD64 or malformed PE files.
- Required tools are present in `bin/`: `postgres.exe` (10,266,624 bytes),
  `initdb.exe` (246,784), `pg_ctl.exe` (133,120). All three report
  `FileVersion=18.6`, `ProductName=PostgreSQL`, `ProductVersion=18.6`,
  `subsystem=3` (IMAGE_SUBSYSTEM_WINDOWS_CUI/console in the JSON), and **no
  certificate-table signature** (`security_directory_size=0`); tar mode is
  `0644` (Windows uses extension).
- Runtime DLLs are co-located in `bin/` (29 DLLs, including ICU, OpenSSL,
  libxml2, libpq, zlib/zstd/lz4, libintl); SQL extension/plugin DLLs are in
  `lib/` (91 DLLs). Core `imports_bundled_in_bin` checks only actual `bin/`
  files: `postgres.exe` imports its eight archive DLLs from `bin/`
  (`icuin77`, `icuuc77`, `libcrypto-3-x64`, `libintl-9`, `liblz4`,
  `libssl-3-x64`, `libxml2`, `libzstd`); `initdb.exe` imports `icuuc77`,
  `libintl-9`, `libpq`; `pg_ctl.exe` imports `libintl-9`, `libpq`.
- **Bundled archive does not include Visual C++ runtime DLLs**:
  `vcruntime140.dll`, `vcruntime140_1.dll`, `msvcp140.dll` are imported but
  absent. JSON exposes per-DLL `vc_runtime_importers` evidence: all three core
  executables import `VCRUNTIME140.dll`; `bin/icuin77.dll` and
  `bin/icuuc77.dll` import `MSVCP140.dll`, `VCRUNTIME140.dll` and
  `VCRUNTIME140_1.dll` (118 of the 123 PE files import a VC++ runtime DLL).
  Core executables therefore depend on the target Windows image having a
  compatible x64 VC++ runtime; static validation cannot resolve that or prove
  DLL loadability. Plugin DLLs also reference `postgres.exe` (expected runtime
  module) and optional language runtimes `perl542.dll`, `python313.dll`,
  `tcl86t.dll`; `postgres.exe` and `pdh.dll` are not counted as optional
  language runtimes.
- Historical study reported Windows zonky at ~24.2 MiB download, ~104.4 MiB
  installed, and `bin/postgres.exe` in CI; current archive matches those
  sizes and layout. Historical CI ran on a Windows runner; no native
  Windows execution was performed or verified here.

## Current code compatibility: source review from `75799cfc`

- **Program names now match.** At `75799cfc`, `crates/vibe/src/tool/local/`
  uses `program_path()` with `EXE_SUFFIX`, and
  `blackbox/src/postgres.rs` uses `exe()`/`EXE_SUFFIX`; on Windows both
  resolve `bin/postgres.exe`, `bin/initdb.exe`, `bin/pg_ctl.exe`, all present
  in this archive. There is no bare-name fallback.
- **Archive pins/mapping still absent.** `ARCHIVES` in both
  `crates/vibe/src/tool/local/download.rs` and `blackbox/src/postgres.rs`
  has only Linux and macOS entries; neither has a Windows `x86_64` →
  `windows-amd64` mapping or SHA-256. The downloaded hash above is therefore
  validation evidence only, not yet a product pin.
- **Source review of unpack compatibility:** the tool's `download.rs` rules
  appear to accept this archive's sizes, paths, types, links and required
  `.exe` files, subject to adding the Windows archive mapping/pin. Rig
  `unpack` follows the same jar → `.txz` → tar shape, but **no actual unpack
  with either the tool or rig was run**; its
  `programs_written_by_a_child` uses `crate::program::copy_program`
  (Unix-only `PermissionsExt` and `cp`), and local tool modules still contain
  Unix-only APIs/path handling. This static validation does not claim native
  Windows unpack/runtime support.
- **Windows paths:** archive member names are clean POSIX relative paths;
  current `download.rs` path confinement rejects traversal/prefix paths. The
  historical study's non-ASCII/known-folder findings remain outside archive
  validation: current `Settings::data_folder()` uses only absolute
  `XDG_DATA_HOME`/`HOME` (not a Windows known-folder API or ASCII fallback),
  and `download.rs`/`postgres.rs` retain Unix-oriented local-state handling.
  No native Windows path, ACL, process or service behavior was tested.

## Standard-user installation

**Read from source.** Microsoft documents [local deployment](https://learn.microsoft.com/en-us/cpp/windows/choosing-a-deployment-method?view=msvc-180)
beside the executables for per-user installations without administrator
rights. The publisher must service those private copies. The system-wide
redistributable installer requires administrator rights.
[Redistribution terms](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files?view=msvc-180)
restrict distribution of individual runtime binaries to licensed Visual
Studio users under the applicable license.

**Not verified.** The project's redistribution rights, the complete set of
runtime dependencies and startup on a clean Windows installation remain
open. The three observed imports alone cannot establish that set.

## Reproducible commands

The Linux recheck used Python 3 with `pefile` 2024.8.26.

```sh
set -eu
# Exact official fetch (no redirects, HTTPS only, <=40 MiB, no fallback).
url='https://repo1.maven.org/maven2/io/zonky/test/postgres/embedded-postgres-binaries-windows-amd64/18.6.0'
jar="$url/embedded-postgres-binaries-windows-amd64-18.6.0.jar"
cache_root="${XDG_CACHE_HOME:-$HOME/.cache}"
dir=$(mktemp -d "$cache_root/vm-40-windows-amd64-18.6.0.XXXXXX")
curl --fail --silent --show-error --location --max-redirs 0 --proto '=https' \
  --connect-timeout 15 --max-time 60 --max-filesize 4096 \
  --output "$dir/$(basename "$jar").sha256" "$jar.sha256"
curl --fail --silent --show-error --location --max-redirs 0 --proto '=https' \
  --connect-timeout 15 --max-time 600 --max-filesize 41943040 \
  --output "$dir/$(basename "$jar")" "$jar"
# The next command fails unless the published hash is one 64-hex token and
# matches the jar; it then streams the archive and prints the JSON summary.
expected=$(tr -d '[:space:]' < "$dir/$(basename "$jar").sha256" | tr 'A-F' 'a-f')
[ "$expected" = b7ef2d03588e0439f0d0a2250f43905f7464f1e96ace47703ceaf79094198150 ]
sha256sum "$dir/$(basename "$jar")"
python3 docs/research/windows-postgres-18.6.0-static-check.py \
  "$dir/$(basename "$jar")" --expected-sha256 "$expected"
```

## Limits

- No Windows binary was executed; no `initdb`, `pg_ctl`, `postgres`, DLL
  loading, ACL, console/service or file-permission behavior was run.
- No runtime availability check for `VCRUNTIME140.dll`/`MSVCP140.dll` or
  optional Perl/Python/Tcl runtimes; archive digest/path/PE checks cannot
  establish that a particular Windows installation has them.
- No code-signing validation beyond PE certificate-table absence; unsigned
  archive/binaries remain an office-machine deployment risk documented by the
  historical study.
- Archive compatibility with the tool/rig is **source review only**, not an
  actual unpack; no Windows binary, native installation or unpack with the
  tool/rig occurred.
- Primary network provenance is the Maven Central HTTPS URL and its
  `.sha256`; no alternate checksum/source was consulted. No product changes.
