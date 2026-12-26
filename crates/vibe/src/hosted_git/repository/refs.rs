//! Read-only validation of refs and HEAD before repository recovery writes.
use std::io::ErrorKind;
use std::path::Path;

use rustix::fs::OFlags;
use tokio::fs;
use tokio::io::AsyncReadExt;

use super::super::{Problem, commit};

const REF_BATCH: usize = 128;
const REF_FILE_BYTES: usize = 41;
const REF_ENTRY_FACTOR: usize = 4;
const REF_ENTRY_SLACK: usize = 64;
const HEAD_TARGET: &str = "ref: refs/heads/main";

enum EntryRule {
    Directory(&'static str),
    Main,
    Tip,
}

impl EntryRule {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Directory(expected) => name == *expected,
            Self::Main => name == "main",
            Self::Tip => commit(name),
        }
    }
}

struct DirectoryRule {
    path: &'static str,
    entries: &'static [EntryRule],
}

const DIRECTORIES: [DirectoryRule; 5] = [
    DirectoryRule {
        path: "refs",
        entries: &[
            EntryRule::Directory("heads"),
            EntryRule::Directory("tags"),
            EntryRule::Directory("vibe"),
        ],
    },
    DirectoryRule {
        path: "refs/heads",
        entries: &[EntryRule::Main],
    },
    DirectoryRule {
        path: "refs/tags",
        entries: &[],
    },
    DirectoryRule {
        path: "refs/vibe",
        entries: &[EntryRule::Directory("tips")],
    },
    DirectoryRule {
        path: "refs/vibe/tips",
        entries: &[EntryRule::Tip],
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitRule {
    Main,
    Tip,
}

enum EntryDecision {
    Directory,
    Commit(CommitRule),
}

/// Borrows the locked repository path for the whole scan, so the lock and its
/// location cannot move or drop while a batch iterator is alive.
pub(crate) struct RefScan<'a> {
    bare: &'a Path,
    limits: RefLimits,
    push_rows: usize,
    visited: usize,
    registered: usize,
    directory: usize,
    current: Option<OpenDir>,
}

struct OpenDir {
    rule: usize,
    entries: fs::ReadDir,
}

impl<'a> RefScan<'a> {
    pub(super) async fn open(bare: &'a Path, push_rows: usize) -> Result<Self, Problem> {
        let limits = RefLimits::for_rows(push_rows)?;
        check_head(bare, push_rows).await?;
        check_packed_refs(bare).await?;
        Ok(Self {
            bare,
            limits,
            push_rows,
            visited: 0,
            registered: 0,
            directory: 0,
            current: None,
        })
    }

    /// At most 128 validated commits per batch; an empty result ends the scan.
    pub(crate) async fn next_batch(&mut self) -> Result<Option<Vec<String>>, Problem> {
        let mut batch = Vec::new();
        while batch.len() < REF_BATCH {
            let Some(oid) = self.next_commit().await? else {
                break;
            };
            batch.push(oid);
        }
        if batch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(batch))
        }
    }

    async fn next_commit(&mut self) -> Result<Option<String>, Problem> {
        loop {
            let mut open = match self.current.take() {
                Some(open) => open,
                None => match self.open_next_directory().await? {
                    Some(open) => open,
                    None => return Ok(None),
                },
            };
            let entry = match next_ref_entry(&mut open.entries).await? {
                Some(entry) => entry,
                None => continue,
            };
            self.limits.visit(&mut self.visited)?;
            if ignored_lock(&entry) {
                self.current = Some(open);
                continue;
            }
            let spec = DIRECTORIES.get(open.rule).ok_or(Problem::Busy)?;
            match classify(spec, &entry, self.push_rows)? {
                EntryDecision::Directory => {
                    self.current = Some(open);
                    continue;
                }
                EntryDecision::Commit(rule) => {
                    self.limits.register(&mut self.registered)?;
                    let oid = read_ref_commit(&entry.path).await?;
                    if rule == CommitRule::Tip && oid != entry.name {
                        return Err(Problem::Busy);
                    }
                    self.current = Some(open);
                    return Ok(Some(oid));
                }
            }
        }
    }

    async fn open_next_directory(&mut self) -> Result<Option<OpenDir>, Problem> {
        while let Some(spec) = DIRECTORIES.get(self.directory) {
            let rule = self.directory;
            self.directory += 1;
            let path = self.bare.join(spec.path);
            if let Some(entries) = optional_ref_dir(&path).await? {
                return Ok(Some(OpenDir { rule, entries }));
            }
        }
        Ok(None)
    }
}

fn classify(
    spec: &DirectoryRule,
    entry: &RefEntry,
    push_rows: usize,
) -> Result<EntryDecision, Problem> {
    let rule = spec
        .entries
        .iter()
        .find(|rule| rule.matches(&entry.name))
        .ok_or(Problem::Busy)?;
    match rule {
        EntryRule::Directory(_) => {
            if !entry.file_type.is_dir() {
                return Err(Problem::Busy);
            }
            Ok(EntryDecision::Directory)
        }
        EntryRule::Main => {
            if push_rows == 0 || !entry.file_type.is_file() {
                return Err(Problem::Busy);
            }
            Ok(EntryDecision::Commit(CommitRule::Main))
        }
        EntryRule::Tip => {
            if push_rows == 0 || !entry.file_type.is_file() {
                return Err(Problem::Busy);
            }
            Ok(EntryDecision::Commit(CommitRule::Tip))
        }
    }
}

struct RefEntry {
    name: String,
    file_type: std::fs::FileType,
    path: std::path::PathBuf,
}

struct RefLimits {
    registered: usize,
    entries: usize,
}

impl RefLimits {
    /// One registered loose ref per authoritative hosted push row plus main;
    /// four visited entries per row plus a fixed allowance for the legal
    /// directories and stale `.lock` files. Overflow refuses safely.
    fn for_rows(push_rows: usize) -> Result<Self, Problem> {
        let registered = push_rows.checked_add(1).ok_or(Problem::Busy)?;
        let entries = push_rows
            .checked_add(2)
            .and_then(|rows| rows.checked_mul(REF_ENTRY_FACTOR))
            .and_then(|rows| rows.checked_add(REF_ENTRY_SLACK))
            .ok_or(Problem::Busy)?;
        Ok(Self {
            registered,
            entries,
        })
    }

    fn visit(&self, visited: &mut usize) -> Result<(), Problem> {
        *visited = (*visited)
            .checked_add(1)
            .filter(|count| *count <= self.entries)
            .ok_or(Problem::Busy)?;
        Ok(())
    }

    fn register(&self, registered: &mut usize) -> Result<(), Problem> {
        *registered = (*registered)
            .checked_add(1)
            .filter(|count| *count <= self.registered)
            .ok_or(Problem::Busy)?;
        Ok(())
    }
}

async fn optional_ref_dir(path: &Path) -> Result<Option<fs::ReadDir>, Problem> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path)
            .await
            .map(Some)
            .map_err(|_| Problem::Busy),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(Problem::Busy),
    }
}

async fn next_ref_entry(entries: &mut fs::ReadDir) -> Result<Option<RefEntry>, Problem> {
    let Some(entry) = entries.next_entry().await.map_err(|_| Problem::Busy)? else {
        return Ok(None);
    };
    let file_type = entry.file_type().await.map_err(|_| Problem::Busy)?;
    let name = entry.file_name().to_str().ok_or(Problem::Busy)?.to_owned();
    Ok(Some(RefEntry {
        name,
        file_type,
        path: entry.path(),
    }))
}

fn ignored_lock(entry: &RefEntry) -> bool {
    entry.name.ends_with(".lock") && entry.file_type.is_file()
}

async fn check_head(bare: &Path, push_rows: usize) -> Result<(), Problem> {
    let path = bare.join("HEAD");
    match fs::symlink_metadata(&path).await {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if push_rows == 0 {
                return Ok(());
            }
            return Err(Problem::Busy);
        }
        Ok(metadata) if metadata.is_file() => (),
        _ => return Err(Problem::Busy),
    }
    let bytes = read_file_bounded(&path, HEAD_TARGET.len() + 1).await?;
    let text = std::str::from_utf8(&bytes).map_err(|_| Problem::Busy)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text != HEAD_TARGET {
        return Err(Problem::Busy);
    }
    Ok(())
}

async fn check_packed_refs(bare: &Path) -> Result<(), Problem> {
    match fs::symlink_metadata(bare.join("packed-refs")).await {
        Ok(metadata) if metadata.is_file() && metadata.len() == 0 => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err(Problem::Busy),
    }
}

async fn read_ref_commit(path: &Path) -> Result<String, Problem> {
    let bytes = read_file_bounded(path, REF_FILE_BYTES).await?;
    let text = std::str::from_utf8(&bytes).map_err(|_| Problem::Busy)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    if !commit(text) {
        return Err(Problem::Busy);
    }
    Ok(text.to_owned())
}

async fn read_file_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, Problem> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(path)
        .await
        .map_err(|_| Problem::Busy)?;
    let metadata = file.metadata().await.map_err(|_| Problem::Busy)?;
    let limit = u64::try_from(limit).map_err(|_| Problem::Busy)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(Problem::Busy);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Problem::Busy)?;
    if u64::try_from(bytes.len()).map_err(|_| Problem::Busy)? > limit {
        return Err(Problem::Busy);
    }
    Ok(bytes)
}
