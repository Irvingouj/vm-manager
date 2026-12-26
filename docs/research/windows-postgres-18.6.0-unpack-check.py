#!/usr/bin/env python3
"""Exercise the e40b2084 product unpacker on the verified Windows jar.

Offline disposable research harness for #40. The product code is sliced by
fixed line ranges from files whose SHA-256 is pinned below, without parsing or
rewriting. Python checks the copied jar, supervises the thin Rust child, and
checks the extracted tree while the child holds the cleanup guard live.
"""
import argparse
import hashlib
import json
import os
import re
import selectors
import shutil
import stat
import subprocess
import tempfile
import time
from pathlib import Path

EXPECTED = "b7ef2d03588e0439f0d0a2250f43905f7464f1e96ace47703ceaf79094198150"
PRODUCT_COMMIT = "e40b2084262da05ed007d190d4e1adf2ed40bea9"
PRODUCT_FILES = {
    "crates/vibe/src/tool/local/download.rs": (
        "87235ca48926deb1f77b205136bbe08d2b67d8cf1bcba1ccd4c56c2140cd654d",
        [
            ("MAX_UNPACKED_BYTES", 121, 121),
            ("MAX_ENTRIES", 124, 124),
            ("Unpacking", 167, 171),
            ("impl Drop for Unpacking", 175, 179),
            ("Refused", 317, 344),
            ("unpack", 687, 772),
            ("depth_of", 775, 785),
            ("stays_inside", 788, 802),
        ],
    ),
    "crates/vibe/src/disk.rs": (
        "a110d1b01acaf40576a6f3674579d1f4fcab6af966a99fbf8fcc360d3d14733e",
        [
            ("PRIVATE_FOLDER", 46, 46),
            ("create_private_folder", 109, 111),
        ],
    ),
}
UNPACKED_WAIT = 60
RELEASE_WAIT = 30
BUILD_WAIT = 300


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def cgroup_limit():
    lines = Path("/proc/self/cgroup").read_text().splitlines()
    cg = next(line.split("::", 1)[1] for line in lines if line.startswith("0::"))
    base = Path("/sys/fs/cgroup") / cg.lstrip("/")
    return (
        (base / "memory.max").read_text().strip(),
        (base / "memory.swap.max").read_text().strip(),
    )


def read_slices(repo: Path):
    extracted = {}
    report = []
    for relative, (expected_hash, ranges) in PRODUCT_FILES.items():
        source_path = repo / relative
        actual_hash = sha256_of(source_path)
        if actual_hash != expected_hash:
            raise SystemExit(
                f"product source differs from {PRODUCT_COMMIT}: {relative} "
                f"sha256 {actual_hash}, expected {expected_hash}"
            )
        text = source_path.read_text()
        lines = text.splitlines()
        pieces = []
        for name, start, end in ranges:
            snippet = "\n".join(lines[start - 1 : end])
            if not snippet:
                raise SystemExit(f"empty source slice: {relative} {name}")
            pieces.append(snippet)
            report.append(f"{relative} {name} {start}-{end} ({len(snippet)} bytes)")
        extracted[relative] = pieces
    return extracted, report


def rust_source(extracted):
    download = "\n\n".join(extracted["crates/vibe/src/tool/local/download.rs"])
    disk = "\n\n".join(extracted["crates/vibe/src/disk.rs"])
    return '''#![forbid(unsafe_code)]
use std::process::ExitCode;

mod disk {
    use std::fs::DirBuilder;
    use std::io;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::Path;

__DISK__
}

mod check {
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::path::{Component, Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

__DOWNLOAD__

    #[derive(Debug)]
    enum Failed {
        Refused(Refused),
        Io {
            path: PathBuf,
            what: &'static str,
            error: std::io::Error,
        },
        Stopped,
        UnpackTimeout,
    }

    impl std::fmt::Display for Failed {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Failed::Refused(error) => write!(f, "refused: {error}"),
                Failed::Io { path, what, error } => {
                    write!(f, "{} cannot be {what}: {error}", path.display())
                }
                Failed::Stopped => write!(f, "stopped"),
                Failed::UnpackTimeout => write!(f, "unpack timeout"),
            }
        }
    }

    pub(super) fn run() -> ExitCode {
        let mut args = std::env::args().skip(1);
        let (Some(jar), Some(work)) = (args.next(), args.next()) else {
            eprintln!("usage: unpack-check <jar> <work-dir>");
            return ExitCode::from(2);
        };
        if args.next().is_some() {
            eprintln!("usage: unpack-check <jar> <work-dir>");
            return ExitCode::from(2);
        }
        let jar = PathBuf::from(jar);
        let work = PathBuf::from(work);
        let guard = Unpacking {
            folder: work.join("stage"),
            stop: AtomicBool::new(false),
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        if let Err(error) = unpack(&jar, &guard.folder, &guard.stop, deadline) {
            eprintln!("unpack failed: {error}");
            return ExitCode::FAILURE;
        }
        println!("unpacked");
        if std::io::stdout().flush().is_err() {
            eprintln!("cannot flush stdout");
            return ExitCode::FAILURE;
        }
        let mut release = [0; 8];
        match std::io::stdin().read_exact(&mut release) {
            Ok(()) if &release == b"release\\n" => {}
            _ => {
                eprintln!("expected release on stdin");
                return ExitCode::FAILURE;
            }
        }
        drop(guard);
        println!("cleaned");
        if std::io::stdout().flush().is_err() {
            eprintln!("cannot flush stdout");
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    check::run()
}
'''.replace("__DISK__", disk).replace("__DOWNLOAD__", download)


def read_line_bounded(stream, timeout):
    selector = selectors.DefaultSelector()
    selector.register(stream, selectors.EVENT_READ)
    data = b""
    deadline = time.monotonic() + timeout
    try:
        while not data.endswith(b"\n"):
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise TimeoutError(f"no complete line within {timeout}s")
            if len(data) >= 64:
                raise RuntimeError("unexpectedly long child marker")
            chunk = os.read(stream.fileno(), 64 - len(data))
            if not chunk:
                break
            data += chunk
        return data
    finally:
        selector.close()


def mode_map(modes):
    return {f"{mode:04o}": count for mode, count in sorted(modes.items())}


def inspect_tree(stage: Path):
    root_mode = stat.S_IMODE(stage.lstat().st_mode)
    canonical_root = stage.resolve(strict=True)
    counts = {"files": 0, "dirs": 0, "links_or_other": 0, "bytes": 0}
    exe_files = 0
    dll_files = 0
    violations = 0
    file_modes = {}
    dir_modes = {}
    pending = [stage]
    while pending:
        current = pending.pop()
        entries = sorted(os.scandir(current), key=lambda entry: entry.name)
        for entry in entries:
            path = Path(entry.path)
            meta = path.lstat()
            mode = stat.S_IMODE(meta.st_mode)
            if not path.resolve(strict=True).is_relative_to(canonical_root):
                violations += 1
                continue
            if stat.S_ISDIR(meta.st_mode):
                counts["dirs"] += 1
                dir_modes[mode] = dir_modes.get(mode, 0) + 1
                pending.append(path)
            elif stat.S_ISREG(meta.st_mode):
                counts["files"] += 1
                counts["bytes"] += meta.st_size
                file_modes[mode] = file_modes.get(mode, 0) + 1
                if entry.name.endswith(".exe"):
                    exe_files += 1
                if entry.name.endswith(".dll"):
                    dll_files += 1
            else:
                counts["links_or_other"] += 1
    if root_mode != 0o700 or counts != {
        "files": 1495,
        "dirs": 76,
        "links_or_other": 0,
        "bytes": 109_426_239,
    } or exe_files != 3 or dll_files != 120 or violations != 0:
        raise RuntimeError(
            f"tree mismatch: root_mode={root_mode:04o} {counts} "
            f"exe={exe_files} dll={dll_files} violations={violations}"
        )
    required = [
        ("bin/postgres.exe", 10_266_624),
        ("bin/initdb.exe", 246_784),
        ("bin/pg_ctl.exe", 133_120),
    ]
    required_rows = []
    for relative, expected_size in required:
        path = stage / relative
        meta = path.lstat()
        canonical = path.resolve(strict=True)
        inside = canonical.is_relative_to(canonical_root)
        if not stat.S_ISREG(meta.st_mode) or meta.st_size != expected_size or not inside:
            raise RuntimeError(f"required program mismatch: {relative}")
        required_rows.append(
            {
                "path": relative,
                "size": meta.st_size,
                "mode": f"{stat.S_IMODE(meta.st_mode):04o}",
            }
        )
    return {
        "staging_root_mode": f"{root_mode:04o}",
        "files": counts["files"],
        "directories_excluding_root": counts["dirs"],
        "total_file_bytes": counts["bytes"],
        "exe_files": exe_files,
        "dll_files": dll_files,
        "links_or_other": counts["links_or_other"],
        "confinement_violations": violations,
        "file_modes": mode_map(file_modes),
        "directory_modes": mode_map(dir_modes),
        "required_executables": required_rows,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--jar", required=True)
    parser.add_argument("--expected-sha256", default=EXPECTED)
    args = parser.parse_args()
    source_jar = Path(args.jar).resolve()
    if not source_jar.is_file() or source_jar.stat().st_size != 25_366_735:
        raise SystemExit("expected the 25,366,735-byte Windows AMD64 jar")
    expected = args.expected_sha256.strip().lower()
    if expected != EXPECTED or not re.fullmatch(r"[0-9a-f]{64}", expected):
        raise SystemExit(f"expected SHA-256 must be {EXPECTED}")
    if os.getpriority(os.PRIO_PROCESS, 0) != 19:
        raise SystemExit("must run with nice 19")
    memory_max, swap_max = cgroup_limit()
    if memory_max == "max" or int(memory_max) > 2 * 1024 * 1024 * 1024:
        raise SystemExit(f"must run under systemd memory cap <= 2G, got {memory_max}")
    if swap_max != "0":
        raise SystemExit(f"must run with MemorySwapMax=0, got {swap_max}")

    repo = Path(__file__).resolve().parents[2]
    extracted, sliced = read_slices(repo)
    cache_root = Path(os.environ.get("XDG_CACHE_HOME", str(Path.home() / ".cache")))
    scratch = Path(tempfile.mkdtemp(prefix="vm-40-unpack-check.", dir=cache_root))
    os.chmod(scratch, 0o700)
    child = None
    try:
        if stat.S_IMODE(scratch.stat().st_mode) != 0o700:
            raise SystemExit("scratch is not private")
        copied_jar = scratch / "input.jar"
        shutil.copyfile(source_jar, copied_jar)
        os.chmod(copied_jar, 0o600)
        copied_hash = sha256_of(copied_jar)
        if copied_hash != expected:
            raise SystemExit(
                f"copied jar hash mismatch: expected {expected}, got {copied_hash}"
            )
        copied_bytes = copied_jar.stat().st_size
        work = scratch / "work"
        work.mkdir(mode=0o700)

        project = scratch / "harness"
        (project / "src").mkdir(parents=True, mode=0o700)
        (project / "Cargo.toml").write_text(
            """[package]
name = "vm-unpack-check"
version = "0.0.0"
edition = "2024"

[dependencies]
zip = { version = "=9.5.1", default-features = false, features = ["deflate-flate2"] }
flate2 = "=1.1.11"
liblzma = { version = "=0.4.9", default-features = false, features = ["static"] }
tar = { version = "=0.4.46", default-features = false }
thiserror = "=2.0.21"

[profile.dev]
debug = 0
"""
        )
        (project / "src/main.rs").write_text(rust_source(extracted))

        env = os.environ.copy()
        env["CARGO_NET_OFFLINE"] = "true"
        env["CARGO_BUILD_JOBS"] = "1"
        env["CARGO_TARGET_DIR"] = str(scratch / "target")
        print(f"product_source_commit={PRODUCT_COMMIT}")
        for relative, (expected_hash, _) in PRODUCT_FILES.items():
            print(f"product_source_sha256[{relative}]={expected_hash}")
        for row in sliced:
            print(f"source_slice={row}")
        print(f"scratch_mode=0700")
        print(f"cgroup_memory_max={memory_max}")
        print(f"cgroup_swap_max={swap_max}")
        print(f"nice={os.getpriority(os.PRIO_PROCESS, 0)}")
        print(f"cargo_build_jobs={env['CARGO_BUILD_JOBS']}")
        print(f"cargo_offline={env['CARGO_NET_OFFLINE']}")
        print(f"copied_jar_bytes={copied_bytes}")
        print(f"copied_jar_sha256={copied_hash}")
        subprocess.run(
            ["cargo", "build", "--offline"],
            cwd=project,
            env=env,
            check=True,
            timeout=BUILD_WAIT,
        )

        binary = scratch / "target/debug/vm-unpack-check"
        child = subprocess.Popen(
            [str(binary), str(copied_jar), str(work)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        line = read_line_bounded(child.stdout, UNPACKED_WAIT)
        if line != b"unpacked\n":
            child.wait(timeout=5)
            stderr = child.stderr.read().decode(errors="replace")
            raise RuntimeError(
                f"child failed before unpacked: rc={child.returncode} "
                f"stdout={line!r} stderr={stderr!r}"
            )
        if child.poll() is not None:
            raise RuntimeError("child exited instead of waiting for release")
        stage = work / "stage"
        entries = sorted(entry.name for entry in work.iterdir())
        if entries != ["stage"]:
            raise RuntimeError(f"work parent has unexpected entries: {entries}")
        result = inspect_tree(stage)
        result.update(
            {
                "product_source_commit": PRODUCT_COMMIT,
                "copied_jar_bytes": copied_bytes,
                "copied_jar_sha256": copied_hash,
                "child_alive_during_inspection": child.poll() is None,
                "work_parent_entries": entries,
            }
        )

        child.stdin.write(b"release\n")
        child.stdin.flush()
        child.stdin.close()
        release_line = read_line_bounded(child.stdout, RELEASE_WAIT)
        child.wait(timeout=10)
        stderr = child.stderr.read().decode(errors="replace")
        if child.returncode != 0 or release_line != b"cleaned\n":
            raise RuntimeError(
                f"child cleanup failed: rc={child.returncode} "
                f"stdout={release_line!r} stderr={stderr!r}"
            )
        stage_removed = not stage.exists()
        work_empty = not any(work.iterdir())
        if not stage_removed or not work_empty:
            raise RuntimeError(
                f"staging cleanup failed: removed={stage_removed} empty={work_empty}"
            )
        result.update(
            {
                "rust_release_lines": ["unpacked", "cleaned"],
                "cleanup_stage_removed": stage_removed,
                "cleanup_work_empty": work_empty,
            }
        )
        print(json.dumps(result, indent=2, sort_keys=True))
    finally:
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=5)
        if child is not None:
            for stream in (child.stdin, child.stdout, child.stderr):
                if stream is not None and not stream.closed:
                    stream.close()
        shutil.rmtree(scratch, ignore_errors=True)
        if scratch.exists():
            raise SystemExit(f"scratch cleanup failed: {scratch}")
        print("scratch_removed=true")


if __name__ == "__main__":
    main()
