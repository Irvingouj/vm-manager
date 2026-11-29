//! What `vibe new` carries into a new project that is made from the
//! repository at build time (blackbox/CONTRACT.md, "What a new project
//! holds"), so that it cannot drift from what the gate tested and the build
//! needs neither `npm` nor `node`:
//!
//! - the SDK's package (`sdk/`) as the tarball `npm pack` would make of it,
//!   the same bytes every time: every file of the folder but `node_modules`
//!   and names beginning with `.`, in the order of their paths, under
//!   `package/`, each with mode `0644`, owner and group `0`, and the fixed
//!   time npm itself gives every entry; gzip'd with no name and no time;
//! - the versions a new project's `package.json` names: the SDK's own (from
//!   `sdk/package.json`) and, from the root's `package-lock.json`, those of
//!   `drizzle-orm`, `drizzle-kit`, `typescript` and `esbuild`.
//!
//! Cargo runs this again when anything under `sdk/` or the lock file
//! changes, so a change to the SDK reaches the next build of the binary.
//! A missing file or version fails the build with a message that says
//! which.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf, StripPrefixError};
use std::process::ExitCode;

use flate2::{Compression, GzBuilder};
use serde_json::Value;
use thiserror::Error;

/// The time npm gives every entry of a tarball it packs:
/// 1985-10-26T08:15:00Z.
const NPM_ENTRY_TIME: u64 = 499_162_500;

/// The packages whose locked version a new project's `package.json` names,
/// with the name of the constant each becomes.
const LOCKED: [(&str, &str); 4] = [
    ("drizzle-orm", "DRIZZLE_ORM"),
    ("drizzle-kit", "DRIZZLE_KIT"),
    ("typescript", "TYPESCRIPT"),
    ("esbuild", "ESBUILD"),
];

/// Why the build stops: each message says what to put right.
#[derive(Debug, Error)]
enum Failed {
    #[error("{0} is not set")]
    NotSet(&'static str),
    #[error("crates/vibe is not two folders below the repository's root")]
    NoRoot,
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("{path} is not JSON: {source}")]
    NotJson {
        path: String,
        source: serde_json::Error,
    },
    #[error("sdk/package.json has no version")]
    NoSdkVersion,
    #[error("sdk/package.json does not name the package @vm/sdk")]
    NotTheSdk,
    #[error(
        "package-lock.json has no version of node_modules/{name}: add {name} to the npm workspace and run npm install"
    )]
    NotLocked { name: &'static str },
    #[error("cannot write {what}: {source}")]
    Write {
        what: &'static str,
        source: std::io::Error,
    },
    #[error("a name in {dir} is not UTF-8")]
    NotUtf8 { dir: String },
    #[error("{path}: {source}")]
    NotUnderRoot {
        path: String,
        source: StripPrefixError,
    },
    #[error("cannot read sdk/{relative}: {source}")]
    ReadSdkFile {
        relative: String,
        source: std::io::Error,
    },
    #[error("sdk/{relative} cannot be named in a tarball: {source}")]
    Unnamable {
        relative: String,
        source: std::io::Error,
    },
    #[error("sdk/{relative} is too large")]
    TooLarge { relative: String },
    #[error("cannot add sdk/{relative} to the tarball: {source}")]
    Append {
        relative: String,
        source: std::io::Error,
    },
    #[error("cannot finish the tarball: {0}")]
    Finish(std::io::Error),
}

/// A failed build prints what it always did: `Error: ` and the message as
/// Rust writes a string in `Debug`, and ends with status 1.
fn main() -> ExitCode {
    match build() {
        Ok(()) => ExitCode::SUCCESS,
        Err(failed) => {
            eprintln!("Error: {:?}", failed.to_string());
            ExitCode::FAILURE
        }
    }
}

fn build() -> Result<(), Failed> {
    let crate_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").ok_or(Failed::NotSet("CARGO_MANIFEST_DIR"))?,
    );
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or(Failed::NotSet("OUT_DIR"))?);
    let root = crate_dir
        .parent()
        .and_then(Path::parent)
        .ok_or(Failed::NoRoot)?;
    let sdk = root.join("sdk");
    let lock = root.join("package-lock.json");
    println!("cargo::rerun-if-changed={}", sdk.display());
    println!("cargo::rerun-if-changed={}", lock.display());
    println!("cargo::rerun-if-changed=build.rs");

    let package = read_json(&sdk.join("package.json"))?;
    let sdk_version = package
        .get("version")
        .and_then(Value::as_str)
        .ok_or(Failed::NoSdkVersion)?;
    if package.get("name").and_then(Value::as_str) != Some("@vm/sdk") {
        return Err(Failed::NotTheSdk);
    }

    let lock = read_json(&lock)?;
    let mut versions = format!(
        "/// The SDK's version, as `sdk/package.json` gives it.\npub const SDK: &str = {};\n",
        quoted(sdk_version)
    );
    for (name, constant) in LOCKED {
        let version = lock
            .get("packages")
            .and_then(|p| p.get(format!("node_modules/{name}")))
            .and_then(|p| p.get("version"))
            .and_then(Value::as_str)
            .ok_or(Failed::NotLocked { name })?;
        versions.push_str(&format!(
            "/// The version of `{name}` in the root's `package-lock.json`.\npub const {constant}: &str = {};\n",
            quoted(version)
        ));
    }
    fs::write(out.join("versions.rs"), versions).map_err(|source| Failed::Write {
        what: "versions.rs",
        source,
    })?;

    let mut files = Vec::new();
    walk(&sdk, &sdk, &mut files)?;
    files.sort();
    let tarball = tarball(&sdk, &files)?;
    fs::write(out.join("vm-sdk.tgz"), tarball).map_err(|source| Failed::Write {
        what: "the SDK's tarball",
        source,
    })?;
    Ok(())
}

fn read_json(path: &Path) -> Result<Value, Failed> {
    let text = fs::read_to_string(path).map_err(|source| Failed::Read {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| Failed::NotJson {
        path: path.display().to_string(),
        source,
    })
}

/// `text` as a Rust string literal.
fn quoted(text: &str) -> String {
    format!("{text:?}")
}

/// Every file under `dir`, by path relative to `root` with `/` between
/// names; not `node_modules`, not a name beginning with `.`, not a link.
fn walk(root: &Path, dir: &Path, files: &mut Vec<String>) -> Result<(), Failed> {
    let unreadable = |source| Failed::Read {
        path: dir.display().to_string(),
        source,
    };
    let entries = fs::read_dir(dir).map_err(unreadable)?;
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| Failed::NotUtf8 {
            dir: dir.display().to_string(),
        })?;
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type().map_err(|source| Failed::Read {
            path: path.display().to_string(),
            source,
        })?;
        if kind.is_dir() {
            walk(root, &path, files)?;
        } else if kind.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|source| Failed::NotUnderRoot {
                    path: path.display().to_string(),
                    source,
                })?;
            let parts: Vec<&str> = relative
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .collect();
            files.push(parts.join("/"));
        }
    }
    Ok(())
}

fn tarball(sdk: &Path, files: &[String]) -> Result<Vec<u8>, Failed> {
    let gzip = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::default());
    let mut archive = tar::Builder::new(gzip);
    archive.mode(tar::HeaderMode::Deterministic);
    for relative in files {
        let bytes = fs::read(sdk.join(relative)).map_err(|source| Failed::ReadSdkFile {
            relative: relative.clone(),
            source,
        })?;
        let mut header = tar::Header::new_ustar();
        header
            .set_path(format!("package/{relative}"))
            .map_err(|source| Failed::Unnamable {
                relative: relative.clone(),
                source,
            })?;
        header.set_size(u64::try_from(bytes.len()).map_err(|_| Failed::TooLarge {
            relative: relative.clone(),
        })?);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(NPM_ENTRY_TIME);
        header.set_cksum();
        archive
            .append(&header, bytes.as_slice())
            .map_err(|source| Failed::Append {
                relative: relative.clone(),
                source,
            })?;
    }
    let mut gzip = archive.into_inner().map_err(Failed::Finish)?;
    gzip.flush().map_err(Failed::Finish)?;
    gzip.finish().map_err(Failed::Finish)
}
