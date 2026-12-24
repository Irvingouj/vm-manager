//! The Application row lock serializes these operations across processes.
//! Only install packs named by a committed push. A receive-pack always
//! runs in a disposable bare repository, never against the published refs.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use tokio::fs;
use tokio::process::Command;

use super::{
    OBJECTS, Outcome, PACK_BYTES, Problem, Request, Service, Snapshot, Tip, check_sizes, command,
    commit, import, run,
};

const MAIN: &str = "refs/heads/main";
const ZERO: &str = "0000000000000000000000000000000000000000";
const ADVERTISEMENT: usize = 64 * 1024;
const RPC_BYTES: usize = 16 * 1024 * 1024;

pub(crate) struct Locked {
    bare: PathBuf,
    // Also exclude a worker still unwinding after its SQL session was lost.
    _exclusive: std::fs::File,
}

pub(super) fn location(namespace: &str, id: i64) -> Result<PathBuf, Problem> {
    if namespace.len() != 32 || !namespace.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Problem::Invalid);
    }
    let data = crate::config::settings()
        .data_folder()
        .ok_or(Problem::Busy)?;
    Ok(data
        .join("vibe")
        .join("git")
        .join(namespace)
        .join(format!("{id}.git")))
}

impl Locked {
    pub(crate) async fn acquire(namespace: &str, id: i64) -> Result<Self, Problem> {
        let bare = location(namespace, id)?;
        crate::disk::private_tree(&bare).await?;
        let exclusive = fs::File::open(&bare).await?.into_std().await;
        exclusive.try_lock().map_err(|_| Problem::Busy)?;
        Ok(Self {
            bare,
            _exclusive: exclusive,
        })
    }

    /// Only the latest transaction can still be waiting for installation.
    /// Check even packs unreachable from the present main after a force push.
    pub(crate) async fn check_installed(&self, hash: &str) -> Result<(), Problem> {
        let pack = self.bare.join("objects/pack");
        for ext in ["pack", "idx"] {
            let file = fs::symlink_metadata(pack.join(format!("pack-{hash}.{ext}"))).await?;
            if !file.is_file() || file.len() == 0 {
                return Err(Problem::Busy);
            }
        }
        Ok(())
    }
}

pub(super) struct Repository {
    bare: PathBuf,
    _exclusive: std::fs::File,
    current: Option<Tip>,
}

impl Repository {
    pub(super) async fn serve(&self, scratch: &Path, request: Request) -> Result<Outcome, Problem> {
        match request {
            Request::Discover(service) => self.advertise(service).await,
            Request::Upload(input) => {
                let output = run(
                    command(&self.bare).args(["upload-pack", "--stateless-rpc", "."]),
                    Some(input),
                    RPC_BYTES,
                )
                .await?;
                Ok(Outcome::Reply(Bytes::from(output)))
            }
            Request::Receive(input) => self.receive(scratch, input).await,
            Request::Publish {
                expected,
                tip,
                pack,
            } => {
                if expected.as_deref() != self.head() {
                    return Err(Problem::Stale);
                }
                // The tool promises a self-contained pack with no other refs.
                import(scratch, &tip, pack).await?;
                self.prepare(scratch, tip, None).await
            }
            Request::Checkout(selected) => self.checkout(selected.as_deref()).await,
            Request::Reconcile => Ok(Outcome::Reply(Bytes::new())),
        }
    }

    fn head(&self) -> Option<&str> {
        self.current.as_ref().map(|tip| tip.git_commit.as_str())
    }

    pub(super) async fn recover(snapshot: Snapshot) -> Result<Self, Problem> {
        let Locked { bare, _exclusive } = snapshot.locked;
        if snapshot.current.is_none() {
            // HEAD can precede other entries on disk after an interrupted
            // init. Reinitialization is idempotent only before first push.
            remove_stale_lock(&bare, "config").await?;
            remove_stale_lock(&bare, "HEAD").await?;
            init(&bare).await?;
            sync(&bare.join("HEAD")).await?;
            sync(&bare.join("config")).await?;
            for sub in ["objects/pack", "objects", "refs/heads", "refs"] {
                sync(&bare.join(sub)).await?;
            }
            // Sync the directory entries up through the installation's root.
            for parent in bare.ancestors().take(5) {
                sync(parent).await?;
            }
        } else if !fs::try_exists(bare.join("HEAD")).await? {
            return Err(Problem::Busy);
        }
        let repo = Self {
            bare,
            _exclusive,
            current: snapshot.current,
        };
        repo.reconcile().await?;
        // At this point all committed links and refs are durable. The
        // remaining tree includes Git's temporary files and reverse indexes.
        let pending = repo.bare.join("pending");
        if fs::try_exists(&pending).await? {
            fs::remove_dir_all(pending).await?;
            sync(&repo.bare).await?;
        }
        Ok(repo)
    }

    /// Install both immutable files before changing either ref. A crash
    /// between any two steps is repaired by repeating them under the lock.
    async fn reconcile(&self) -> Result<(), Problem> {
        let Some(tip) = &self.current else {
            return Ok(());
        };
        if let Some(hash) = &tip.new_pack {
            let pending = self.bare.join("pending/pack");
            let installed = self.bare.join("objects/pack");
            for ext in ["pack", "idx"] {
                let file = format!("pack-{hash}.{ext}");
                let target = installed.join(&file);
                if !fs::try_exists(&target).await? {
                    fs::hard_link(pending.join(file), &target).await?;
                }
                let metadata = fs::symlink_metadata(target).await?;
                if !metadata.is_file() || metadata.len() == 0 {
                    return Err(Problem::Busy);
                }
            }
            sync(&installed).await?;
        }
        // The two protected refs are written only here. Git's automatic
        // maintenance, reflogs and all other writers are disabled.
        let history = format!("refs/vibe/tips/{}", tip.git_commit);
        if !fs::try_exists(self.bare.join(&history)).await? {
            self.set_ref(&history, &tip.git_commit).await?;
        }
        for sub in ["refs/vibe/tips", "refs/vibe", "refs"] {
            sync(&self.bare.join(sub)).await?;
        }
        let main = self.bare.join(MAIN);
        if !fs::try_exists(&main).await?
            || fs::read_to_string(&main).await?.trim() != tip.git_commit
        {
            self.set_ref(MAIN, &tip.git_commit).await?;
        }
        sync(&self.bare.join("refs/heads")).await?;
        Ok(())
    }

    async fn set_ref(&self, reference: &str, tip: &str) -> Result<(), Problem> {
        // Nobody else may update this repository under the Application
        // lock. A killed update-ref may have left its private lockfile.
        remove_stale_lock(&self.bare, reference).await?;
        run(
            command(&self.bare).args(["update-ref", reference, tip]),
            None,
            0,
        )
        .await?;
        Ok(())
    }

    async fn advertise(&self, service: Service) -> Result<Outcome, Problem> {
        let program = match service {
            Service::Upload => "upload-pack",
            Service::Receive => "receive-pack",
        };
        // Protocol v0, including for clients offering an upgrade to v2.
        let refs = run(
            command(&self.bare).args([program, "--stateless-rpc", "--advertise-refs", "."]),
            None,
            ADVERTISEMENT,
        )
        .await?;
        let line = format!("# service={}\n", service.word());
        let mut output = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
        output.extend_from_slice(&refs);
        Ok(Outcome::Reply(Bytes::from(output)))
    }

    async fn receive(&self, scratch: &Path, input: Bytes) -> Result<Outcome, Problem> {
        // remote-curl probes a chunked upload with just a flush packet.
        if input.as_ref() == b"0000" {
            return Ok(Outcome::Reply(Bytes::new()));
        }
        let tip = update(&input, self.head().unwrap_or(ZERO))?;
        init(scratch).await?;
        if let Some(old) = self.head() {
            run(
                self.staging(scratch)?.args(["update-ref", MAIN, old]),
                None,
                0,
            )
            .await?;
        }
        let report = run(
            self.staging(scratch)?
                .args(["receive-pack", "--stateless-rpc", "."]),
            Some(input),
            ADVERTISEMENT,
        )
        .await?;
        // receive-pack can exit zero with a per-ref rejection. Require
        // the requested transition in the private refs before publishing.
        let actual = run(
            self.staging(scratch)?.args(["rev-parse", "--verify", MAIN]),
            None,
            41,
        )
        .await?;
        if actual.strip_suffix(b"\n") != Some(tip.as_bytes()) {
            return Err(Problem::Invalid);
        }
        self.prepare(scratch, tip, Some(Bytes::from(report))).await
    }

    fn staging(&self, scratch: &Path) -> Result<Command, Problem> {
        let objects =
            std::env::join_paths([self.bare.join("objects")]).map_err(|_| Problem::Busy)?;
        let mut cmd = command(scratch);
        cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
        Ok(cmd)
    }

    async fn prepare(
        &self,
        scratch: &Path,
        git_commit: String,
        report: Option<Bytes>,
    ) -> Result<Outcome, Problem> {
        // Re-enumerate the selected commit. Neither extra objects offered
        // in a native push nor duplicates in a tool pack become durable.
        let reachable = run(
            self.staging(scratch)?.args([
                "rev-list",
                "--objects",
                "--no-object-names",
                &git_commit,
            ]),
            None,
            OBJECTS * 41,
        )
        .await?;
        let reachable = Bytes::from(reachable);
        let sizes = run(
            self.staging(scratch)?
                .args(["cat-file", "--batch-check=%(objectsize)"]),
            Some(Bytes::clone(&reachable)),
            OBJECTS * 21,
        )
        .await?;
        check_sizes(&sizes)?;
        let tree = run(
            self.staging(scratch)?
                .args(["ls-tree", "-rt", "--format=%(objectsize)", &git_commit]),
            None,
            OBJECTS * 21,
        )
        .await?;
        check_sizes(&tree)?;
        // A native delta pack can be much smaller than the self-contained
        // pack used by `vibe clone`. Check that transport's bound too.
        // Discard this transient output; only missing objects are journaled.
        if report.is_some() {
            checkout_pack(self.staging(scratch)?, &git_commit).await?;
        }
        let present = run(
            command(&self.bare).args(["cat-file", "--batch-check=%(objectname)"]),
            Some(reachable),
            OBJECTS * 50,
        )
        .await?;
        let mut missing = Vec::new();
        for line in present.split(|b| *b == b'\n') {
            if let Some(oid) = line.strip_suffix(b" missing") {
                missing.extend_from_slice(oid);
                missing.push(b'\n');
            }
        }
        let new_pack = if missing.is_empty() {
            None
        } else {
            let bytes = run(
                self.staging(scratch)?.args([
                    "pack-objects",
                    "--stdout",
                    "--window=0",
                    "--no-reuse-object",
                    "--no-reuse-delta",
                ]),
                Some(Bytes::from(missing)),
                RPC_BYTES,
            )
            .await?;
            Some(self.journal(scratch, Bytes::from(bytes)).await?)
        };
        Ok(Outcome::Published {
            tip: Tip {
                git_commit,
                new_pack,
            },
            reply: report.unwrap_or_default(),
        })
    }

    /// Only the most recent transaction can need this journal. Its pack
    /// was linked and synced by reconcile before we reached this point.
    async fn journal(&self, scratch: &Path, bytes: Bytes) -> Result<String, Problem> {
        let pending = self.bare.join("pending");
        let packs = pending.join("pack");
        crate::disk::private_tree(&packs).await?;
        let result = run(
            self.staging(scratch)?
                .env("GIT_OBJECT_DIRECTORY", &pending)
                .args(["index-pack", "--stdin", "--strict", "--threads=1"]),
            Some(bytes),
            46,
        )
        .await?;
        let hash = std::str::from_utf8(&result)
            .ok()
            .and_then(|s| s.strip_prefix("pack\t"))
            .and_then(|s| s.strip_suffix('\n'))
            .filter(|s| commit(s))
            .ok_or(Problem::Invalid)?;
        for ext in ["pack", "idx"] {
            sync(&packs.join(format!("pack-{hash}.{ext}"))).await?;
        }
        for directory in [&packs, &pending, &self.bare] {
            sync(directory).await?;
        }
        Ok(hash.to_owned())
    }

    async fn checkout(&self, selected: Option<&str>) -> Result<Outcome, Problem> {
        let tip = selected
            .or_else(|| self.head())
            .filter(|s| commit(s))
            .ok_or(Problem::Missing)?;
        if !fs::try_exists(self.bare.join("refs/vibe/tips").join(tip)).await? {
            return Err(Problem::Missing);
        }
        let pack = checkout_pack(command(&self.bare), tip).await?;
        Ok(Outcome::Checkout {
            git_commit: tip.to_owned(),
            pack: Bytes::from(pack),
        })
    }
}

async fn checkout_pack(mut git: Command, tip: &str) -> Result<Vec<u8>, Problem> {
    run(
        git.args([
            "pack-objects",
            "--stdout",
            "--revs",
            "--window=0",
            "--no-reuse-object",
            "--no-reuse-delta",
        ]),
        Some(Bytes::from(format!("{tip}\n"))),
        PACK_BYTES,
    )
    .await
}

async fn remove_stale_lock(bare: &Path, reference: &str) -> Result<(), Problem> {
    match fs::remove_file(bare.join(format!("{reference}.lock"))).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn init(path: &Path) -> Result<(), Problem> {
    run(
        command(path).args([
            "init",
            "--bare",
            "-q",
            "--template=",
            "--initial-branch=main",
            "--object-format=sha1",
        ]),
        None,
        0,
    )
    .await?;
    Ok(())
}

async fn sync(path: &Path) -> Result<(), Problem> {
    fs::File::open(path).await?.sync_all().await?;
    Ok(())
}

/// A single v0 update command followed by the command-list flush.
/// Refuse extra commands before handing any part of the request to Git.
fn update(bytes: &[u8], expected: &str) -> Result<String, Problem> {
    let digits = bytes.get(..4).ok_or(Problem::Invalid)?;
    let (high, low) = digits.split_at(2);
    let len = usize::from(u16::from_be_bytes([
        crate::hex::byte(high).ok_or(Problem::Invalid)?,
        crate::hex::byte(low).ok_or(Problem::Invalid)?,
    ]));
    let line = bytes
        .get(4..len)
        .filter(|_| bytes.get(len..len + 4) == Some(b"0000"))
        .ok_or(Problem::Invalid)?;
    let fields = line.split(|b| *b == 0).next().ok_or(Problem::Invalid)?;
    let text = std::str::from_utf8(fields).map_err(|_| Problem::Invalid)?;
    let mut fields = text.trim_end_matches('\n').split(' ');
    let old = fields.next().ok_or(Problem::Invalid)?;
    let new = fields
        .next()
        .filter(|s| commit(s))
        .ok_or(Problem::Invalid)?;
    if new == ZERO || old == new || fields.next() != Some(MAIN) || fields.next().is_some() {
        return Err(Problem::Invalid);
    }
    if old != expected {
        return Err(Problem::Stale);
    }
    Ok(new.to_owned())
}
