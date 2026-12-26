#!/usr/bin/env python3
"""Stream-inspect the pinned zonky Windows AMD64 PostgreSQL 18.6.0 jar.

No archive member is extracted to disk and no Windows binary is executed.
Decompression and entry counts use the same bounds as the current tool:
1 GiB decompressed, 20,000 entries; the jar itself is capped at 40 MiB for
this validation run. PE metadata is read in memory with pefile.
"""
import argparse
import collections
import hashlib
import json
import lzma
import os
import tarfile
import zipfile

MAX_PE_BYTES = 64 * 1024 * 1024
MAX_UNPACKED = 1024 * 1024 * 1024
MAX_ENTRIES = 20_000
WINDOWS_RESERVED = {
    "CON", "PRN", "AUX", "NUL",
    *(f"COM{i}" for i in range(1, 10)),
    *(f"LPT{i}" for i in range(1, 10)),
}
VCRUNTIME = {"vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"}
OPTIONAL_LANGUAGE_RUNTIMES = {"perl542.dll", "python313.dll", "tcl86t.dll"}


class Counted:
    def __init__(self, stream, limit, label):
        self.stream = stream
        self.limit = limit
        self.label = label
        self.total = 0

    def read(self, size=-1):
        data = self.stream.read(size)
        self.total += len(data)
        if self.total > self.limit:
            raise RuntimeError(f"{self.label} exceeded {self.limit} bytes")
        return data

    def readable(self):
        return True


def name_issues(name):
    issues = []
    parts = name.split("/")
    if name.startswith("/") or name.startswith("\\"):
        issues.append("absolute")
    if "\\" in name:
        issues.append("backslash")
    if ":" in name:
        issues.append("colon")
    if ".." in parts:
        issues.append("parent")
    if any(part == "" for part in parts):
        issues.append("empty-component")
    if any(part.endswith((" ", ".")) for part in parts):
        issues.append("trailing-dot-or-space")
    if any(ord(char) < 32 or ord(char) == 127 or ord(char) > 127 for char in name):
        issues.append("non-printable-or-non-ascii")
    for part in parts:
        stem = part.split(".")[0].upper()
        if stem in WINDOWS_RESERVED:
            issues.append("windows-reserved-name")
            break
    return issues



def inspect_pe(name, data, size):
    """Parse one PE image in memory; never execute or write it."""
    import pefile
    try:
        image = pefile.PE(data=data, fast_load=False)
        imports = []
        for entry in getattr(image, "DIRECTORY_ENTRY_IMPORT", []):
            imports.append(entry.dll.decode("ascii", "replace"))
        delay = []
        for entry in getattr(image, "DIRECTORY_ENTRY_DELAY_IMPORT", []):
            delay.append(entry.dll.decode("ascii", "replace"))
        version_values = {}
        if hasattr(image, "FileInfo"):
            for group in image.FileInfo:
                for info in group:
                    if getattr(info, "Key", b"") == b"StringFileInfo":
                        for table in info.StringTable:
                            for key, value in table.entries.items():
                                key_text = key.decode("utf-8", "replace")
                                if key_text in ("FileVersion", "ProductName", "ProductVersion"):
                                    version_values[key_text] = value.decode("utf-8", "replace")
        security = image.OPTIONAL_HEADER.DATA_DIRECTORY[
            pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_SECURITY"]
        ]
        return {
            "machine": hex(image.FILE_HEADER.Machine),
            "subsystem": image.OPTIONAL_HEADER.Subsystem,
            "security_directory_size": security.Size,
            "imports": sorted(imports),
            "delay_imports": sorted(delay),
            "versions": version_values,
            "size": size,
        }
    except Exception as error:  # malformed PE is reportable evidence
        return {"error": str(error), "size": size}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("jar")
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--max-jar-bytes", type=int, default=40 * 1024 * 1024)
    args = parser.parse_args()
    jar_path = os.path.abspath(args.jar)
    jar_size = os.stat(jar_path).st_size
    if jar_size > args.max_jar_bytes:
        raise SystemExit(f"jar is {jar_size} bytes, over {args.max_jar_bytes}")
    digest = hashlib.sha256()
    with open(jar_path, "rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    actual_sha = digest.hexdigest()
    expected_sha = args.expected_sha256.lower()
    if actual_sha != expected_sha:
        raise SystemExit(f"sha256 mismatch: expected {expected_sha}, got {actual_sha}")

    names = []
    entries = []
    pe = {}
    archive_dlls = set()
    types = collections.Counter()
    total_size = 0
    txz_names = []
    with zipfile.ZipFile(jar_path) as jar:
        jar_entries = [
            {"name": item.filename, "size": item.file_size,
             "compressed": item.compress_size, "compress_type": item.compress_type}
            for item in jar.infolist()
        ]
        txz_names = [item.filename for item in jar.infolist() if item.filename.endswith(".txz")]
        if len(txz_names) != 1:
            raise SystemExit(f"expected one .txz, got {txz_names!r}")
        raw = jar.open(txz_names[0], "r")
        compressed = Counted(raw, 256 * 1024 * 1024, "compressed .txz stream")
        decoded = Counted(lzma.LZMAFile(compressed, "rb"), MAX_UNPACKED, "decompressed xz stream")
        with tarfile.open(fileobj=decoded, mode="r|") as tar:
            for member in tar:
                if len(entries) >= MAX_ENTRIES:
                    raise SystemExit(f"more than {MAX_ENTRIES} tar entries")
                name = member.name
                names.append(name)
                total_size += member.size
                if total_size > MAX_UNPACKED:
                    raise SystemExit(f"tar entries exceed {MAX_UNPACKED} bytes")
                kind = "symlink" if member.issym() else "hardlink" if member.islnk() else \
                    "directory" if member.isdir() else "file" if member.isfile() else \
                    f"other:{member.type!r}"
                types[kind] += 1
                entries.append({"name": name, "size": member.size, "type": kind,
                                "mode": oct(member.mode)})
                lower = name.lower()
                if kind == "file" and lower.endswith(".dll"):
                    archive_dlls.add(os.path.basename(lower))
                if kind == "file" and lower.endswith((".exe", ".dll")):
                    if member.size > MAX_PE_BYTES:
                        raise SystemExit(f"PE member exceeds {MAX_PE_BYTES}: {name}")
                    data = tar.extractfile(member).read(member.size + 1)
                    if len(data) != member.size:
                        raise SystemExit(f"short read for {name}")
                    pe[name] = inspect_pe(name, data, member.size)
        raw.close()

    folded = collections.defaultdict(list)
    path_issues = []
    for name in names:
        issues = name_issues(name)
        if issues:
            path_issues.append({"name": name, "issues": issues})
        folded[name.casefold()].append(name)
    duplicates = [group for group in folded.values() if len(group) > 1]
    exact_duplicates = [name for name, n in collections.Counter(names).items() if n > 1]
    files = {entry["name"] for entry in entries if entry["type"] == "file"}
    dirs = {entry["name"].rstrip("/") for entry in entries if entry["type"] == "directory"}
    file_dir_conflicts = sorted(files & dirs)
    bin_dlls = {
        os.path.basename(name.lower()) for name in files
        if name.startswith("bin/") and name.lower().endswith(".dll")
    }
    non_bundled = sorted({
        dll.lower()
        for info in pe.values() if "imports" in info
        for dll in info["imports"] + info.get("delay_imports", [])
        if dll.lower() not in archive_dlls
    })
    core = ["bin/postgres.exe", "bin/initdb.exe", "bin/pg_ctl.exe"]
    core_info = {}
    for name in core:
        info = pe.get(name, {})
        core_info[name] = {
            "present": name in files,
            "size": info.get("size"),
            "subsystem": info.get("subsystem"),
            "imports": info.get("imports", []),
            "imports_bundled_in_bin": [
                dll for dll in info.get("imports", [])
                if dll.lower() in bin_dlls
            ],
            "imports_not_bundled_in_bin": [
                dll for dll in info.get("imports", [])
                if dll.lower() not in bin_dlls
            ],
            "versions": info.get("versions", {}),
            "security_directory_size": info.get("security_directory_size"),
            "mode": next(entry["mode"] for entry in entries if entry["name"] == name),
        }
    summary = {
        "jar": os.path.basename(jar_path),
        "jar_bytes": jar_size,
        "jar_sha256": actual_sha,
        "jar_entries": jar_entries,
        "txz_names": txz_names,
        "txz_compressed_bytes_read": compressed.total,
        "xz_decompressed_bytes_read": decoded.total,
        "tar_entries": len(entries),
        "tar_total_member_bytes": total_size,
        "tar_types": dict(types),
        "top_level_dirs": sorted({name.split("/")[0] for name in names}),
        "max_path_length": max(len(name) for name in names),
        "max_depth": max(len(name.strip("/").split("/")) for name in names),
        "non_ascii_or_control_names": sum(
            any(ord(c) < 32 or ord(c) == 127 or ord(c) > 127 for c in n) for n in names
        ),
        "path_issues": path_issues,
        "exact_duplicates": exact_duplicates,
        "casefold_collisions": duplicates,
        "file_dir_conflicts": file_dir_conflicts,
        "links_or_other_types": [entry for entry in entries if entry["type"] not in ("file", "directory")],
        "windows_reserved_paths": [
            entry["name"] for entry in entries if "windows-reserved-name" in name_issues(entry["name"])
        ],
        "pe_files": len(pe),
        "pe_parse_errors": [name for name, info in pe.items() if "error" in info],
        "pe_machines": dict(collections.Counter(info.get("machine") for info in pe.values())),
        "pe_non_amd64": [
            {"name": name, "machine": info.get("machine")}
            for name, info in pe.items() if info.get("machine") != "0x8664"
        ],
        "pe_with_security_directory": [
            name for name, info in pe.items() if info.get("security_directory_size", 0) != 0
        ],
        "bin_executables": core,
        "core": core_info,
        "bin_dll_count": len(bin_dlls),
        "lib_dll_count": sum(1 for name in files if name.startswith("lib/") and name.lower().endswith(".dll")),
        "archive_dll_basenames": len(archive_dlls),
        "non_bundled_import_names": non_bundled,
        "runtime_not_bundled": sorted(name for name in non_bundled if name in VCRUNTIME),
        "optional_language_runtimes_not_bundled": sorted(
            name for name in non_bundled if name in OPTIONAL_LANGUAGE_RUNTIMES
        ),
        "vc_runtime_importers": {
            name: sorted(
                dll for dll in info.get("imports", []) + info.get("delay_imports", [])
                if dll.lower() in VCRUNTIME
            )
            for name, info in sorted(pe.items())
            if any(dll.lower() in VCRUNTIME for dll in info.get("imports", []) + info.get("delay_imports", []))
        },
    }
    print(json.dumps(summary, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
