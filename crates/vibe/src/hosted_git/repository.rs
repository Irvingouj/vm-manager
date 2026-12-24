//! The Application row lock serializes these operations across processes.
//! Only install packs named by a committed push. A receive-pack always
//! runs in a disposable bare repository, never against the published refs.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use rustix::fs::OFlags;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{
    OBJECTS, Outcome, PACK_BYTES, Problem, Request, Service, Snapshot, Tip, check_sizes, command,
    commit, import, run,
};

const MAIN: &str = "refs/heads/main";
const ZERO: &str = "0000000000000000000000000000000000000000";
const ADVERTISEMENT: usize = 64 * 1024;
const RPC_BYTES: usize = 16 * 1024 * 1024;
const REF_BATCH: usize = 128;
const REF_FILE_BYTES: usize = 41;
const REF_ENTRY_FACTOR: usize = 4;
const REF_ENTRY_SLACK: usize = 64;

pub(crate) struct Locked {
    pub(super) bare: PathBuf,
    // Also exclude a worker still unwinding after its SQL session was lost.
    pub(super) _exclusive: std::fs::File,
}

impl Locked {
    /// Read-only ref registration check before recovery writes anything.
    /// The returned iterator yields validated commits in bounded batches.
    pub(crate) async fn ref_scan(&self, push_rows: usize) -> Result<RefScan, Problem> {
        let limits = RefLimits::for_rows(push_rows)?;
        check_packed_refs(&self.bare).await?;
        let refs = self.bare.join("refs");
        let stage = match fs::symlink_metadata(&refs).await {
            Ok(metadata) if metadata.is_dir() => RefStage::Root(open_ref_dir(&refs).await?),
            Err(error) if error.kind() == ErrorKind::NotFound => RefStage::Done,
            _ => return Err(Problem::Busy),
        };
        Ok(RefScan {
            refs,
            limits,
            push_rows,
            visited: 0,
            registered: 0,
            stage,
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

pub(crate) struct RefScan {
    refs: PathBuf,
    limits: RefLimits,
    push_rows: usize,
    visited: usize,
    registered: usize,
    stage: RefStage,
}

enum RefStage {
    Root(fs::ReadDir),
    Heads(fs::ReadDir),
    Tags(fs::ReadDir),
    Vibe(fs::ReadDir),
    Tips(fs::ReadDir),
    Done,
}

impl RefScan {
    /// At most 128 validated commits per batch; an empty result ends the scan.
    pub(crate) async fn next_batch(&mut self) -> Result<Option<Vec<String>>, Problem> {
        let mut batch = Vec::new();
        while batch.len() < REF_BATCH {
            let Some(oid) = self.advance().await? else {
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

    async fn advance(&mut self) -> Result<Option<String>, Problem> {
        loop {
            let stage = std::mem::replace(&mut self.stage, RefStage::Done);
            match stage {
                RefStage::Root(mut entries) => {
                    scan_root(&mut entries, &self.limits, &mut self.visited).await?;
                    drop(entries);
                    self.stage = open_heads_then_tags(&self.refs).await?;
                }
                RefStage::Heads(mut entries) => {
                    let oid = scan_heads(
                        &mut entries,
                        &self.limits,
                        &mut self.visited,
                        &mut self.registered,
                        self.push_rows,
                    )
                    .await?;
                    if let Some(oid) = oid {
                        self.stage = RefStage::Heads(entries);
                        return Ok(Some(oid));
                    }
                    drop(entries);
                    self.stage = open_tags_then_vibe(&self.refs).await?;
                }
                RefStage::Tags(mut entries) => {
                    scan_tags(&mut entries, &self.limits, &mut self.visited).await?;
                    drop(entries);
                    self.stage = open_vibe(&self.refs).await?;
                }
                RefStage::Vibe(mut entries) => {
                    let tips = scan_vibe(&mut entries, &self.limits, &mut self.visited).await?;
                    drop(entries);
                    self.stage = match tips {
                        Some(path) => RefStage::Tips(open_ref_dir(&path).await?),
                        None => RefStage::Done,
                    };
                }
                RefStage::Tips(mut entries) => {
                    let oid = scan_tips(
                        &mut entries,
                        &self.limits,
                        &mut self.visited,
                        &mut self.registered,
                        self.push_rows,
                    )
                    .await?;
                    if let Some(oid) = oid {
                        self.stage = RefStage::Tips(entries);
                        return Ok(Some(oid));
                    }
                    drop(entries);
                    self.stage = RefStage::Done;
                }
                RefStage::Done => return Ok(None),
            }
        }
    }
}

async fn open_heads_then_tags(refs: &Path) -> Result<RefStage, Problem> {
    if let Some(entries) = optional_ref_dir(&refs.join("heads")).await? {
        return Ok(RefStage::Heads(entries));
    }
    open_tags_then_vibe(refs).await
}

async fn open_tags_then_vibe(refs: &Path) -> Result<RefStage, Problem> {
    if let Some(entries) = optional_ref_dir(&refs.join("tags")).await? {
        return Ok(RefStage::Tags(entries));
    }
    open_vibe(refs).await
}

async fn open_vibe(refs: &Path) -> Result<RefStage, Problem> {
    Ok(match optional_ref_dir(&refs.join("vibe")).await? {
        Some(entries) => RefStage::Vibe(entries),
        None => RefStage::Done,
    })
}

struct RefEntry {
    name: String,
    file_type: std::fs::FileType,
    path: PathBuf,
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

async fn open_ref_dir(path: &Path) -> Result<fs::ReadDir, Problem> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).await.map_err(|_| Problem::Busy),
        _ => Err(Problem::Busy),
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

async fn check_packed_refs(bare: &Path) -> Result<(), Problem> {
    match fs::symlink_metadata(bare.join("packed-refs")).await {
        Ok(metadata) if metadata.is_file() && metadata.len() == 0 => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err(Problem::Busy),
    }
}

async fn read_ref_commit(path: &Path) -> Result<String, Problem> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(path)
        .await
        .map_err(|_| Problem::Busy)?;
    let metadata = file.metadata().await.map_err(|_| Problem::Busy)?;
    let limit = u64::try_from(REF_FILE_BYTES).map_err(|_| Problem::Busy)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(Problem::Busy);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Problem::Busy)?;
    if bytes.len() > REF_FILE_BYTES {
        return Err(Problem::Busy);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| Problem::Busy)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    if !commit(text) {
        return Err(Problem::Busy);
    }
    Ok(text.to_owned())
}

async fn scan_root(
    entries: &mut fs::ReadDir,
    limits: &RefLimits,
    visited: &mut usize,
) -> Result<(), Problem> {
    while let Some(entry) = next_ref_entry(entries).await? {
        limits.visit(visited)?;
        if ignored_lock(&entry) {
            continue;
        }
        if !entry.file_type.is_dir() || !matches!(entry.name.as_str(), "heads" | "tags" | "vibe") {
            return Err(Problem::Busy);
        }
    }
    Ok(())
}

async fn scan_heads(
    entries: &mut fs::ReadDir,
    limits: &RefLimits,
    visited: &mut usize,
    registered: &mut usize,
    push_rows: usize,
) -> Result<Option<String>, Problem> {
    while let Some(entry) = next_ref_entry(entries).await? {
        limits.visit(visited)?;
        if ignored_lock(&entry) {
            continue;
        }
        if entry.name != "main" || !entry.file_type.is_file() {
            return Err(Problem::Busy);
        }
        if push_rows == 0 {
            return Err(Problem::Busy);
        }
        limits.register(registered)?;
        return Ok(Some(read_ref_commit(&entry.path).await?));
    }
    Ok(None)
}

async fn scan_tags(
    entries: &mut fs::ReadDir,
    limits: &RefLimits,
    visited: &mut usize,
) -> Result<(), Problem> {
    while let Some(entry) = next_ref_entry(entries).await? {
        limits.visit(visited)?;
        if ignored_lock(&entry) {
            continue;
        }
        return Err(Problem::Busy);
    }
    Ok(())
}

async fn scan_vibe(
    entries: &mut fs::ReadDir,
    limits: &RefLimits,
    visited: &mut usize,
) -> Result<Option<PathBuf>, Problem> {
    let mut tips = None;
    while let Some(entry) = next_ref_entry(entries).await? {
        limits.visit(visited)?;
        if ignored_lock(&entry) {
            continue;
        }
        if entry.name != "tips" || !entry.file_type.is_dir() {
            return Err(Problem::Busy);
        }
        tips = Some(entry.path);
    }
    Ok(tips)
}

async fn scan_tips(
    entries: &mut fs::ReadDir,
    limits: &RefLimits,
    visited: &mut usize,
    registered: &mut usize,
    push_rows: usize,
) -> Result<Option<String>, Problem> {
    while let Some(tip) = next_ref_entry(entries).await? {
        limits.visit(visited)?;
        if ignored_lock(&tip) {
            continue;
        }
        if push_rows == 0 || !tip.file_type.is_file() || !commit(&tip.name) {
            return Err(Problem::Busy);
        }
        limits.register(registered)?;
        let content = read_ref_commit(&tip.path).await?;
        if content != tip.name {
            return Err(Problem::Busy);
        }
        return Ok(Some(content));
    }
    Ok(None)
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

pub(super) async fn checkout_pack(mut git: Command, tip: &str) -> Result<Vec<u8>, Problem> {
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
    let mut input = bytes;
    let line = super::packet(&mut input).ok_or(Problem::Invalid)?;
    if !input.starts_with(b"0000") {
        return Err(Problem::Invalid);
    }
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
