//! Pin each storage directory without following links. Markers are empty
//! regular files: their names carry the installation and Application ids.
use std::fs::File;
use std::path::{Component, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fsync, mkdirat, openat, statat};
use rustix::io::{Errno, Result};

use super::{Locked, Problem, Repositories};
use crate::disk;

pub(super) const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    FirstStore,
    FirstRepository,
    Existing,
}

pub(super) struct Location {
    root: PathBuf,
    namespace: String,
    pub leaf: String,
    pub owner: String,
}

impl Location {
    pub fn new(namespace: &str, id: i64) -> std::result::Result<Self, Problem> {
        if id <= 0 || namespace.len() != 32 || !namespace.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Problem::Invalid);
        }
        let data = crate::config::settings()
            .data_folder()
            .ok_or(Problem::Busy)?;
        Ok(Self {
            root: data.join("vibe/git"),
            namespace: namespace.to_owned(),
            leaf: format!("{id}.git"),
            owner: format!(".vibe-owner-{namespace}-{id}"),
        })
    }

    pub fn parent(&self, access: Access) -> Result<File> {
        let mut dir = File::from(rustix::fs::open("/", DIRECTORY, Mode::empty())?);
        let mut parts = self.root.components();
        if parts.next() != Some(Component::RootDir) {
            return Err(Errno::INVAL);
        }
        for part in parts {
            let Component::Normal(segment) = part else {
                return Err(Errno::INVAL);
            };
            dir = directory(&dir, segment, access)?;
        }
        // Independent installations can share a data home. Each owns a
        // separate marker in the common root and a private namespace.
        let root_marker = format!(".vibe-root-{}", self.namespace);
        let marker = format!(".vibe-namespace-{}", self.namespace);
        if access == Access::FirstStore {
            mark(&dir, &root_marker)?;
        }
        verify(&dir, &root_marker)?;
        let parent = directory(&dir, self.namespace.as_ref(), access)?;
        if access == Access::FirstStore {
            mark_empty(&parent, &marker)?;
        }
        verify(&parent, &marker)?;
        Ok(parent)
    }

    fn acquire(self, access: Access) -> Result<Locked> {
        let parent = self.parent(access)?;
        let repo = directory(
            &parent,
            self.leaf.as_ref(),
            match access {
                Access::Existing => Access::Existing,
                _ => Access::FirstStore,
            },
        )?;
        repo.try_lock().map_err(|_| Errno::AGAIN)?;
        if access != Access::Existing {
            mark_empty(&repo, &self.owner)?;
        }
        verify(&repo, &self.owner)?;
        Ok(Locked {
            bare: self.root.join(self.namespace).join(self.leaf),
            _exclusive: repo,
        })
    }
}

fn directory(parent: &File, segment: &std::ffi::OsStr, access: Access) -> Result<File> {
    if access == Access::FirstStore {
        match mkdirat(
            parent,
            segment,
            Mode::from_raw_mode(disk::PRIVATE_FOLDER_RAW),
        ) {
            Ok(()) => fsync(parent)?,
            Err(Errno::EXIST) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(File::from(openat(
        parent,
        segment,
        DIRECTORY,
        Mode::empty(),
    )?))
}

pub(super) fn verify(dir: &File, marker: &str) -> Result<()> {
    let stat = statat(dir, marker, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_size != 0
        || stat.st_nlink != 1
    {
        return Err(Errno::INVAL);
    }
    Ok(())
}

fn mark_empty(dir: &File, marker: &str) -> Result<()> {
    match verify(dir, marker) {
        Err(Errno::NOENT) => (),
        result => return result,
    }
    for entry in Dir::read_from(dir)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            return Err(Errno::INVAL);
        }
    }
    mark(dir, marker)
}

fn mark(dir: &File, marker: &str) -> Result<()> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match openat(
        dir,
        marker,
        flags,
        Mode::from_raw_mode(disk::PRIVATE_FILE_RAW),
    ) {
        Ok(file) => fsync(file)?,
        Err(Errno::EXIST) => verify(dir, marker)?,
        Err(error) => return Err(error),
    }
    fsync(dir)
}

impl Repositories {
    pub(crate) async fn acquire(
        &self,
        namespace: &str,
        id: i64,
        access: Access,
    ) -> std::result::Result<Locked, Problem> {
        let location = Location::new(namespace, id)?;
        let (send, answer) = tokio::sync::oneshot::channel();
        {
            let mut jobs = self.0.lock();
            while jobs.try_join_next().is_some() {}
            if jobs.len() >= 2 {
                return Err(Problem::Busy);
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "owner: registry's Repositories set; bound: two Git workers including cancelled directory opens"
            )]
            let _worker = jobs.spawn_blocking(move || {
                drop(send.send(location.acquire(access)));
            });
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), answer)
            .await
            .map_err(|_| Problem::Busy)?
            .map_err(|_| Problem::Busy)?
            .map_err(|_| Problem::Busy)
    }
}
