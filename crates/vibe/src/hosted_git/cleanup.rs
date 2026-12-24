//! Expiry never invokes Git or opens a repository's configuration.
use std::fs::File;
use std::path::{Component, Path};
use std::time::Duration;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat};
use rustix::io::Errno;
use tokio::task::JoinSet;

use super::{Problem, repository};

/// Keep a timed-out filesystem operation charged to the retention worker
/// until it exits. Its result cannot authorize a later name release.
#[derive(Default)]
pub(crate) struct Cleanup(JoinSet<rustix::io::Result<bool>>);

impl Cleanup {
    pub(crate) async fn remove(&mut self, namespace: &str, id: i64) -> Result<bool, Problem> {
        if self.0.try_join_next().is_none() && !self.0.is_empty() {
            return Ok(false);
        }
        let bare = repository::location(namespace, id)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owner: retention worker's Cleanup set; bound: one directory traversal including timed-out work"
        )]
        let _worker = self.0.spawn_blocking(move || remove(&bare));
        match tokio::time::timeout(Duration::from_secs(2), self.0.join_next()).await {
            Ok(Some(Ok(Ok(done)))) => Ok(done),
            _ => Err(Problem::Busy),
        }
    }
}

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW);

fn remove(bare: &Path) -> rustix::io::Result<bool> {
    let parent = bare.parent().ok_or(Errno::INVAL)?;
    let leaf = bare.file_name().ok_or(Errno::INVAL)?;
    let mut dir = rustix::fs::open("/", DIRECTORY, Mode::empty())?;
    let mut parts = parent.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(Errno::INVAL);
    }
    for part in parts {
        let Component::Normal(segment) = part else {
            return Err(Errno::INVAL);
        };
        dir = match openat(&dir, segment, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) => return Ok(true),
            result => result?,
        };
    }

    let flags = AtFlags::SYMLINK_NOFOLLOW;
    let entry = match statat(&dir, leaf, flags) {
        Err(Errno::NOENT) => {
            rustix::fs::fsync(&dir)?;
            return Ok(true);
        }
        result => result?,
    };
    match FileType::from_raw_mode(entry.st_mode) {
        FileType::Symlink => unlinkat(&dir, leaf, AtFlags::empty())?,
        FileType::Directory => {
            let repo = File::from(openat(&dir, leaf, DIRECTORY, Mode::empty())?);
            if repo.try_lock().is_err() {
                return Ok(false);
            }
            let locked = rustix::fs::fstat(&repo)?;
            if locked.st_dev != entry.st_dev || locked.st_ino != entry.st_ino {
                return Err(Errno::AGAIN);
            }
            let mut remaining = 256;
            if !drain(&repo, 16, &mut remaining)? {
                return Ok(false);
            }
            let current = statat(&dir, leaf, flags)?;
            if current.st_dev != locked.st_dev || current.st_ino != locked.st_ino {
                return Err(Errno::AGAIN);
            }
            unlinkat(&dir, leaf, AtFlags::REMOVEDIR)?;
        }
        _ => return Err(Errno::INVAL),
    }
    rustix::fs::fsync(&dir)?;
    Ok(true)
}

/// A bare repository has shallow, platform-controlled directory names.
/// Stop on unexpected depth. Charge each visited entry, including descent,
/// and restart from the remaining tree on the next turn.
fn drain(dir: &File, depth: usize, remaining: &mut usize) -> rustix::io::Result<bool> {
    if depth == 0 {
        return Err(Errno::INVAL);
    }
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if *remaining == 0 {
            return Ok(false);
        }
        *remaining -= 1;
        let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            let child = File::from(openat(dir, name, DIRECTORY, Mode::empty())?);
            if !drain(&child, depth - 1, remaining)? {
                return Ok(false);
            }
            unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            unlinkat(dir, name, AtFlags::empty())?;
        }
    }
    Ok(true)
}
