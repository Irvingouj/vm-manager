//! The local loop (blackbox/CONTRACT.md, "The local loop: one request as a
//! test User" and "The local loop, kept running"): `vibe request` runs the
//! project on the Builder's machine, beside a private Postgres with a
//! stand-in of each pulled Resource, and hands it one request as a test
//! User; `vibe dev` ([`dev`]) keeps it running for the Builder's browser; `vibe
//! local operation-log` and `vibe local change-history` read what the local
//! runs recorded; `vibe local reset` starts the local databases over.
//!
//! **The same code.** Every command does its work by the functions of
//! [`run`]: the private Postgres started, the installation's own parts on
//! it, the project brought up, a request served through the installation's
//! own Ingress and what it recorded collected. A command that finds a `vibe
//! dev` running in its project ([`control`]) does none of it: it hands
//! itself to that `vibe dev`, which does the same work and sends back what
//! the command prints.
//!
//! **Endings.** A command is held to `--timeout` and ended by `SIGINT`,
//! `SIGTERM` and `SIGHUP` ([`Signals::within`]). The private Postgres and
//! the project's lock are kept outside the command's future ([`Held`]), so
//! that however it ends, its connections are dropped first (its future is
//! dropped, which ends their tasks and closes their sockets), then Postgres
//! is stopped and waited for, then the lock is let go. A dropped connection
//! closes its socket without reading the answer to what it sent last (the
//! close of a prepared statement), so postgres.log may say "could not
//! receive data from client: Connection reset by peer": nothing is lost by
//! it, since every statement was answered before.
//!
//! **Bounds.** A request body is at most [`MAX_BODY_BYTES`]; of the
//! response's body [`MAX_BODY_BYTES`] are printed; the drain of what the
//! request left (operations, its log entry, the changes it made) waits at
//! most [`DRAIN_WAIT`] for each part.

/// Appends a formatted line to a `String`.
macro_rules! say {
    ($text:expr, $($arg:tt)*) => {{
        $text.push_str(&format!($($arg)*));
        $text.push('\n');
    }};
}

/// Appends formatted text to a `String`.
macro_rules! put {
    ($text:expr, $($arg:tt)*) => {
        $text.push_str(&format!($($arg)*))
    };
}

mod control;
mod dev;
mod download;
mod frontend;
mod page;
mod path;
mod postgres;
mod rows;
mod run;
mod standins;
mod walk;

pub(super) use dev::dev;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use hyper::header::{CONTENT_LENGTH, HOST, HeaderName, HeaderValue};
use hyper::{Method, Uri};
use serde::{Deserialize, Serialize};

use super::argument::Rejected;
use super::check::Packages;
use super::project_tools::{Bounded, DEFAULT_TIMEOUT, Scratch, Signals, Who, own_folder_failed};
use super::test_users::TestUsersFile;
use super::theirs::Theirs;
use super::wire::{Notice, error_done};
use super::{Done, Ending, Exit, Output, project_of};
use crate::calendar::Timestamp;
use crate::open::{ObjectOnly, Open, lenient};
use crate::oplog::{LoggedEntry, OperationLog};
use crate::platform_db::{Cause, DbError, OpenError, PlatformDatabase, seconds_text};
use crate::registry::ApplicationName;
use crate::runner;
use crate::sign_in::RESERVED_HEADER_PREFIX;
use crate::structure::TableName;
use crate::user::UserId;
use postgres::Local;
use run::{Base, Brought, Held, Live, Served, Size};

/// The largest request body sent, and the most of a response's printed.
const MAX_BODY_BYTES: usize = 1024 * 1024;

use crate::platform::{DRAIN_WAIT, LOCAL_DOMAIN as DOMAIN};

/// The path of a Postgres program in `bin`, named with the platform's
/// executable suffix: none on Linux and macOS, `.exe` on Windows. Every
/// lookup of `postgres`, `initdb` and `pg_ctl` goes through here, with no
/// bare-name fallback.
fn program_path(bin: &Path, name: &str) -> PathBuf {
    bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// The local Versions kept: the newest, the earlier ones forgotten.
const KEPT_VERSIONS: u32 = 50;

/// The commit a local Version is recorded with: none.
const NO_COMMIT: &str = "0000000000000000000000000000000000000000";

const WHO: Who = Who {
    command: "vibe request",
    the: "the local run",
    folder: "vibe-request",
};

const WHO_LOCAL: Who = Who {
    command: "vibe local",
    the: "the local reading",
    folder: "vibe-local",
};

const WHO_RESET: Who = Who {
    command: "vibe local reset",
    the: "the reset",
    folder: "vibe-reset",
};

const WHO_DEV: Who = Who {
    command: "vibe dev",
    the: "the local run",
    folder: "vibe-dev",
};

/// `vibe request`.
#[derive(clap::Args)]
pub struct RequestArgs {
    /// The path to ask for: it begins with /, and may have a query.
    #[arg(value_parser = request_path)]
    pub path: String,
    /// The test User of vibe.dev.json to send the request as (builder, outsider, ...).
    #[arg(long = "as", value_name = "TEST USER")]
    pub user: String,
    /// The method: GET without a body, POST with one; any token is taken.
    #[arg(long, value_parser = method)]
    pub method: Option<Method>,
    /// A header, "<name>: <value>"; may be given several times. Host,
    /// Content-Length and x-vm-* are the tool's.
    #[arg(long, value_parser = header)]
    pub header: Vec<(HeaderName, HeaderValue)>,
    /// The body, as text (at most 1 MiB).
    #[arg(long, value_parser = data_text, conflicts_with = "data_file")]
    pub data: Option<String>,
    /// The body, the bytes of this file (at most 1 MiB).
    #[arg(long, value_parser = data_file)]
    pub data_file: Option<PathBuf>,
    /// The project; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the whole run may take, in seconds (1 to 3600; 300
    /// without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

crate::tool::docs::document!(
    RequestArgs,
    "testing",
    "Local access tests",
    "Try allowed and denied requests with test Users and rows.",
    include_str!("testing.md"),
);

/// `vibe dev`.
#[derive(clap::Args)]
pub struct DevArgs {
    /// Run the project's trusted Vite installation against browser/ instead of static files.
    #[arg(long)]
    pub vite: bool,
    /// The port to listen on, on 127.0.0.1 and ::1 only (1 to 65535).
    #[arg(long, default_value_t = 7480, allow_negative_numbers = true,
          value_parser = clap::value_parser!(u16).range(1..=65535))]
    pub port: u16,
    /// The project; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    #[command(flatten)]
    pub output: Output,
}

crate::tool::docs::document!(
    DevArgs,
    "frontend",
    "Browser development",
    "Choose plain HTML or Vite and preview the production files.",
    include_str!("frontend.md"),
);

/// `vibe local`.
#[derive(clap::Args)]
pub struct LocalArgs {
    #[command(subcommand)]
    pub command: LocalCommand,
}

/// What `vibe local` does.
#[derive(clap::Subcommand)]
pub enum LocalCommand {
    /// The local Operation log: the newest entries of the project's local
    /// runs, oldest first.
    OperationLog(OperationLogArgs),
    /// The local Change history of the own database: the newest changes
    /// first, of one table or of all.
    ChangeHistory(ChangeHistoryArgs),
    /// Start the local databases over: the own database, the stand-ins,
    /// the local Versions and records are made again from nothing, with
    /// every migration and the test rows. The project is not touched.
    Reset(ResetArgs),
}

impl LocalArgs {
    pub(super) fn dispatch(self) -> std::process::ExitCode {
        match self.command {
            LocalCommand::Reset(args) => args.output.run(reset(&args)),
            LocalCommand::OperationLog(args) => args.output.run(read(
                args.project.as_deref(),
                args.timeout,
                &args.output,
                Reading::OperationLog { limit: args.limit },
            )),
            LocalCommand::ChangeHistory(args) => args.output.run(read(
                args.project.as_deref(),
                args.timeout,
                &args.output,
                Reading::ChangeHistory {
                    limit: args.limit,
                    table: args.table,
                },
            )),
        }
    }
}

/// `vibe local operation-log`.
#[derive(clap::Args)]
pub struct OperationLogArgs {
    /// How many entries, the newest (1 to 1000; 100 without it).
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub limit: u16,
    /// The project; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the whole command may take, in seconds (1 to 3600; 300
    /// without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe local change-history`.
#[derive(clap::Args)]
pub struct ChangeHistoryArgs {
    /// Only the changes of this table: [schema.]table (public without a
    /// schema).
    #[arg(long, value_parser = table)]
    pub table: Option<TableName>,
    /// How many changes, the newest (1 to 1000; 100 without it).
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub limit: u16,
    /// The project; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the whole command may take, in seconds (1 to 3600; 300
    /// without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

/// `vibe local reset`.
#[derive(clap::Args)]
pub struct ResetArgs {
    /// The project; without it, the current directory.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// The longest the whole reset may take, in seconds (1 to 3600; 300
    /// without it).
    #[arg(long, value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(1..=3600), std::time::Duration::from_secs))]
    pub timeout: Option<std::time::Duration>,
    #[command(flatten)]
    pub output: Output,
}

// The command line's own checks: each failure is exit code 2, by clap.

fn request_path(text: &str) -> Result<String, Rejected> {
    if !text.starts_with('/') {
        return Err(Rejected::Fixed(
            "the path begins with /, such as /incidents or /incidents?open=true",
        ));
    }
    text.parse::<Uri>()
        .map_err(|_| Rejected::Fixed("not a path and query a request can have"))?;
    Ok(text.to_owned())
}

fn method(text: &str) -> Result<Method, Rejected> {
    Method::from_bytes(text.as_bytes())
        .map_err(|_| Rejected::Fixed("not a method: a token such as GET, POST or PATCH"))
}

fn header(text: &str) -> Result<(HeaderName, HeaderValue), Rejected> {
    let Some((name, value)) = text.split_once(':') else {
        return Err(Rejected::Fixed("a header is \"<name>: <value>\""));
    };
    let name = HeaderName::from_bytes(name.trim().as_bytes())
        .map_err(|_| Rejected::Fixed("not a header's name"))?;
    let lower = name.as_str();
    if name == HOST || name == CONTENT_LENGTH || lower.starts_with(RESERVED_HEADER_PREFIX) {
        return Err(Rejected::HeaderIsTheTools {
            name: lower.to_owned(),
        });
    }
    let value =
        HeaderValue::from_str(value.trim()).map_err(|_| Rejected::Fixed("not a header's value"))?;
    Ok((name, value))
}

fn data_text(text: &str) -> Result<String, Rejected> {
    if text.len() > MAX_BODY_BYTES {
        return Err(Rejected::Fixed("a body is at most 1 MiB"));
    }
    Ok(text.to_owned())
}

fn data_file(text: &str) -> Result<PathBuf, Rejected> {
    let path = PathBuf::from(text);
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > u64::try_from(MAX_BODY_BYTES).unwrap_or(u64::MAX)
    {
        return Err(Rejected::Fixed(
            "a body is at most 1 MiB, and this file is larger",
        ));
    }
    Ok(path)
}

fn table(text: &str) -> Result<TableName, Rejected> {
    let (schema, name) = match text.split_once('.') {
        Some((schema, name)) => (schema, name),
        None => ("public", text),
    };
    if schema.is_empty() || name.is_empty() || name.contains('.') {
        return Err(Rejected::Fixed("a table is <table> or <schema>.<table>"));
    }
    Ok(TableName {
        schema: schema.to_owned(),
        name: name.to_owned(),
    })
}

listed! {
    /// Where a command was, for the message of one that ran out of time or
    /// was interrupted. `ALL` is made with the variants, in their order.
    Stage {
        Node,
        Packages,
        Programs,
        Waiting,
        Starting,
        Standins,
        Building,
        Version,
        Rows,
        Request,
        Recording,
        Reading,
        Dev,
    }
}

impl Stage {
    fn words(self) -> &'static str {
        match self {
            Self::Node => "asking node its version",
            Self::Packages => "finding the project's packages",
            Self::Programs => "finding (or downloading) the programs of the private Postgres",
            Self::Waiting => {
                "waiting for another local command of this project (vibe request, vibe dev or vibe local) to end"
            }
            Self::Starting => "starting the private Postgres",
            Self::Standins => "making the stand-ins of the pulled Resources",
            Self::Building => "building the project",
            Self::Version => "making the local Version and applying its migrations",
            Self::Rows => "loading the test rows",
            Self::Request => "waiting for the Application's response",
            Self::Recording => "waiting for what the request recorded",
            Self::Reading => "reading what the local runs recorded",
            Self::Dev => "waiting for vibe dev, which runs in this project, to do it",
        }
    }
}

/// Where a command is now: set as it goes, read when it ran out of time.
/// Shared between threads (`vibe dev` serves on several), so an atomic.
pub(super) struct Progress(AtomicUsize);

impl Progress {
    fn new(stage: Stage) -> Self {
        let progress = Self(AtomicUsize::new(0));
        progress.set(stage);
        progress
    }

    fn set(&self, stage: Stage) {
        let at = Stage::ALL.iter().position(|s| *s == stage).unwrap_or(0);
        self.0.store(at, Ordering::Relaxed);
    }

    fn get(&self) -> Stage {
        Stage::ALL
            .get(self.0.load(Ordering::Relaxed))
            .copied()
            .unwrap_or(Stage::Node)
    }
}

/// What every local command's messages need of it.
struct Command<'a> {
    who: &'a Who,
    json: bool,
    limit: Duration,
}

impl Command<'_> {
    fn timed_out(&self, stage: Stage) -> Ending {
        let command = self.who.command;
        Ending::new(
            Exit::Failed,
            "request-timed-out",
            format!(
                "{command} did not end within {} s and was stopped, with everything it started; it was {}. Give more time with --timeout <seconds>, then run {command} again",
                self.limit.as_secs(),
                stage.words()
            ),
        )
    }

    fn interrupted(&self, signal: &str, stage: Stage) -> Ending {
        let command = self.who.command;
        Ending::new(
            Exit::Failed,
            "interrupted",
            format!(
                "{command} was interrupted ({signal}) while {}, and stopped everything it had started: run {command} again",
                stage.words()
            ),
        )
    }

    fn base<'a>(&'a self, project: &'a Path, own: &'a Path) -> Base<'a> {
        Base {
            frontend: frontend::Mode::Static,
            project,
            own,
            who: self.who,
            json: self.json,
        }
    }

    /// How a run held to its time and its signals ended, as its result.
    fn ended<T>(
        &self,
        bounded: Bounded<Result<T, Ending>>,
        progress: &Progress,
    ) -> Result<T, Ending> {
        match bounded {
            Bounded::Ended(ended) => ended,
            Bounded::TimedOut => Err(self.timed_out(progress.get())),
            Bounded::Interrupted(signal) => Err(self.interrupted(signal, progress.get())),
        }
    }
}

/// The project, given or the current directory, as its real path.
fn project_path(given: Option<&Path>, command: &str) -> Result<PathBuf, Ending> {
    let project = project_of(given, command)?;
    fs::canonicalize(&project).map_err(|error| {
        Ending::new(
            Exit::Failed,
            "project-file",
            format!(
                "the project's folder cannot be read ({error}): make it readable by you, then run {command} again"
            ),
        )
    })
}

/// Why the system's randomness could not be had: for a password, a key or a
/// secret of the local run.
#[derive(Debug, thiserror::Error)]
pub(super) enum NoRandomness {
    #[error("no randomness for a password")]
    Password,
    #[error("the system gave no randomness")]
    System,
    #[error("the operating system gave no randomness for the installation's key")]
    InstallationKey,
}

/// `local-state`: `.vibe/local/` cannot be used (`why`, the tool's own
/// words, which do not say the fix: this says it). For text callers and
/// typed problems other than the active-process ones handled by
/// [`local_problem_failed`].
fn local_state_failed(why: &(impl std::fmt::Display + ?Sized), command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "local-state",
        format!(
            "The project's local state (.vibe/local/) cannot be used: {why}. Removing the folder .vibe/local/ starts the local databases and the local Storage over (their test rows and files are lost); then run {command} again"
        ),
    )
}

/// `local-state` for the typed leftover problems whose process may still be
/// using the local files (`SingleUserRunning`, `DoesNotStop` and, on Linux,
/// `RunningAndNotOurs`): `why` already carries its own wait or retry
/// guidance, so the usual advice to remove `.vibe/local/` is left out. Every
/// other problem goes to [`local_state_failed`].
fn local_problem_failed(why: &postgres::LocalProblem, command: &str) -> Ending {
    let active = || {
        Ending::new(
            Exit::Failed,
            "local-state",
            format!("The project's local state (.vibe/local/) cannot be used: {why}"),
        )
    };
    match why {
        postgres::LocalProblem::SingleUserRunning { .. }
        | postgres::LocalProblem::DoesNotStop { .. } => active(),
        #[cfg(target_os = "linux")]
        postgres::LocalProblem::RunningAndNotOurs => active(),
        _ => local_state_failed(why, command),
    }
}

/// The bits of `ops` as `OpenOptions::custom_flags` takes them; `None` when
/// one does not fit an `int` (it does not on any system this runs on), so
/// that a caller fails closed rather than opening a link or a pipe.
pub(super) fn flags(ops: &[rustix::fs::OFlags]) -> Option<i32> {
    ops.iter().try_fold(0, |all, op| {
        i32::try_from(op.bits()).ok().map(|bits| all | bits)
    })
}

/// `O_NOFOLLOW` alone: a last component that is a symbolic link is not
/// followed.
pub(super) fn nofollow() -> Option<i32> {
    flags(&[rustix::fs::OFlags::NOFOLLOW])
}

/// `O_NOFOLLOW` and `O_NONBLOCK`: a link is not followed, and opening a
/// pipe or a device does not wait on it.
pub(super) fn nofollow_nonblock() -> Option<i32> {
    flags(&[rustix::fs::OFlags::NOFOLLOW, rustix::fs::OFlags::NONBLOCK])
}

/// `local-state` for a platform whose file flags cannot be expressed: it
/// does not happen on the systems this runs on, and the run stops rather
/// than open a link.
pub(super) fn no_flags(command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "local-state",
        format!(
            "The platform's file flags cannot be used by {command} (O_NOFOLLOW does not fit an int), so the run stops rather than follow a link: run {command} on a system whose flags fit an int"
        ),
    )
}

/// `path`'s bytes (the caller decides what bytes that are not UTF-8 mean,
/// as it did before), read only when it is a regular file, no link followed
/// (`O_NOFOLLOW`), never waiting on a pipe or a device (`O_NONBLOCK`), at
/// most `limit` bytes: what the files of the local state whose content
/// drives an action are held to. `Ok(None)` when it is not there; `Err`
/// when it cannot be read or is not a regular file.
pub(super) fn read_plain_file(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let flags = nofollow_nonblock().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the platform's O_NOFOLLOW does not fit an int",
        )
    })?;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "it is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    use std::io::Read as _;
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Whether `at` is a symbolic link now: looked at itself, never followed.
pub(super) fn link_at(at: &Path) -> bool {
    std::fs::symlink_metadata(at).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// `path` relative to `project`, as the messages name it.
pub(super) fn shown_path(project: &Path, path: &Path) -> String {
    path.strip_prefix(project)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// `local-state` for a symbolic link in the local state: it names the link
/// and says to remove it, and says nothing of starting the local databases
/// anew (removing `.vibe/local/` does not remove a link above it).
pub(super) fn link_in_local_state(link: &str, command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "local-state",
        format!(
            "The project's local state holds a symbolic link, {link}: {command} writes and removes nothing through a link, and has touched nothing. Remove {link} on the host (a link a clone brought is not the project's own), then run {command} again"
        ),
    )
}

/// The most entries of the local state's folders looked at: a project's
/// local state holds the tool's own handful, and a Storage Resource's
/// folder is one of them.
const LOCAL_ENTRIES: usize = 1000;

/// The names the tool itself uses directly in `.vibe/local/`: each is
/// looked at by name as well as in the listing, whatever the listing said.
const OWN_NAMES: [&str; 9] = [
    "storage",
    "postgres",
    "lock",
    "state.json",
    ".state.json.partial",
    "vibe.log",
    "postgres.log",
    "dev.json",
    "secret-key",
];

/// Checks the local state for a link before a command reads, makes,
/// truncates or removes anything there (blackbox/CONTRACT.md, "Storage:
/// The local loop": "No link is followed in the local state"): `.vibe`,
/// `.vibe/local`, each name the tool itself uses in `.vibe/local/`,
/// anything directly inside `.vibe/local/`, `.vibe/local/storage`, and
/// anything directly inside it (whether or not a Resource of that name is
/// pulled). Each is looked at itself with `symlink_metadata`. The first
/// link ends the command `local-state`, naming it; a folder holding more
/// than [`LOCAL_ENTRIES`] entries ends it too, naming the folder, because
/// the tool does not go on past what it has not looked at. A `.vibe` or
/// `.vibe/local` that is not a folder and not a link is left to the
/// command's own handling of it, which says what is wrong as it did before
/// Storage.
pub(super) fn check_local_state(project: &Path, command: &str) -> Result<(), Ending> {
    let state = project.join(".vibe");
    let local = state.join("local");
    for at in [&state, &local] {
        match std::fs::symlink_metadata(at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(link_in_local_state(&shown_path(project, at), command));
            }
            Ok(meta) if meta.is_dir() => {}
            // Not there, or something else the commands already know how to
            // refuse.
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(local_state_failed(
                    &format!("{} cannot be read ({error})", shown_path(project, at)),
                    command,
                ));
            }
        }
    }
    // By name, the tool's own entries, whatever the listing below says.
    for name in OWN_NAMES {
        let at = local.join(name);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(link_in_local_state(&shown_path(project, &at), command));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(local_state_failed(
                    &format!("{} cannot be read ({error})", shown_path(project, &at)),
                    command,
                ));
            }
        }
    }
    // Every name directly inside `.vibe/local/`: `storage`, `postgres`, the
    // logs, `state.json`, the lock and control files, or any other.
    if let Some(ending) = inspect_inside(project, &local, command)? {
        return Err(ending);
    }
    // Every name directly inside `.vibe/local/storage/`, pulled or not.
    let storage = local.join("storage");
    match std::fs::symlink_metadata(&storage) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(link_in_local_state(&shown_path(project, &storage), command));
        }
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(local_state_failed(
                &format!("{} cannot be read ({error})", shown_path(project, &storage)),
                command,
            ));
        }
    }
    match inspect_inside(project, &storage, command)? {
        Some(ending) => Err(ending),
        None => Ok(()),
    }
}

/// The first link directly inside `folder` (each entry looked at itself),
/// or the folder holding more than [`LOCAL_ENTRIES`] entries, which is not
/// looked through: `Ok(None)` when there is neither. An entry that cannot
/// be read ends the command as a folder that cannot be read.
fn inspect_inside(project: &Path, folder: &Path, command: &str) -> Result<Option<Ending>, Ending> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(local_state_failed(
                &format!("{} cannot be read ({error})", shown_path(project, folder)),
                command,
            ));
        }
    };
    let mut seen = 0usize;
    for entry in entries {
        seen = seen.saturating_add(1);
        if seen > LOCAL_ENTRIES {
            return Ok(Some(folder_too_full(project, folder, command)));
        }
        let entry = entry.map_err(|error| {
            local_state_failed(
                &format!("{} cannot be read ({error})", shown_path(project, folder)),
                command,
            )
        })?;
        let meta = match std::fs::symlink_metadata(entry.path()) {
            Ok(meta) => meta,
            // Gone between the listing and the look (another command of
            // this project renaming its own temporary file into place): a
            // name that is not there is not a link.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(local_state_failed(
                    &format!("{} cannot be read ({error})", shown_path(project, folder)),
                    command,
                ));
            }
        };
        if meta.file_type().is_symlink() {
            return Ok(Some(link_in_local_state(
                &shown_path(project, &entry.path()),
                command,
            )));
        }
    }
    Ok(None)
}

/// `local-state` for a folder of the local state holding more than
/// [`LOCAL_ENTRIES`] entries: the tool looks at no more than that and does
/// not go on past what it has not looked at.
fn folder_too_full(project: &Path, folder: &Path, command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "local-state",
        format!(
            "The project's local state folder {} holds more than the {} entries {command} looks through, and the tool does not go on past what it has not looked at: nothing there was read, made, emptied or removed. Remove what does not belong in it (or the folder .vibe/local/, which starts the local databases and the local Storage over); then run {command} again",
            shown_path(project, folder),
            LOCAL_ENTRIES
        ),
    )
}

/// What ended a local run `postgres-failed` (blackbox/CONTRACT.md, "The
/// local run on a busy machine"): the step, a short fixed name of the
/// program's own list (the same step the same name in every run; each name
/// is documented by the words given with it where it is made), what the run
/// was doing in words, the cause as it was seen where the failure was made,
/// and what the program or Postgres said of it. Nothing of it holds a
/// password or a connection string: the words are the program's own, or
/// Postgres's message, which names roles and databases only.
#[derive(thiserror::Error)]
#[error("the private Postgres failed at step {step}")]
pub(super) struct PgFailed {
    step: &'static str,
    what: String,
    cause: Cause,
    said: Option<String>,
}

/// `what` and `said` hold Postgres's and the program's own words, which
/// can name a role: a debug print shows the step and the cause only.
impl std::fmt::Debug for PgFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgFailed")
            .field("step", &self.step)
            .field("cause", &self.cause)
            .finish_non_exhaustive()
    }
}

impl PgFailed {
    pub(super) fn new(step: &'static str, what: impl Into<String>, cause: Cause) -> Self {
        Self {
            step,
            what: what.into(),
            cause,
            said: None,
        }
    }

    /// `error`, with its cause and its words.
    pub(super) fn db(step: &'static str, what: impl Into<String>, error: &DbError) -> Self {
        Self::new(step, what, error.cause().clone()).said(error.to_string())
    }

    /// `error`, which is Postgres's or the connection's.
    pub(super) fn postgres(
        step: &'static str,
        what: impl Into<String>,
        error: &tokio_postgres::Error,
    ) -> Self {
        let said = match error.as_db_error() {
            Some(db) => format!("{}: {} ({})", db.severity(), db.message(), db.code().code()),
            None => error.to_string(),
        };
        Self::new(step, what, Cause::of(error)).said(said)
    }

    /// The step did not end within `limit`, the whole time it was given.
    pub(super) fn timed_out(step: &'static str, what: impl Into<String>, limit: Duration) -> Self {
        Self::new(step, what, Cause::TimedOut(limit))
    }

    #[must_use]
    pub(super) fn said(mut self, said: impl Into<String>) -> Self {
        self.said = Some(said.into());
        self
    }

    /// The ending: `postgres-failed`, its message in words, and with
    /// `--json` `step`, `cause`, and `limit_seconds` or `sqlstate` when
    /// they apply.
    pub(super) fn ending(&self, command: &str) -> Ending {
        let cause = match &self.cause {
            Cause::TimedOut(limit) => format!("it did not end within {} s", seconds_text(*limit)),
            Cause::Connection => "the connection to it could not be opened, or was lost".to_owned(),
            Cause::Server(Some(code)) => format!("it refused (SQLSTATE {})", code.code()),
            Cause::Server(None) => "it answered what the program did not expect".to_owned(),
            Cause::Ended => "it did not start, or it ended".to_owned(),
            Cause::Unwritten => "what is sent to it could not be written as JSON".to_owned(),
        };
        let said = self
            .said
            .as_deref()
            .map(|said| format!(" ({said})"))
            .unwrap_or_default();
        let message = format!(
            "The private Postgres of the local run failed while {}: {cause}{said}. Its own words are in .vibe/local/postgres.log. Run {command} again; vibe local reset starts the local databases and the local Storage over (their test rows and files are lost)",
            self.what
        );
        let extras = PostgresFailedExtras {
            step: self.step,
            cause: self.cause.name(),
            limit_seconds: self.cause.limit().map(|limit| {
                if limit.subsec_nanos() == 0 {
                    Seconds::Whole(limit.as_secs())
                } else {
                    Seconds::Fractional(limit.as_secs_f64())
                }
            }),
            sqlstate: self.cause.sqlstate(),
        };
        match error_done("postgres-failed", &message, extras, format!("{message}\n")) {
            Ok(shown) => Ending {
                code: super::Exit::Failed.number(),
                reason: "postgres-failed".to_owned(),
                // Not printed: the detail is.
                message: super::Said::Ours(String::new()),
                detail: Some(Box::new(shown)),
            },
            Err(error) => Ending::from(error),
        }
    }
}

/// What `postgres-failed` carries beside its reason and its message.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct PostgresFailedExtras<'a> {
    step: &'a str,
    cause: &'a str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_seconds: Option<Seconds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sqlstate: Option<&'a str>,
}

/// A time in seconds: a whole number when it is one.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Seconds {
    Whole(u64),
    Fractional(f64),
}

fn database_failed(step: &'static str, what: &str, error: &DbError, command: &str) -> Ending {
    PgFailed::db(step, what, error).ending(command)
}

/// The platform database of the local run (and the parts on it) could not
/// be opened: `postgres-failed` when Postgres is why, else `failed`.
fn open_failed(error: OpenError, command: &str) -> Ending {
    match error.cause {
        Some(cause) => PgFailed::new(
            "platform-database",
            "opening the local platform database",
            cause,
        )
        .said(error.message)
        .ending(command),
        None => Ending::new(
            Exit::Failed,
            "failed",
            format!(
                "{command} could not open the local platform database: {}. Run {command} again",
                error.message
            ),
        ),
    }
}

/// The size of the parts of a command that serves one request: a few
/// connections, one engine thread. The request is given the time an
/// installation gives one (the runner's own default), as under `vibe dev`:
/// `--timeout` bounds the whole command, not the Application's code.
fn one_request() -> Size {
    Size {
        pool: 4,
        runner: runner::Limits {
            threads: std::num::NonZeroUsize::MIN,
            requests_per_thread: 1,
            queue_per_thread: 1,
        },
    }
}

/// The request of `vibe request`, as the command line gives it.
struct Wanted<'a> {
    path: &'a str,
    /// A test User of the project's file, found there before anything
    /// started.
    user: UserId,
    method: Method,
    headers: &'a [(HeaderName, HeaderValue)],
    body: Bytes,
}

/// `vibe request`: answered by the `vibe dev` of the project when one runs,
/// else alone.
pub(super) async fn request(args: &RequestArgs) -> Result<Done, Ending> {
    let project = project_path(args.project.as_deref(), WHO.command)?;
    check_local_state(&project, WHO.command)?;
    let file = run::test_users_of(&project, WHO.command)?;
    let Some(found) = file.user(&args.user) else {
        return Err(run::no_such_test_user(&file, &args.user));
    };
    // Copied once a command, out of the file it was found in.
    let user = found.id.clone();
    let body = match (&args.data, &args.data_file) {
        (Some(text), _) => Bytes::copy_from_slice(text.as_bytes()),
        (None, Some(path)) => read_data_file(path)?,
        (None, None) => Bytes::new(),
    };
    let method = match &args.method {
        Some(method) => method.clone(),
        None if args.data.is_some() || args.data_file.is_some() => Method::POST,
        None => Method::GET,
    };
    let wanted = Wanted {
        path: &args.path,
        user,
        method,
        headers: &args.header,
        body,
    };
    // In place before anything starts: from here on these signals end the
    // command (below), not the program, so what it started is stopped.
    let mut signals = Signals::listen(&WHO)?;
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let command = Command {
        who: &WHO,
        json: args.output.json,
        limit,
    };
    let progress = Progress::new(Stage::Node);
    let found = control::running(&Local::of(&project));
    let sent = control::Sent::Request(control::request_body(&wanted));
    handed_or_alone(
        &project,
        &command,
        &mut signals,
        &progress,
        (found, &sent),
        Stage::Node,
        async |base, held, tried| request_alone(base, &file, &wanted, &progress, held, tried).await,
    )
    .await
}

/// What a local command did alone, or the `vibe dev` it found while it waited
/// for the project's lock.
enum Alone {
    Did(Done),
    Dev(control::Found),
}

/// The time left until `deadline`.
fn left(deadline: tokio::time::Instant) -> Duration {
    deadline.saturating_duration_since(tokio::time::Instant::now())
}

/// Runs a local command, the whole of it within its `--timeout` and its
/// signals: handed to the project's `vibe dev` when one runs (`found`, or
/// found while the command waits for the project's lock), else done alone
/// by `alone` (starting in `first`), in a scratch folder of its own, with
/// what it starts kept in a [`Held`] that is let go of after it however it
/// ends. A `vibe dev` that does not answer it is not turned to again: the
/// command goes on alone.
async fn handed_or_alone(
    project: &Path,
    command: &Command<'_>,
    signals: &mut Signals,
    progress: &Progress,
    (found, sent): (Option<control::Found>, &control::Sent),
    first: Stage,
    mut alone: impl AsyncFnMut(&Base<'_>, &Held, Option<&control::Found>) -> Result<Alone, Ending>,
) -> Result<Done, Ending> {
    let deadline = tokio::time::Instant::now() + command.limit;
    let mut found = found;
    let mut tried: Option<control::Found> = None;
    loop {
        if let Some(dev) = found.take() {
            progress.set(Stage::Dev);
            match signals
                .within(left(deadline), control::forward(&dev, sent, command.who))
                .await
            {
                Bounded::Ended(Some(ended)) => return ended,
                Bounded::Ended(None) => tried = Some(dev),
                Bounded::TimedOut => return Err(command.timed_out(progress.get())),
                Bounded::Interrupted(signal) => {
                    return Err(command.interrupted(signal, progress.get()));
                }
            }
        }
        let own = Scratch::make(command.who).map_err(|e| own_folder_failed(&e, command.who))?;
        progress.set(first);
        let held = Held::default();
        let base = command.base(project, &own.path);
        let bounded = signals
            .within(left(deadline), alone(&base, &held, tried.as_ref()))
            .await;
        held.release().await;
        drop(own);
        let bounded = match bounded {
            Bounded::Ended(Ok(Alone::Dev(dev))) => {
                found = Some(dev);
                continue;
            }
            Bounded::Ended(Ok(Alone::Did(done))) => Bounded::Ended(Ok(done)),
            Bounded::Ended(Err(ending)) => Bounded::Ended(Err(ending)),
            Bounded::TimedOut => Bounded::TimedOut,
            Bounded::Interrupted(signal) => Bounded::Interrupted(signal),
        };
        return command.ended(bounded, progress);
    }
}

/// What a local command that runs alone found when it began: the project's
/// own private Postgres and its Live to serve requests with, or the `vibe dev`
/// that holds the project.
enum Opened {
    /// Boxed: the other variant is small.
    Own(Box<OwnRun>),
    Dev(control::Found),
}

/// What a command that runs alone holds: the project's packages, its own
/// private Postgres and its Live.
struct OwnRun {
    packages: Packages,
    pg: run::Pg,
    live: Live,
}

/// Whether the local state is started over: a reset's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    /// What the last run left is used.
    Resume,
    /// The data is emptied and made anew (every local Storage folder too,
    /// its marks kept).
    Fresh,
}

/// The beginning `vibe request` and `vibe local reset` share: the tools, the
/// programs, the project's lock (answering the `vibe dev` that holds it), the
/// private Postgres ([`Start::Fresh`]: started over) and a Live on it.
async fn open_alone(
    base: &Base<'_>,
    progress: &Progress,
    held: &Held,
    tried: Option<&control::Found>,
    start: Start,
) -> Result<Opened, Ending> {
    let packages = run::tools(base, progress).await?;
    let programs = run::programs(base, progress).await?;
    let local = Local::of(base.project);
    if let Some(dev) = run::lock_project(base, &local, progress, held, tried).await? {
        return Ok(Opened::Dev(dev));
    }
    let pg = run::start_server(base, &programs, progress, held, start).await?;
    let live = run::open(&pg, base.project, one_request(), base.who).await?;
    Ok(Opened::Own(Box::new(OwnRun { packages, pg, live })))
}

/// `vibe request` alone: the private Postgres, the project brought up, the
/// request served and what it recorded collected.
async fn request_alone(
    base: &Base<'_>,
    file: &TestUsersFile,
    wanted: &Wanted<'_>,
    progress: &Progress,
    held: &Held,
    tried: Option<&control::Found>,
) -> Result<Alone, Ending> {
    let OwnRun { packages, pg, live } =
        match open_alone(base, progress, held, tried, Start::Resume).await? {
            Opened::Own(opened) => *opened,
            Opened::Dev(dev) => return Ok(Alone::Dev(dev)),
        };
    let done = async {
        let brought =
            run::bring_up(base, &pg, &live, file, &packages, progress, Start::Resume).await?;
        let Some(user) = file.user(wanted.user.as_str()) else {
            return Err(run::no_such_test_user(file, wanted.user.as_str()));
        };
        let asked = run::Asked {
            path: wanted.path,
            user,
            method: wanted.method.clone(),
            headers: wanted.headers,
            // A cheap copy: `Bytes` is shared.
            body: wanted.body.clone(),
            folder: run::folder_for(base.project, &brought, base.who).await?,
        };
        let served =
            run::serve_and_collect(&live, &brought.application, &asked, progress, base.who).await?;
        Ok(Alone::Did(request_output(&brought, &served, &asked)?))
    }
    .await;
    live.close().await;
    done
}

/// What `vibe request` prints: the response, what the request recorded, and
/// what the bring-up before it did.
fn request_output(
    brought: &Brought,
    served: &Served,
    asked: &run::Asked<'_>,
) -> Result<Done, Ending> {
    let mut headers: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for name in served.parts.headers.keys() {
        let values = served
            .parts
            .headers
            .get_all(name)
            .iter()
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .collect();
        headers.insert(name.as_str(), values);
    }
    let shown = Shown::of(&served.body);
    // Copied: the two lists of warnings are one in the output, once per
    // request.
    let mut warnings = brought.said.warnings.clone();
    warnings.extend(served.warnings.iter().cloned());
    let output = RequestOutput {
        application: &brought.application,
        as_user: asked.user.id.as_str(),
        body: shown.text.as_deref(),
        body_base64: shown.base64.as_deref(),
        body_truncated: shown.truncated,
        headers,
        limits: &served.limits,
        method: asked.method.as_str(),
        migrations_applied: &brought.migrations_applied,
        notes: &brought.said.notes,
        operations: &served.operations,
        path: asked.path,
        printed: &served.printed,
        request_id: &served.request_id,
        standins: brought.standins_json(),
        status: served.parts.status.as_u16(),
        storages: brought.storages_json(),
        test_rows: brought.test_rows_json(),
        uncaught: &served.uncaught,
        version: brought.version,
        warnings: &warnings,
    };
    let text = in_words(&output, &shown);
    Ok(Done::of(&output, text)?)
}

/// What `vibe request --json` prints.
#[derive(Serialize)]
struct RequestOutput<'a> {
    application: &'a ApplicationName,
    #[serde(rename = "as")]
    as_user: &'a str,
    /// The body as text; null when it is not text.
    body: Option<&'a str>,
    body_base64: Option<&'a str>,
    body_truncated: bool,
    /// Each header's values, by its name.
    headers: BTreeMap<&'a str, Vec<String>>,
    /// The limits the request reached: the array an entry of the Logs has.
    limits: &'a [crate::app_logs::LimitRecord],
    method: &'a str,
    migrations_applied: &'a [String],
    notes: &'a [Notice],
    operations: &'a [LoggedEntry],
    path: &'a str,
    /// What the Application printed: a list of [`PrintedLine`].
    printed: &'a Open,
    request_id: &'a str,
    standins: Vec<run::StandinMade<'a>>,
    status: u16,
    storages: Vec<run::StorageMade<'a>>,
    test_rows: Vec<run::RowsLoaded<'a>>,
    /// The errors the Application did not catch: a list of texts.
    uncaught: &'a Open,
    version: u64,
    warnings: &'a [Notice],
}

/// A line the Application printed, as the Logs keep it.
#[derive(Default, Deserialize)]
struct PrintedLine {
    #[serde(default)]
    level: Open,
    #[serde(default)]
    message: Open,
    #[serde(default, deserialize_with = "lenient")]
    loading: bool,
}

/// The body in `path`, at most [`MAX_BODY_BYTES`].
fn read_data_file(path: &Path) -> Result<Bytes, Ending> {
    let cannot = |error: std::io::Error| {
        Ending::theirs(
            Exit::Failed,
            "data-file",
            &format!(
                "{} cannot be read ({error}): give a file you can read with --data-file, then run vibe request again",
                path.display()
            ),
        )
    };
    let file = File::open(path).map_err(cannot)?;
    let mut bytes = Vec::new();
    file.take(
        u64::try_from(MAX_BODY_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(1),
    )
    .read_to_end(&mut bytes)
    .map_err(cannot)?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(Ending::new(
            Exit::Usage,
            "usage",
            "a body is at most 1 MiB, and the file given with --data-file is larger".to_owned(),
        ));
    }
    Ok(Bytes::from(bytes))
}

/// What `vibe local operation-log` and `vibe local change-history` read.
pub(super) enum Reading {
    OperationLog {
        limit: u16,
    },
    ChangeHistory {
        limit: u16,
        table: Option<TableName>,
    },
}

/// `vibe local ...`: answered by the `vibe dev` of the project when one runs,
/// else alone.
async fn read(
    project: Option<&Path>,
    timeout: Option<Duration>,
    output: &Output,
    reading: Reading,
) -> Result<Done, Ending> {
    let project = project_path(project, WHO_LOCAL.command)?;
    check_local_state(&project, WHO_LOCAL.command)?;
    let local = Local::of(&project);
    let limit = timeout.unwrap_or(DEFAULT_TIMEOUT);
    let command = Command {
        who: &WHO_LOCAL,
        json: output.json,
        limit,
    };
    let mut signals = Signals::listen(&WHO_LOCAL)?;
    let progress = Progress::new(Stage::Programs);
    let found = control::running(&local);
    if found.is_none() && !local.has_run() {
        // Nothing made, nothing downloaded.
        return Ok(match reading {
            Reading::OperationLog { .. } => Done::of(
                &EntriesOutput { entries: &[] },
                "No local run was made in this project yet (vibe request makes one): the local Operation log is empty.\n".to_owned(),
            )?,
            Reading::ChangeHistory { .. } => Done::of(
                &ChangesOutput { changes: &[] },
                "No local run was made in this project yet (vibe request makes one): the local Change history is empty.\n".to_owned(),
            )?,
        });
    }
    let sent = control::Sent::Reading(control::reading_body(&reading));
    handed_or_alone(
        &project,
        &command,
        &mut signals,
        &progress,
        (found, &sent),
        Stage::Programs,
        async |base, held, tried| read_alone(base, &reading, &progress, held, tried).await,
    )
    .await
}

async fn read_alone(
    base: &Base<'_>,
    reading: &Reading,
    progress: &Progress,
    held: &Held,
    tried: Option<&control::Found>,
) -> Result<Alone, Ending> {
    let name = base.who.command;
    let programs = run::programs(base, progress).await?;
    let local = Local::of(base.project);
    if let Some(dev) = run::lock_project(base, &local, progress, held, tried).await? {
        return Ok(Alone::Dev(dev));
    }
    let pg = run::start_server(base, &programs, progress, held, Start::Resume).await?;
    progress.set(Stage::Reading);
    let database = Arc::new(
        PlatformDatabase::open(
            pg.platform_address(),
            &crate::platform_db::PoolLimits {
                size: 2,
                ..crate::platform_db::PoolLimits::default()
            },
        )
        .await
        .map_err(|error| open_failed(error, name))?,
    );
    let read = read_records(&database, reading, name).await;
    drop(database);
    read.map(Alone::Did)
}

/// What `vibe local operation-log --json` prints.
#[derive(Serialize)]
struct EntriesOutput<'a> {
    entries: &'a [LoggedEntry],
}

/// What `vibe local change-history --json` prints.
#[derive(Serialize)]
struct ChangesOutput<'a> {
    changes: &'a [crate::own_db::RecordedChange],
}

/// The local Operation log or Change history, as the command prints them.
async fn read_records(
    database: &Arc<PlatformDatabase>,
    reading: &Reading,
    name: &str,
) -> Result<Done, Ending> {
    let failed =
        |e: DbError| database_failed("local-records", "reading the local records", &e, name);
    match reading {
        Reading::OperationLog { limit } => {
            let entries = OperationLog::new(Arc::clone(database))
                .newest(*limit)
                .await
                .map_err(failed)?;
            let mut text = String::new();
            if entries.is_empty() {
                say!(text, "The local Operation log is empty.");
            }
            for entry in &entries {
                say!(text, "{}", record_line(entry));
                say!(text, "  {}", operation_line(entry));
                if let Some(statement) = entry.statement.as_deref() {
                    say!(text, "  {}", Theirs::from(statement));
                }
                text.push('\n');
            }
            Ok(Done::of(&EntriesOutput { entries: &entries }, text)?)
        }
        Reading::ChangeHistory { limit, table } => {
            let changes = crate::own_db::recorded_changes(database, table.as_ref(), *limit)
                .await
                .map_err(failed)?;
            let mut text = String::new();
            if changes.is_empty() {
                say!(text, "The local Change history has no change of that.");
            }
            for change in &changes {
                say!(
                    text,
                    "{} {} of {}.{} by {} ({}), request {}",
                    or_null(change.at.map(Timestamp::text).as_deref()),
                    or_null(change.kind.map(crate::own_db::ChangeKind::word)),
                    or_null(change.schema.as_deref()),
                    or_null(change.table.as_deref()),
                    or_null(change.user_id.as_deref()),
                    or_null(change.actor.as_deref()),
                    or_null(change.request.as_deref())
                );
                for (key, cell) in [
                    ("key", &change.key),
                    ("old", &change.old),
                    ("new", &change.new),
                    ("changed", &change.changed),
                ] {
                    if !cell.is_null() {
                        say!(text, "  {key}: {}", one_line(cell));
                    }
                }
                text.push('\n');
            }
            Ok(Done::of(&ChangesOutput { changes: &changes }, text)?)
        }
    }
}

/// `vibe local reset`: done by the `vibe dev` of the project when one runs,
/// else alone.
async fn reset(args: &ResetArgs) -> Result<Done, Ending> {
    let project = project_path(args.project.as_deref(), WHO_RESET.command)?;
    check_local_state(&project, WHO_RESET.command)?;
    let local = Local::of(&project);
    let limit = args.timeout.unwrap_or(DEFAULT_TIMEOUT);
    let command = Command {
        who: &WHO_RESET,
        json: args.output.json,
        limit,
    };
    let mut signals = Signals::listen(&WHO_RESET)?;
    let progress = Progress::new(Stage::Node);
    let found = control::running(&local);
    handed_or_alone(
        &project,
        &command,
        &mut signals,
        &progress,
        (found, &control::Sent::Reset),
        Stage::Node,
        async |base, held, tried| {
            let file = run::test_users_of(base.project, WHO_RESET.command)?;
            reset_alone(base, &file, &progress, held, tried).await
        },
    )
    .await
}

async fn reset_alone(
    base: &Base<'_>,
    file: &TestUsersFile,
    progress: &Progress,
    held: &Held,
    tried: Option<&control::Found>,
) -> Result<Alone, Ending> {
    let OwnRun { packages, pg, live } =
        match open_alone(base, progress, held, tried, Start::Fresh).await? {
            Opened::Own(opened) => *opened,
            Opened::Dev(dev) => return Ok(Alone::Dev(dev)),
        };
    let brought = run::bring_up(base, &pg, &live, file, &packages, progress, Start::Fresh).await;
    live.close().await;
    Ok(Alone::Did(reset_output(&brought?)?))
}

/// What `vibe local reset` prints.
fn reset_output(brought: &Brought) -> Result<Done, Ending> {
    let output = ResetOutput {
        application: &brought.application,
        migrations_applied: &brought.migrations_applied,
        notes: &brought.said.notes,
        reset: true,
        standins: brought.standins_json(),
        storages: brought.storages_json(),
        test_rows: brought.test_rows_json(),
        version: brought.version,
        warnings: &brought.said.warnings,
    };
    let mut text = String::new();
    say!(
        text,
        "The local databases of {} were started over: its local Version is {} again.",
        Theirs::from(brought.application.as_str()),
        brought.version
    );
    text.push_str(&brought_in_words(&Told {
        migrations_applied: output.migrations_applied,
        standins: &output.standins,
        storages: &output.storages,
        test_rows: &output.test_rows,
        warnings: output.warnings,
        notes: output.notes,
    }));
    Ok(Done::of(&output, text)?)
}

/// What `vibe local reset --json` prints.
#[derive(Serialize)]
struct ResetOutput<'a> {
    application: &'a ApplicationName,
    migrations_applied: &'a [String],
    notes: &'a [Notice],
    reset: bool,
    standins: Vec<run::StandinMade<'a>>,
    storages: Vec<run::StorageMade<'a>>,
    test_rows: Vec<run::RowsLoaded<'a>>,
    version: u64,
    warnings: &'a [Notice],
}

/// What a bring-up did, as it is told in words.
struct Told<'a> {
    migrations_applied: &'a [String],
    standins: &'a [run::StandinMade<'a>],
    storages: &'a [run::StorageMade<'a>],
    test_rows: &'a [run::RowsLoaded<'a>],
    warnings: &'a [Notice],
    notes: &'a [Notice],
}

/// What a bring-up did, in words: the migrations it applied, the stand-ins
/// it made, the test rows it loaded, its warnings and notes.
fn brought_in_words(brought: &Told<'_>) -> String {
    let mut text = String::new();
    if !brought.migrations_applied.is_empty() {
        let names: Vec<String> = brought
            .migrations_applied
            .iter()
            .map(|name| Theirs::from(name.as_str()).to_string())
            .collect();
        say!(text, "Migrations applied: {}", names.join(", "));
    }
    for standin in brought.standins {
        if standin.made {
            say!(
                text,
                "The stand-in of {} was made from its standin.sql.",
                Theirs::from(standin.resource.as_str())
            );
        }
    }
    for storage in brought.storages {
        say!(
            text,
            "The local Storage of {} is at {}.",
            Theirs::from(storage.resource.as_str()),
            Theirs::from(storage.directory.as_str())
        );
    }
    for loaded in brought.test_rows {
        say!(
            text,
            "Test rows loaded from {}: {} rows.",
            Theirs::from(loaded.file),
            loaded.rows
        );
    }
    for (list, label) in [(brought.warnings, "Warning"), (brought.notes, "Note")] {
        for item in list {
            say!(
                text,
                "{label} ({}): {}",
                Theirs::from(item.reason.as_str()),
                Theirs::from(item.message.as_str())
            );
        }
    }
    text
}

/// The response's body as it is printed.
struct Shown {
    text: Option<String>,
    base64: Option<String>,
    truncated: bool,
}

impl Shown {
    fn of(bytes: &[u8]) -> Self {
        let truncated = bytes.len() > MAX_BODY_BYTES;
        let kept = bytes.get(..MAX_BODY_BYTES).unwrap_or(bytes);
        let text = match std::str::from_utf8(kept) {
            Ok(text) => Some(text.to_owned()),
            // Cut inside a character: the text up to it.
            Err(error) if truncated && error.error_len().is_none() => kept
                .get(..error.valid_up_to())
                .and_then(|valid| std::str::from_utf8(valid).ok())
                .map(str::to_owned),
            Err(_) => None,
        };
        match text {
            Some(text) => Self {
                text: Some(text),
                base64: None,
                truncated,
            },
            None => Self {
                text: None,
                base64: Some(base64(kept)),
                truncated,
            },
        }
    }
}

/// Standard base64, with padding: the `base64` crate's.
fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Text of the project's or the Application's, escaped, its line ends
/// kept.
fn escaped_lines(text: &str) -> String {
    text.split('\n')
        .map(|line| Theirs::from(line).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `value` as one escaped line: a text as it is, anything else as JSON.
fn one_line(value: &Open) -> String {
    match value.to::<String>() {
        Ok(text) => Theirs::from(text.as_str()).to_string(),
        Err(_) => Theirs::from(value.compact().as_str()).to_string(),
    }
}

/// What `vibe request` prints in words.
fn in_words(output: &RequestOutput<'_>, shown: &Shown) -> String {
    let mut text = String::new();
    let status = output.status;
    let reason = hyper::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    say!(text, "{status} {reason}");
    for (name, values) in &output.headers {
        for value in values {
            say!(text, "{name}: {}", Theirs::from(value.as_str()));
        }
    }
    text.push('\n');
    match (&shown.text, &shown.base64) {
        (Some(body), _) => {
            text.push_str(&escaped_lines(body));
            if !body.is_empty() && !body.ends_with('\n') {
                text.push('\n');
            }
        }
        (None, Some(base64)) => say!(text, "(the body is not text; in base64:)\n{base64}"),
        (None, None) => {}
    }
    if shown.truncated {
        say!(text, "(the body was longer: its first MiB is shown)");
    }
    text.push('\n');
    say!(
        text,
        "As {}: {} {} of {}, Version {} (request {})",
        Theirs::from(output.as_user),
        Theirs::from(output.method),
        Theirs::from(output.path),
        Theirs::from(output.application.as_str()),
        output.version,
        Theirs::from(output.request_id)
    );
    let printed = output
        .printed
        .to::<Vec<ObjectOnly<PrintedLine>>>()
        .unwrap_or_default()
        .into_iter()
        .map(|line| line.0)
        .collect::<Vec<_>>();
    if !printed.is_empty() {
        say!(text, "Printed:");
        for line in &printed {
            let loading = if line.loading { " (while loading)" } else { "" };
            say!(
                text,
                "  {}{loading}: {}",
                one_line(&line.level),
                one_line(&line.message)
            );
        }
    }
    let uncaught = output.uncaught.to::<Vec<Open>>().unwrap_or_default();
    if !uncaught.is_empty() {
        say!(text, "Uncaught:");
        for error in &uncaught {
            say!(text, "  {}", one_line(error));
        }
    }
    for record in output.limits {
        say!(text, "{}", super::logs::limit_words(record));
    }
    if !output.operations.is_empty() {
        say!(text, "Operations:");
        for entry in output.operations {
            say!(text, "  {}", operation_line(entry));
        }
    }
    text.push_str(&brought_in_words(&Told {
        migrations_applied: output.migrations_applied,
        standins: &output.standins,
        storages: &output.storages,
        test_rows: &output.test_rows,
        warnings: output.warnings,
        notes: output.notes,
    }));
    text
}

/// One operation of the Operation log, on one line: its Resource or the
/// own database, its outcome, the reason of a refusal. The entry of a
/// `fetch` shows the host it called (`→ <host>`) where another shows its
/// Resource.
fn operation_line(entry: &LoggedEntry) -> String {
    let target = if let Some(host) = entry.host.as_deref() {
        format!("\u{2192} {}", Theirs::from(host))
    } else if entry.own_database {
        "the own database".to_owned()
    } else {
        entry.resource.as_deref().map_or_else(
            || "(no Resource)".to_owned(),
            |r| Theirs::from(r).to_string(),
        )
    };
    let mut line = format!(
        "{target}: {} {}",
        Theirs::from(entry.operation.as_str()),
        entry.outcome.word()
    );
    if let Some(reason) = entry.reason.as_deref() {
        put!(line, " ({})", Theirs::from(reason));
    }
    if let Some(rows) = entry.rows {
        put!(line, ", {rows} rows");
    }
    if let Some(error) = entry.error.as_deref() {
        put!(line, ": {}", Theirs::from(error));
    }
    line
}

/// The first line of an entry in the local Operation log: its time, its
/// request, its User and its Application with the Version, a member that
/// is `null` as the word `null`.
fn record_line(entry: &LoggedEntry) -> String {
    format!(
        "{} request {} as {} ({} {})",
        Theirs::from(entry.time.text().as_str()),
        or_null(entry.request.as_deref()),
        or_null(entry.user.as_deref()),
        or_null(entry.application.as_deref()),
        entry
            .version
            .map_or_else(|| "null".to_owned(), |version| version.to_string())
    )
}

/// A text of an entry as one escaped line, `null` where it has none: how
/// the words showed a member that was `null`.
fn or_null(text: Option<&str>) -> String {
    text.map_or_else(|| "null".to_owned(), |text| Theirs::from(text).to_string())
}

/// `postgres-failed`: what it carries beside its reason and its message.
#[cfg(test)]
mod postgres_failed_tests {
    use std::time::Duration;

    use serde_json::json;

    use super::{PgFailed, PostgresFailedExtras, Seconds};
    use crate::platform_db::Cause;

    fn shown(failed: &PgFailed) -> serde_json::Value {
        let (_, done) = failed.ending("vibe dev").printed();
        let mut wire = serde_json::to_value(&done.json).expect("a report is written");
        // The message is the tool's sentence: not what is held here.
        if let Some(error) = wire.get_mut("error").and_then(|e| e.as_object_mut()) {
            error.remove("message");
        }
        wire
    }

    #[test]
    fn a_whole_number_of_seconds_is_an_integer_and_a_fraction_a_float() {
        let whole = PgFailed::timed_out("start", "starting", Duration::from_secs(5));
        assert_eq!(
            shown(&whole),
            json!({"error": {"reason": "postgres-failed", "step": "start",
                "cause": "timed-out", "limit_seconds": 5}})
        );
        let part = PgFailed::timed_out("start", "starting", Duration::from_millis(1500));
        assert_eq!(
            shown(&part),
            json!({"error": {"reason": "postgres-failed", "step": "start",
                "cause": "timed-out", "limit_seconds": 1.5}})
        );
    }

    #[test]
    fn a_limit_and_an_sqlstate_are_absent_when_there_are_none() {
        let lost = PgFailed::new("connect", "connecting", Cause::Connection);
        let wire = shown(&lost);
        assert_eq!(wire["error"]["step"], json!("connect"));
        assert!(wire["error"].get("limit_seconds").is_none());
        assert!(wire["error"].get("sqlstate").is_none());
    }

    #[test]
    fn the_extras_read_back_as_written() {
        let extras = PostgresFailedExtras {
            step: "s",
            cause: "server",
            limit_seconds: Some(Seconds::Fractional(0.5)),
            sqlstate: Some("23505"),
        };
        let wire = serde_json::to_value(&extras).expect("written");
        assert_eq!(
            wire,
            json!({"step": "s", "cause": "server", "limit_seconds": 0.5, "sqlstate": "23505"})
        );
        // Borrowed texts are read from text, not from a value.
        let written = wire.to_string();
        assert_eq!(
            serde_json::from_str::<PostgresFailedExtras>(&written).expect("read"),
            extras
        );
        let whole = serde_json::to_value(Seconds::Whole(7)).expect("written");
        assert_eq!(whole, json!(7));
        assert_eq!(
            serde_json::from_value::<Seconds>(whole).expect("read"),
            Seconds::Whole(7)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{NoRandomness, data_file, data_text, header, method, request_path, table};

    fn words<T>(result: Result<T, super::Rejected>) -> Option<String> {
        result.err().map(|e| e.to_string())
    }

    /// Standard base64 with padding, on the vectors of RFC 4648 section 10
    /// and on every length and byte value.
    #[test]
    fn base64_is_the_standard_one() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(super::base64(plain.as_bytes()), encoded);
        }
        let every: Vec<u8> = (0..=u8::MAX).collect();
        assert_eq!(
            super::base64(&every),
            "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+P0BBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWltcXV5fYGFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9fn+AgYKDhIWGh4iJiouMjY6PkJGSk5SVlpeYmZqbnJ2en6ChoqOkpaanqKmqq6ytrq+wsbKztLW2t7i5uru8vb6/wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t/g4eLj5OXm5+jp6uvs7e7v8PHy8/T19vf4+fr7/P3+/w=="
        );
    }

    /// The sentences are those of the HEAD parsers (they returned a `String` as the error).
    #[test]
    fn the_parsers_refuse_in_the_words_they_had() {
        let tool_own = "is the tool's own: Host, Content-Length and every x-vm- header are set by vibe request";
        let cases = [
            (
                words(request_path("x")),
                "the path begins with /, such as /incidents or /incidents?open=true",
            ),
            (
                words(request_path("/a b")),
                "not a path and query a request can have",
            ),
            (
                words(method("GE T")),
                "not a method: a token such as GET, POST or PATCH",
            ),
            (words(header("nocolon")), "a header is \"<name>: <value>\""),
            (words(header("bad name: v")), "not a header's name"),
            (words(header("Host: x")), &format!("host {tool_own}")),
            (words(header("X-Vm-Y: x")), &format!("x-vm-y {tool_own}")),
            (words(header("a: \u{1}")), "not a header's value"),
            (
                words(data_text(&"a".repeat(1024 * 1024 + 1))),
                "a body is at most 1 MiB",
            ),
            (words(data_file("/nonexistent-file-for-test")), ""),
            (
                words(table("a.b.c")),
                "a table is <table> or <schema>.<table>",
            ),
            (words(table(".b")), "a table is <table> or <schema>.<table>"),
        ];
        for (got, expected) in cases {
            if expected.is_empty() {
                assert_eq!(got, None);
            } else {
                assert_eq!(got.as_deref(), Some(expected));
            }
        }
    }

    #[test]
    fn no_randomness_says_what_it_said() {
        assert_eq!(
            NoRandomness::Password.to_string(),
            "no randomness for a password"
        );
        assert_eq!(
            NoRandomness::System.to_string(),
            "the system gave no randomness"
        );
        assert_eq!(
            NoRandomness::InstallationKey.to_string(),
            "the operating system gave no randomness for the installation's key"
        );
    }

    /// One operation of a request on one line: where it went, how it ended.
    #[test]
    fn an_operation_is_one_line() {
        use crate::oplog::testing::{failed, refused};
        assert_eq!(
            super::operation_line(&refused()),
            "orders: query refused (no-grant)"
        );
        assert_eq!(
            super::operation_line(&failed()),
            "the own database: execute failed, 0 rows: 23505"
        );
        let mut call = refused();
        call.host = Some("api.example.com".to_owned());
        call.resource = None;
        call.operation = "fetch".to_owned();
        call.reason = None;
        assert_eq!(
            super::operation_line(&call),
            "\u{2192} api.example.com: fetch refused"
        );
        let mut none = refused();
        none.resource = None;
        assert!(super::operation_line(&none).starts_with("(no Resource): "));
    }

    /// A member of an entry that is `null` is the word `null` in the local
    /// Operation log's lines, as it was.
    #[test]
    fn a_null_member_is_the_word_null() {
        assert_eq!(super::or_null(None), "null");
        assert_eq!(super::or_null(Some("ada")), "ada");
    }

    /// The first line of an entry: `null` members are the word `null`, and
    /// text from the platform is neutralised.
    #[test]
    fn a_record_line_says_null_and_neutralises() {
        use crate::oplog::testing::refused;
        assert_eq!(
            super::record_line(&refused()),
            "2026-11-29T10:11:12.345678Z request req-1 as ada (crm 3)"
        );
        let mut entry = refused();
        entry.user = None;
        entry.version = None;
        entry.request = None;
        assert_eq!(
            super::record_line(&entry),
            "2026-11-29T10:11:12.345678Z request null as null (crm null)"
        );
        entry.user = Some("a\u{1b}[31m\nb".to_owned());
        let line = super::record_line(&entry);
        assert!(!line.contains('\u{1b}') && !line.contains('\n'), "{line:?}");
        assert!(line.contains("a\\u{1b}[31m\\u{a}b"), "{line}");
    }

    /// An entry of the platform's own (`actor` `platform`, an own
    /// database) and hostile text are one line, escaped.
    #[test]
    fn an_operation_line_neutralises_what_the_platform_sent() {
        use crate::oplog::testing::failed;
        let mut entry = failed();
        entry.resource = Some("r\u{1b}[2J\nx".to_owned());
        entry.own_database = false;
        entry.operation = "o\u{7}p".to_owned();
        entry.error = Some("e\u{202e}rr".to_owned());
        let line = super::operation_line(&entry);
        for raw in ['\u{1b}', '\n', '\u{7}', '\u{202e}'] {
            assert!(!line.contains(raw), "{line:?}");
        }
        assert!(
            line.contains("\\u{1b}") && line.contains("\\u{202e}"),
            "{line}"
        );
    }
}
