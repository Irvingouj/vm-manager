//! The opt-in local frontend build. Git supplies bytes, never a checkout:
//! no filters, replacement objects, working files or pre-existing output.
//! The deploy's Scratch owns the result until the final upload ends.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::check::Manifest;
use super::child::{self, Kept};
use super::project_tools::Cx;
use super::{Ending, Exit};
use crate::disk;

// Chosen by the agent. Refuse an oversized listing or input set rather
// than silently building a prefix. Hold only one blob at a time.
const TREE_BYTES: usize = 4 * 1024 * 1024;
const INPUT_BYTES: usize = 100 * 1024 * 1024;
const INPUT_FILES: usize = 10_000;
const PUBLIC: &str = "public";

fn failed(step: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "static-build-failed",
        format!(
            "Static build failed: {step}. Check the committed frontend and run vibe deploy --build-static again"
        ),
    )
}

pub(super) fn missing_output() -> Ending {
    failed("npm run build must produce files in public/")
}

async fn git(
    cx: &Cx<'_>,
    repo: &super::source::Repository,
    args: &[&str],
    cap: usize,
) -> Result<Vec<u8>, Ending> {
    let args: Vec<_> = std::iter::once("--no-replace-objects")
        .chain(args.iter().copied())
        .map(OsStr::new)
        .collect();
    let ran = cx
        .git(repo, &args, Kept::up_to(cap), Kept::up_to(0))
        .await
        .map_err(|_| failed("cannot run git to read committed inputs"))?;
    if !ran.status.success() || ran.out.over {
        return Err(failed(
            "cannot read committed inputs within the Git size limits",
        ));
    }
    Ok(ran.out.into_bytes())
}

/// A direct SDK archive or a visible browser source. Paths are Git bytes,
/// not lossy text. No component can make a join leave the private root.
fn selected(path: &[u8]) -> bool {
    if matches!(path, b"package.json" | b"package-lock.json") {
        return true;
    }
    if let Some(archive) = path.strip_prefix(b".vibe/packages/vm-sdk-") {
        return !archive.contains(&b'/') && archive.ends_with(b".tgz");
    }
    path.strip_prefix(b"browser/").is_some_and(|tail| {
        tail.split(|&b| b == b'/')
            .all(|part| !part.is_empty() && !part.starts_with(b".") && part != b"node_modules")
    })
}

struct Blob {
    oid: String,
    mode: u32,
}

pub(super) struct Inputs {
    blobs: BTreeMap<PathBuf, Blob>,
}

impl Inputs {
    /// Before the SDK checks: a missing package is a build input failure.
    pub(super) async fn read(
        cx: &Cx<'_>,
        repo: &super::source::Repository,
    ) -> Result<Self, Ending> {
        // Without --full-tree, both pathspecs and results are relative to
        // the project, even when it is one directory of a larger repository.
        let tree = git(
            cx,
            repo,
            &[
                "ls-tree",
                "-rz",
                &repo.tip,
                "--",
                "package.json",
                "package-lock.json",
                "browser",
                ".vibe",
            ],
            TREE_BYTES,
        )
        .await?;
        let malformed = || failed("invalid git ls-tree output");
        let mut blobs = BTreeMap::new();
        for record in tree.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let mut parts = record.splitn(2, |&b| b == b'\t');
            let header = parts.next().ok_or_else(malformed)?;
            let path = parts.next().ok_or_else(malformed)?;
            let input = selected(path);
            if !input && !matches!(path, b"browser" | b".vibe" | b".vibe/packages") {
                continue;
            }
            let (oid, mode) = if let Some(oid) = header.strip_prefix(b"100644 blob ") {
                (oid, disk::PRIVATE_FILE)
            } else if let Some(oid) = header.strip_prefix(b"100755 blob ") {
                (oid, disk::PRIVATE_EXECUTABLE)
            } else {
                return Err(failed(
                    "committed inputs must be regular files, not links or submodules",
                ));
            };
            if !input {
                continue;
            }
            if oid.len() != 40 || !oid.iter().all(u8::is_ascii_hexdigit) {
                return Err(malformed());
            }
            let oid = std::str::from_utf8(oid).map_err(|_| malformed())?;
            if blobs.len() == INPUT_FILES {
                return Err(failed("too many committed frontend files"));
            }
            blobs.insert(
                PathBuf::from(OsStr::from_bytes(path)),
                Blob {
                    oid: oid.to_owned(),
                    mode,
                },
            );
        }
        if !blobs.contains_key(Path::new("package.json")) {
            return Err(failed("commit package.json"));
        }
        if !blobs.contains_key(Path::new("package-lock.json")) {
            return Err(failed("commit package-lock.json"));
        }
        Ok(Self { blobs })
    }

    pub(super) async fn build(
        self,
        cx: &Cx<'_>,
        repo: &super::source::Repository,
        manifest: &Manifest,
    ) -> Result<PathBuf, Ending> {
        let directory = manifest.static_files.as_ref().map(|s| s.directory.as_str());
        if directory != Some(PUBLIC) {
            return Err(failed("set static.directory to public in manifest.ts"));
        }
        let scratch = || failed("cannot prepare the private build directory");
        let base = fs::canonicalize(cx.own)
            .map_err(|_| scratch())?
            .join("frontend");
        let project = base.join("project");
        let home = base.join("home");
        let cache = base.join("cache");
        let tmp = base.join("tmp");
        for dir in [&base, &project, &home, &cache, &tmp] {
            disk::create_private_folder(dir).map_err(|_| scratch())?;
        }
        let mut left = INPUT_BYTES;
        for (path, Blob { oid, mode }) in self.blobs {
            let bytes = git(cx, repo, &["cat-file", "blob", &oid], left).await?;
            left = left.saturating_sub(bytes.len());
            let file = project.join(path);
            fs::create_dir_all(file.parent().ok_or_else(scratch)?).map_err(|_| scratch())?;
            disk::write_new_atomic(&file, &bytes, Some(mode)).map_err(|_| scratch())?;
        }

        let path = crate::config::settings()
            .tool_path
            .as_deref()
            .ok_or_else(|| failed("npm needs a PATH with absolute tool directories"))?;
        for (step, args) in [
            (
                "npm ci",
                &["ci", "--ignore-scripts", "--no-audit", "--no-fund"][..],
            ),
            ("npm run build", &["run", "build"][..]),
        ] {
            let mut command = tokio::process::Command::new("npm");
            command
                .current_dir(&project)
                .args(args)
                .env_clear()
                .env("PATH", path)
                .env("HOME", &home)
                .env("TMPDIR", &tmp)
                .env("npm_config_cache", &cache)
                .env("npm_config_userconfig", home.join("user.npmrc"))
                .env("npm_config_globalconfig", home.join("global.npmrc"));
            let ran = child::run_command(command, Kept::up_to(0), Kept::up_to(0))
                .await
                .map_err(|_| failed(step))?;
            if !ran.status.success() {
                return Err(failed(step));
            }
        }
        // Let the shared static check diagnose links and non-directories.
        if fs::symlink_metadata(project.join(PUBLIC))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(missing_output());
        }
        Ok(project)
    }
}
