//! `Cargo.toml`, `Cargo.lock` and `rust-toolchain.toml` read as TOML into
//! types, by the `toml` crate: no line of them is read as text. Included
//! with `#[path]` by the structure tests that need a manifest.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::BTreeMap;

use serde::Deserialize;

/// A dependency: a version string, or a table.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Dep {
    Version(String),
    Table(DepTable),
}

#[derive(Debug, Default, Deserialize)]
pub struct DepTable {
    pub package: Option<String>,
    pub version: Option<String>,
    #[serde(default)]
    pub workspace: bool,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(rename = "default-features")]
    pub default_features: Option<bool>,
}

impl Dep {
    /// The version asked for, when it says one.
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Version(v) => Some(v),
            Self::Table(t) => t.version.as_deref(),
        }
    }

    pub fn features(&self) -> &[String] {
        match self {
            Self::Version(_) => &[],
            Self::Table(t) => &t.features,
        }
    }

    /// `Some(false)` when default features are turned off.
    pub fn default_features(&self) -> Option<bool> {
        match self {
            Self::Version(_) => None,
            Self::Table(t) => t.default_features,
        }
    }

    fn package(&self) -> Option<&str> {
        match self {
            Self::Version(_) => None,
            Self::Table(t) => t.package.as_deref(),
        }
    }
}

type Deps = BTreeMap<String, Dep>;

#[derive(Debug, Default, Deserialize)]
struct Tables {
    #[serde(default)]
    dependencies: Deps,
    #[serde(default, rename = "dev-dependencies")]
    dev_dependencies: Deps,
    #[serde(default, rename = "build-dependencies")]
    build_dependencies: Deps,
}

#[derive(Debug, Default, Deserialize)]
struct WorkspacePackage {
    #[serde(rename = "rust-version")]
    rust_version: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Workspace {
    #[serde(default)]
    dependencies: Deps,
    #[serde(default)]
    package: WorkspacePackage,
}

#[derive(Debug, Default, Deserialize)]
struct Manifest {
    #[serde(flatten)]
    own: Tables,
    #[serde(default)]
    workspace: Workspace,
    #[serde(default)]
    target: BTreeMap<String, Tables>,
}

fn manifest(text: &str) -> Manifest {
    toml::from_str(text).unwrap_or_else(|e| panic!("a manifest that does not read as TOML: {e}"))
}

/// Every dependency of a manifest by its key and the package it names
/// (`package = ".."` renames), in every dependency table: its own, the
/// dev and build ones, the workspace's and each `[target.*]`'s.
pub fn dependency_tables(text: &str) -> Vec<(String, String, Dep)> {
    let manifest = manifest(text);
    let mut all: Vec<Tables> = vec![manifest.own];
    all.extend(manifest.target.into_values());
    let mut found = Vec::new();
    for tables in all {
        for deps in [
            tables.dependencies,
            tables.dev_dependencies,
            tables.build_dependencies,
        ] {
            for (key, dep) in deps {
                let real = dep.package().unwrap_or(&key).to_owned();
                found.push((key, real, dep));
            }
        }
    }
    for (key, dep) in manifest.workspace.dependencies {
        let real = dep.package().unwrap_or(&key).to_owned();
        found.push((key, real, dep));
    }
    found
}

/// The packages a manifest depends on, by real name with `_` read as `-`,
/// sorted and without repeats.
pub fn dependencies(text: &str) -> Vec<String> {
    let mut names: Vec<String> = dependency_tables(text)
        .into_iter()
        .map(|(_, real, _)| real.replace('_', "-"))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// A dependency of `[workspace.dependencies]` by its key.
pub fn workspace_dependency(text: &str, key: &str) -> Option<Dep> {
    manifest(text).workspace.dependencies.remove(key)
}

/// `[workspace.package] rust-version`.
pub fn rust_version(text: &str) -> Option<String> {
    manifest(text).workspace.package.rust_version
}

/// `[toolchain] channel` of `rust-toolchain.toml`.
pub fn toolchain_channel(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct File {
        toolchain: Toolchain,
    }
    #[derive(Deserialize)]
    struct Toolchain {
        channel: Option<String>,
    }
    let file: File = toml::from_str(text).unwrap_or_else(|e| panic!("rust-toolchain.toml: {e}"));
    file.toolchain.channel
}

/// A package of `Cargo.lock`.
#[derive(Debug, Deserialize)]
pub struct LockPackage {
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
}

/// The packages of a `Cargo.lock`.
pub fn lock_packages(text: &str) -> Vec<LockPackage> {
    #[derive(Deserialize)]
    struct Lock {
        #[serde(default)]
        package: Vec<LockPackage>,
    }
    let lock: Lock = toml::from_str(text).unwrap_or_else(|e| panic!("Cargo.lock: {e}"));
    lock.package
}

/// Every `path` a `clippy.toml` refuses, in any of its `disallowed-*` lists
/// (an entry is a path string or a table with `path`).
pub fn clippy_refused_paths(text: &str) -> Vec<String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Path(String),
        Table { path: String },
    }
    let all: BTreeMap<String, toml::Value> =
        toml::from_str(text).unwrap_or_else(|e| panic!("clippy.toml: {e}"));
    let mut paths = Vec::new();
    for (key, value) in all {
        if key.starts_with("disallowed-")
            && let Ok(entries) = value.try_into::<Vec<Entry>>()
        {
            for entry in entries {
                match entry {
                    Entry::Path(path) | Entry::Table { path } => paths.push(path),
                }
            }
        }
    }
    paths
}
