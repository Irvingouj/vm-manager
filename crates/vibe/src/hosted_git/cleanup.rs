//! Expiry never invokes Git or opens a repository's configuration.
use std::fs::File;
use std::time::Duration;

use rustix::fs::{AtFlags, Dir, FileType, Mode, openat, statat, unlinkat};
use rustix::io::Errno;
use tokio::task::JoinSet;

use super::{
    Access, Problem,
    store::{DIRECTORY, Location, verify},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    Draining,
    Drained,
    Gone,
}

/// Keep a timed-out filesystem operation charged to the retention worker
/// until it exits. Its result cannot authorize a later name release.
#[derive(Default)]
pub(crate) struct Cleanup(JoinSet<rustix::io::Result<Removal>>);

impl Cleanup {
    pub(crate) async fn remove(
        &mut self,
        namespace: &str,
        id: i64,
        phase: Removal,
    ) -> Result<Removal, Problem> {
        if self.0.try_join_next().is_none() && !self.0.is_empty() {
            return Ok(Removal::Draining);
        }
        let location = Location::new(namespace, id)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owner: retention worker's Cleanup set; bound: one directory traversal including timed-out work"
        )]
        let _worker = self.0.spawn_blocking(move || remove(&location, phase));
        match tokio::time::timeout(Duration::from_secs(2), self.0.join_next()).await {
            Ok(Some(Ok(Ok(done)))) => Ok(done),
            _ => Err(Problem::Busy),
        }
    }
}

fn remove(location: &Location, phase: Removal) -> rustix::io::Result<Removal> {
    let dir = location.parent(Access::Existing)?;
    let leaf = location.leaf.as_str();
    let repo = match openat(&dir, leaf, DIRECTORY, Mode::empty()) {
        Err(Errno::NOENT) if phase == Removal::Drained => {
            rustix::fs::fsync(&dir)?;
            return Ok(Removal::Gone);
        }
        result => File::from(result?),
    };
    if repo.try_lock().is_err() {
        return Ok(Removal::Draining);
    }
    let locked = rustix::fs::fstat(&repo)?;
    let current = statat(&dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
    if current.st_dev != locked.st_dev || current.st_ino != locked.st_ino {
        return Err(Errno::AGAIN);
    }
    let marker = location.owner.as_str();
    if phase == Removal::Draining {
        verify(&repo, marker)?;
        if !drain(&repo, 16, &mut 256, Some(marker))? {
            return Ok(Removal::Draining);
        }
        rustix::fs::fsync(&repo)?;
        return Ok(Removal::Drained);
    }
    // Only a committed drain can authorize removing the last marker. A
    // crash here can leave an empty directory, or no directory at all.
    // Never resume recursive deletion under this authorization.
    match verify(&repo, marker) {
        Ok(()) => unlinkat(&repo, marker, AtFlags::empty())?,
        Err(Errno::NOENT) => (),
        Err(error) => return Err(error),
    }
    unlinkat(&dir, leaf, AtFlags::REMOVEDIR)?;
    rustix::fs::fsync(&dir)?;
    Ok(Removal::Gone)
}

/// A bare repository has shallow, platform-controlled directory names.
/// Stop on unexpected depth. Charge each visited entry, including descent,
/// and restart from the remaining tree on the next turn.
fn drain(
    dir: &File,
    depth: usize,
    remaining: &mut usize,
    keep: Option<&str>,
) -> rustix::io::Result<bool> {
    if depth == 0 {
        return Err(Errno::INVAL);
    }
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..")
            || keep.is_some_and(|marker| marker.as_bytes() == name.to_bytes())
        {
            continue;
        }
        if *remaining == 0 {
            return Ok(false);
        }
        *remaining -= 1;
        let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            let child = File::from(openat(dir, name, DIRECTORY, Mode::empty())?);
            if !drain(&child, depth - 1, remaining, None)? {
                return Ok(false);
            }
            unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            unlinkat(dir, name, AtFlags::empty())?;
        }
    }
    Ok(true)
}
