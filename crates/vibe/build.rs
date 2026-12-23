//! What `vibe new` carries into a new project that is made from the
//! repository at build time (blackbox/CONTRACT.md, "What a new project
//! holds"), so that it cannot drift from what the gate tested and the build
//! needs neither `npm` nor `node`:
//!
//! - the SDK's package (`sdk/`) as the tarball `npm pack` would make of it,
//!   the same bytes every time: `package.json` and what its `files` names (a
//!   file, or a folder with every file under it but `node_modules` and names
//!   beginning with `.`; a name that is not there fails the build), in the
//!   order of their paths, under `package/`, each with mode `0644`, owner and group `0`, and the fixed
//!   time npm itself gives every entry; gzip'd with no name and no time;
//! - the versions a new project's `package.json` names: the SDK's own (its
//!   workspace version and a digest of its files) and, from the root's `package-lock.json`, those of
//!   `drizzle-orm`, `drizzle-kit`, `typescript` and `esbuild`.
//!
//! Cargo runs this again when anything under `sdk/` or the lock file
//! changes, so a change to the SDK reaches the next build of the binary.
//! A missing file or version fails the build with a message that says
//! which.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf, StripPrefixError};
use std::process::ExitCode;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, GzBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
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
    #[error("cannot write the bundled SDK's package.json: {0}")]
    WritePackage(serde_json::Error),
    #[error("sdk/package.json does not name the package @vm/sdk")]
    NotTheSdk,
    #[error("sdk/package.json has no `files`: it names what the package holds")]
    NoFiles,
    #[error("sdk/package.json: `files` names {name}, and there is no such file or folder in sdk/")]
    FileMissing { name: String },
    #[error("sdk/package.json: `files` names {name}, which is not a name inside sdk/")]
    FileOutside { name: String },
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

#[expect(
    clippy::disallowed_methods,
    reason = "a build script is told its folders by cargo in the environment; it is not the program, whose one reader is crate::config"
)]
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

    let package_path = sdk.join("package.json");
    let original = fs::read(&package_path).map_err(|source| Failed::Read {
        path: package_path.display().to_string(),
        source,
    })?;
    let mut package: Package =
        serde_json::from_slice(&original).map_err(|source| Failed::NotJson {
            path: package_path.display().to_string(),
            source,
        })?;
    let sdk_version = package.version.as_deref().ok_or(Failed::NoSdkVersion)?;
    if package.name.as_deref() != Some("@vm/sdk") {
        return Err(Failed::NotTheSdk);
    }

    let lock = read_json(&lock)?;
    // The versions reach the program as compile-time environment variables
    // (`env!` in `tool/template.rs`), not as a file it includes.
    println!("cargo::rustc-env=VIBE_WORKSPACE_SDK={sdk_version}");
    for (name, constant) in LOCKED {
        let version = lock
            .get("packages")
            .and_then(|p| p.get(format!("node_modules/{name}")))
            .and_then(|p| p.get("version"))
            .and_then(Value::as_str)
            .ok_or(Failed::NotLocked { name })?;
        println!("cargo::rustc-env=VIBE_VERSION_{constant}={version}");
    }

    // Hash the repository's bytes, including the original package.json.
    // Pack that same snapshot, changing only the version in its metadata.
    let mut files = BTreeMap::from([("package.json".to_owned(), original)]);
    for relative in package_files(&sdk, package.files.as_deref().ok_or(Failed::NoFiles)?)? {
        let bytes = fs::read(sdk.join(&relative)).map_err(|source| Failed::ReadSdkFile {
            relative: relative.clone(),
            source,
        })?;
        files.insert(relative, bytes);
    }
    let mut hash = Sha256::new();
    for (relative, bytes) in &files {
        hash.update(relative.as_bytes());
        hash.update([0]);
        hash.update(Sha256::digest(bytes));
    }
    let version = format!("{sdk_version}-sdk.h{:x}", hash.finalize());
    println!("cargo::rustc-env=VIBE_VERSION_SDK={version}");
    package.version = Some(version);
    files.insert(
        "package.json".to_owned(),
        serde_json::to_vec(&package).map_err(Failed::WritePackage)?,
    );
    let tarball = tarball(&files)?;
    // npm verifies the compressed archive, not the source digest in its version.
    let integrity = STANDARD.encode(Sha512::digest(&tarball));
    println!("cargo::rustc-env=VIBE_SDK_INTEGRITY=sha512-{integrity}");
    fs::write(out.join("vm-sdk.tgz"), tarball).map_err(|source| Failed::Write {
        what: "the SDK's tarball",
        source,
    })?;
    Ok(())
}

/// What the build reads of `sdk/package.json`: its name, its version and the
/// names the package holds (npm's `files`).
#[derive(Deserialize, Serialize)]
struct Package {
    name: Option<String>,
    version: Option<String>,
    files: Option<Vec<String>>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// Every file `names` gives, itself or under the folder it is.
fn package_files(sdk: &Path, names: &[String]) -> Result<Vec<String>, Failed> {
    let mut files = Vec::new();
    for name in names {
        let name = name.trim_end_matches('/');
        if name.is_empty()
            || name.starts_with('/')
            || name
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(Failed::FileOutside {
                name: name.to_owned(),
            });
        }
        let path = sdk.join(name);
        let meta = fs::symlink_metadata(&path).map_err(|_| Failed::FileMissing {
            name: name.to_owned(),
        })?;
        if meta.is_dir() {
            let mut inside = Vec::new();
            walk(sdk, &path, &mut inside)?;
            files.extend(inside);
        } else if meta.is_file() {
            files.push(name.to_owned());
        } else {
            return Err(Failed::FileMissing {
                name: name.to_owned(),
            });
        }
    }
    Ok(files)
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

fn tarball(files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, Failed> {
    let gzip = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::default());
    let mut archive = tar::Builder::new(gzip);
    archive.mode(tar::HeaderMode::Deterministic);
    for (relative, bytes) in files {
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
