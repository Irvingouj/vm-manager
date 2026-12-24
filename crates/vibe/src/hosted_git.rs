//! Git runs without an ambient identity, transport or template directory.
//! Native Git and tool pushes publish through the same bare repository.
use std::path::Path;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::child::{self, Kept};
use bytes::Bytes;

mod cleanup;
pub(crate) mod external;
mod repository;
mod store;
pub(crate) use cleanup::{Cleanup, Removal};
pub(crate) use repository::Locked;
use repository::Repository;
pub(crate) use store::Access;

words! {
    Service {
        Upload => "git-upload-pack",
        Receive => "git-receive-pack",
    }
}

pub(crate) enum Request {
    Discover(Service),
    Upload(Bytes),
    Receive(Bytes),
    Publish {
        expected: Option<String>,
        tip: String,
        pack: Bytes,
    },
    Checkout(Option<String>),
    Reconcile,
}

pub(crate) struct Snapshot {
    pub locked: Locked,
    pub current: Option<Tip>,
}

pub(crate) struct Tip {
    pub git_commit: String,
    pub new_pack: Option<String>,
}

pub(crate) enum Outcome {
    Recovered(String),
    Reply(Bytes),
    Checkout { git_commit: String, pack: Bytes },
    Published { tip: Tip, reply: Bytes },
}

pub(crate) const PACK_BYTES: usize = 5 * 1024 * 1024;
const OBJECTS: usize = 50_000;
const EXPANDED: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Problem {
    #[error("Git rejected the history or it exceeds the hosted source limits")]
    Invalid,
    #[error("external Git publication failed")]
    External,
    #[error("external Git reply lost")]
    Lost,
    #[error("the expected Git tip is stale")]
    Stale,
    #[error("this commit has not been pushed")]
    Missing,
    #[error("Git verification is unavailable")]
    Busy,
    #[error("could not run Git")]
    Io(#[from] std::io::Error),
}

pub(crate) fn publication_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn commit(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn command(directory: &Path) -> Command {
    let mut command = limited_git(directory);
    command.arg("--no-lazy-fetch");
    command
}

/// Only the tool's repository-independent version probe may omit
/// --no-lazy-fetch, to distinguish an older Git from a missing executable.
fn limited_git(directory: &Path) -> Command {
    // Apply resource limits before Git sees an untrusted pack. prlimit
    // execs in place, so the process group stays owned by the caller.
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut limit = Command::new("/usr/bin/prlimit");
        limit.args([
            "--as=536870912",
            "--fsize=67108864",
            "--cpu=10",
            "--core=0",
            "--",
            "git",
        ]);
        limit
    };
    // The macOS tool has the same pipe, pack and time bounds. prlimit
    // provides an additional kernel ceiling on the Linux installation.
    #[cfg(not(target_os = "linux"))]
    let mut command = Command::new("git");
    command
        .env_clear()
        .env(
            "PATH",
            crate::config::settings()
                .tool_path
                .as_deref()
                .unwrap_or_else(|| std::ffi::OsStr::new("/usr/bin:/bin")),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .current_dir(directory)
        .args([
            "--no-pager",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "pack.threads=1",
            "-c",
            "core.deltaBaseCacheLimit=16m",
            "-c",
            "transfer.hideRefs=refs/vibe/",
            "-c",
            "uploadpack.allowTipSHA1InWant=true",
            "-c",
            "receive.fsckObjects=true",
            "-c",
            "receive.unpackLimit=1",
            "-c",
            "receive.maxInputSize=16m",
            "-c",
            "receive.advertisePushOptions=false",
            "-c",
            "receive.autogc=false",
            "-c",
            "receive.updateServerInfo=false",
            "-c",
            "core.fsync=all",
        ]);
    command
}

pub(crate) async fn probe(directory: &Path) -> Result<(), Problem> {
    run(limited_git(directory).arg("--version"), None, 1024).await?;
    Ok(())
}

pub(crate) async fn run(
    command: &mut Command,
    input: Option<Bytes>,
    cap: usize,
) -> Result<Vec<u8>, Problem> {
    let ran = tokio::time::timeout(
        Duration::from_secs(15),
        child::run_input(command, input, Kept::up_to(cap), Kept::up_to(0)),
    )
    .await
    .map_err(|_| Problem::Busy)??;
    if !ran.status.success() || ran.out.over {
        return Err(Problem::Invalid);
    }
    Ok(ran.out.into_bytes())
}

/// The registry owns at most two workers, including their cleanup.
/// Losing the caller cancels Git immediately but leaves cleanup owned.
#[derive(Default)]
pub(crate) struct Repositories(Mutex<JoinSet<()>>);

pub(crate) enum Work {
    Hosted {
        snapshot: Snapshot,
        request: Request,
    },
    Verify {
        tip: String,
        pack: Bytes,
    },
}
impl Repositories {
    /// HTTP admission has stopped and all request receivers have gone.
    /// Give cancelled workers time to finish deleting their staging trees.
    pub(crate) async fn stop(&self, limit: Duration) {
        let mut jobs = std::mem::take(&mut *self.0.lock());
        let drain = async { while jobs.join_next().await.is_some() {} };
        if tokio::time::timeout(limit, drain).await.is_err() {
            jobs.abort_all();
        }
    }

    pub(crate) async fn perform(&self, work: Work) -> Result<Outcome, Problem> {
        let (mut done, answer) = oneshot::channel();
        {
            let mut jobs = self.0.lock();
            while jobs.try_join_next().is_some() {}
            if jobs.len() >= 2 {
                return Err(Problem::Busy);
            }
            jobs.spawn(async move {
                let result = check(work, &mut done).await;
                done.send(result).ok();
            });
        }
        tokio::time::timeout(Duration::from_secs(15), answer)
            .await
            .map_err(|_| Problem::Busy)?
            .map_err(|_| Problem::Busy)?
    }
}

async fn check(
    work: Work,
    done: &mut oneshot::Sender<Result<Outcome, Problem>>,
) -> Result<Outcome, Problem> {
    // Recovery owns the filesystem lock through deletion of the abandoned
    // journal. Dropping the SQL caller must not race a later index-pack.
    let operation = match work {
        Work::Hosted { snapshot, request } => WorkReady::Hosted {
            repository: Repository::recover(snapshot).await?,
            request,
        },
        Work::Verify { tip, pack } => WorkReady::Verify { tip, pack },
    };
    let suffix = crate::random::hex::<16>().map_err(|_| Problem::Busy)?;
    let dir = crate::config::settings()
        .temp_dir
        .join(format!("vibe-git-{suffix}"));
    crate::disk::private_directory(&dir).await?;
    let result = tokio::select! {
        biased;
        () = done.closed() => Err(Problem::Busy),
        result = operation.run(&dir) => result,
    };
    tokio::fs::remove_dir_all(dir).await?;
    result
}

enum WorkReady {
    Hosted {
        repository: Repository,
        request: Request,
    },
    Verify {
        tip: String,
        pack: Bytes,
    },
}
impl WorkReady {
    async fn run(self, dir: &Path) -> Result<Outcome, Problem> {
        match self {
            Self::Hosted {
                repository,
                request,
            } => repository.serve(dir, request).await,
            Self::Verify { tip, pack } => {
                import(dir, &tip, pack).await?;
                // Regenerate from the selected tip: never forward arbitrary input bytes.
                let pack = repository::checkout_pack(command(dir), &tip).await?;
                Ok(Outcome::Checkout {
                    git_commit: tip,
                    pack: Bytes::from(pack),
                })
            }
        }
    }
}

/// The directory is empty and private. index-pack checks object integrity,
/// links and types. Count reachable objects against the pack header as
/// well: an otherwise valid pack containing a second history is refused.
pub(crate) async fn import(dir: &Path, tip: &str, pack: Bytes) -> Result<(), Problem> {
    if !commit(tip) || !(32..=PACK_BYTES).contains(&pack.len()) {
        return Err(Problem::Invalid);
    }
    let count = pack
        .get(8..12)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_be_bytes)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| (1..=OBJECTS).contains(n))
        .ok_or(Problem::Invalid)?;
    run(
        command(dir).args([
            "init",
            "-q",
            "--template=",
            "--initial-branch=main",
            "--object-format=sha1",
        ]),
        None,
        0,
    )
    .await?;
    let indexed = run(
        command(dir).args(["index-pack", "--stdin", "--strict", "--threads=1"]),
        Some(pack),
        46,
    )
    .await?;
    if indexed.len() != 46
        || !indexed.starts_with(b"pack\t")
        || run(command(dir).args(["cat-file", "-t", tip]), None, 8).await? != b"commit\n"
    {
        return Err(Problem::Invalid);
    }
    let sizes = run(
        command(dir).args([
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectsize)",
        ]),
        None,
        OBJECTS * 21,
    )
    .await?;
    check_sizes(&sizes)?;
    let ids = run(
        command(dir).args(["rev-list", "--objects", "--no-object-names", tip]),
        None,
        count * 41,
    )
    .await?;
    if ids.len() != count * 41 {
        return Err(Problem::Invalid);
    }
    // Bound the checkout separately: many paths may share one large blob.
    let tree = run(
        command(dir).args(["ls-tree", "-rt", "--format=%(objectsize)", tip]),
        None,
        OBJECTS * 21,
    )
    .await?;
    check_sizes(&tree)?;
    run(
        command(dir).args(["update-ref", "refs/heads/main", tip]),
        None,
        0,
    )
    .await?;
    Ok(())
}

fn check_sizes(bytes: &[u8]) -> Result<(), Problem> {
    let text = std::str::from_utf8(bytes).map_err(|_| Problem::Invalid)?;
    let mut left = EXPANDED;
    for (index, line) in text.lines().enumerate() {
        if index >= OBJECTS {
            return Err(Problem::Invalid);
        }
        // Trees and gitlinks report "-". Count each path but never follow
        // a gitlink into another repository.
        if line != "-" {
            let size = line.parse::<u64>().map_err(|_| Problem::Invalid)?;
            left = left.checked_sub(size).ok_or(Problem::Invalid)?;
        }
    }
    Ok(())
}

/// One v0 data packet. Flush packets are handled by the surrounding protocol.
fn packet<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (high, low) = input.get(..4)?.split_at(2);
    let len = usize::from(u16::from_be_bytes([
        crate::hex::byte(high)?,
        crate::hex::byte(low)?,
    ]));
    let line = input.get(4..len)?;
    *input = input.get(len..)?;
    Some(line)
}
