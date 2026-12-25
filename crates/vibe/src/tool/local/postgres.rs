//! The project's private Postgres (blackbox/CONTRACT.md, "The local loop:
//! What a run does", steps 1 to 3): its programs ([`programs`]), the
//! project's local state under `.vibe/local/` ([`Local`]: the lock, the
//! passwords, the data), and the server itself ([`Server`]), started for a
//! run and stopped before the command ends.
//!
//! **Listening.** On `127.0.0.1` only, on a port free at that moment, with no
//! Unix socket (`unix_socket_directories` empty), and `pg_hba.conf` holding
//! one line: `scram-sha-256` from `127.0.0.1`. Its superuser
//! ([`SUPERUSER`]) and the platform's role ([`PLATFORM_ROLE`], `CREATEDB
//! CREATEROLE`, no superuser) have passwords made from the system's
//! randomness at the first run, kept only in `.vibe/local/state.json` (mode
//! `0600`; the folder is `0700`). initdb is given the superuser's in a file
//! of mode `0600` it reads and that is removed after; the platform's role
//! gets only its SCRAM verifier. No password is ever an argument, printed or
//! logged.
//!
//! **Stopping.** [`Server::stop`] asks for a fast shutdown (`SIGINT`) and
//! waits up to [`STOP_WAIT`]; then an immediate one (`SIGQUIT`); then
//! `SIGKILL` to its whole process group. A server dropped without being
//! stopped is sent `SIGKILL` (its group too). In a command owned by an MCP
//! session the server joins a guard leader's process group (see
//! `tool::child`), and the guard ends the group if the command itself dies;
//! the command still signals the postmaster directly for the graceful ways.
//! A server left running by a run killed outright is found by its
//! `postmaster.pid` and stopped by the next run ([`stop_leftover`]), but
//! only once it has shown it is this project's: it accepts this project's
//! superuser and password on the port the file names and says its data
//! folder is this project's.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process};

use super::super::Exit;
use super::super::child::{self, BoundedWait, Kept};
use super::download::{self, Archive};
use super::{NoRandomness, PgFailed};
use crate::hidden::HiddenText;
use crate::platform_db::{Cause, Connection, DatabaseAddress, Ident, Literal, sql};
use crate::wait::Probe;
use tokio_postgres::error::SqlState;

/// The variable naming a Postgres the Builder has.
pub(super) const BIN_VARIABLE: &str = crate::config::Variable::LocalPostgresBin.name();

/// The variable naming a mirror of Maven Central.
pub(super) const MIRROR_VARIABLE: &str = crate::config::Variable::LocalPostgresMirror.name();

/// The superuser initdb makes.
const SUPERUSER: &str = "vm_superuser";

/// What is read of `state.json`: far above its few hundred bytes.
const STATE_BYTES: u64 = 64 * 1024;

/// What is read of `postmaster.pid`: its fields are in its first lines; the
/// rest is never looked at.
const PID_BYTES: u64 = 4 * 1024;

/// What is read of `postgres.log` to explain a failed start: far above what
/// Postgres writes there while it starts.
const LOG_BYTES: u64 = 64 * 1024;

use crate::platform_db::project::Port;
pub(super) use crate::platform_db::project::{HOST, PLATFORM_ROLE};

/// How long `postgres --version` may take.
const VERSION_WAIT: Duration = Duration::from_secs(10);

/// How long initdb may take.
const INITDB_WAIT: Duration = Duration::from_secs(120);

/// How long the server may take to say it is ready.
const READY_WAIT: Duration = Duration::from_secs(60);

/// How long each way of stopping is given before the next.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// How long a connection may take to open (the leftover's check, the first
/// run's set-up).
pub(super) const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// How long a refused connection is tried again before what a
/// `postmaster.pid` names is taken for gone: a server of ours that was just
/// started listens within it.
const REFUSED_WAIT: Duration = Duration::from_secs(3);

/// Ports tried before starting is given up.
const PORT_ATTEMPTS: usize = 5;

/// How often a lock, a server's readiness or its end is looked at.
const POLL: Duration = Duration::from_millis(10);

/// How often the lock is tried while another command holds it.
pub(super) const LOCK_POLL: Duration = Duration::from_millis(100);

/// What is kept of a program's words.
const WORDS_BYTES: usize = 16 * 1024;

/// Why the private Postgres cannot be had: `postgres-unavailable`, naming
/// both variables. `what` is the tool's own words.
pub(super) fn unavailable(what: &str, command: &str) -> super::super::Ending {
    super::super::Ending::new(
        Exit::Failed,
        "postgres-unavailable",
        format!(
            "The private Postgres of the local run cannot be had: {what}. Name the folder of a Postgres 18 you have (its bin folder, with postgres, initdb and pg_ctl) with {BIN_VARIABLE}, or a mirror of Maven Central with {MIRROR_VARIABLE}, then run {command} again"
        ),
    )
}

/// A password of the local state's. It has no `Debug` and no `Display`.
pub(super) struct Secret(HiddenText);

impl Secret {
    pub(super) fn generate() -> Result<Self, NoRandomness> {
        crate::random::hex::<32>()
            .map(|text| Self(HiddenText::new(text)))
            .map_err(|_| NoRandomness::Password)
    }

    /// A copy, for an address or a role that is given it.
    pub(super) fn copy(&self) -> String {
        self.0.as_str().to_owned()
    }

    /// Its SCRAM verifier: what Postgres is told instead of the password.
    pub(super) fn verifier(&self) -> String {
        postgres_protocol::password::scram_sha_256(self.0.as_str().as_bytes())
    }
}

/// The directory of the Postgres programs.
pub(super) struct Programs {
    bin: PathBuf,
}

impl Programs {
    fn program(&self, name: &str) -> PathBuf {
        self.bin.join(name)
    }
}

/// The user's own folder the programs are downloaded into:
/// `$XDG_DATA_HOME/vibe/postgres/` when that is absolute, else
/// `$HOME/.local/share/vibe/postgres/`.
fn data_folder() -> Option<PathBuf> {
    crate::config::settings()
        .data_folder()
        .map(|data| data.join("vibe").join("postgres"))
}

/// The programs: those `VIBE_LOCAL_POSTGRES_BIN` names, or those in the
/// user's own folder, downloaded there first if they are not (`say` tells
/// the Builder before it starts). `own` is the command's own folder.
pub(super) async fn programs(
    own: &Path,
    command: &str,
    say: impl FnOnce(&str),
) -> Result<Programs, super::super::Ending> {
    // A mirror that is no address is refused before any work begins,
    // whether or not a download is needed.
    let mirror = match &crate::config::settings().local_postgres_mirror {
        Ok(mirror) => mirror.as_deref(),
        Err(problem) => {
            return Err(super::super::Ending::new(
                Exit::Failed,
                "postgres-unavailable",
                format!("{problem}, then run {command} again"),
            ));
        }
    };
    if let Some(bin) = crate::config::settings().local_postgres_bin.as_deref() {
        // Copied: the folder is kept in the programs, for the run.
        let programs = Programs {
            bin: bin.to_path_buf(),
        };
        return match checked(&programs, own).await {
            Ok(()) => Ok(programs),
            Err(Unchecked::Version(found)) => Err(super::super::Ending::new(
                Exit::Failed,
                "postgres-unavailable",
                format!(
                    "The private Postgres of the local run cannot be had: {BIN_VARIABLE} names {}, which holds Postgres {found}, and the local run needs Postgres {MAJOR}. Unset {BIN_VARIABLE} so that {command} downloads a Postgres {MAJOR} itself (or name the folder of a Postgres {MAJOR} you have with it), then run {command} again",
                    programs.bin.display()
                ),
            )),
            Err(Unchecked::Other(why)) => Err(unavailable(
                &format!(
                    "{BIN_VARIABLE} names {}, which {why}",
                    programs.bin.display()
                ),
                command,
            )),
        };
    }
    let Some(archive) = Archive::for_this_machine() else {
        return Err(unavailable(
            &format!(
                "this program has no build of Postgres for {} {}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
            command,
        ));
    };
    let Some(folder) = data_folder() else {
        return Err(unavailable(
            "neither XDG_DATA_HOME nor HOME is an absolute path, so there is no folder of yours to keep it in",
            command,
        ));
    };
    let bin = folder.join(archive.folder_name()).join("bin");
    if !bin.join("postgres").is_file() {
        let base = mirror.map_or_else(|| download::MAVEN_CENTRAL.to_owned(), str::to_owned);
        say(&format!(
            "Postgres {} is not on this machine yet: downloading it, once, from {base} into {} (it is kept there for every project)",
            download::VERSION,
            folder.display()
        ));
        // A VIBE_CA_FILE that cannot be used is found by the download when
        // it is about to connect over https (the base address, in any
        // letter case, or a redirect to one), and carried here as its own
        // cause: the tool's `ca-file`.
        download::download(&archive, &base, &folder)
            .await
            .map_err(|failed| match failed {
                download::Failed::CaFile(why) => {
                    super::super::Ending::new(Exit::Failed, "ca-file", why.to_string())
                }
                why => unavailable(&format!("the download failed: {why}"), command),
            })?;
    }
    let programs = Programs { bin };
    match checked(&programs, own).await {
        Ok(()) => Ok(programs),
        Err(why) => Err(unavailable(
            &format!("{} {why}", programs.bin.display()),
            command,
        )),
    }
}

/// The one major version of Postgres the platform runs on
/// (blackbox/CONTRACT.md, "One Postgres version").
const MAJOR: u32 = crate::platform_db::POSTGRES_MAJOR;

/// Why a folder's programs are not taken.
#[derive(Debug, thiserror::Error)]
enum Unchecked {
    /// Its `postgres` is of another major version: the version it says.
    #[error("holds Postgres {0}, and the local run needs Postgres {MAJOR}")]
    Version(String),
    /// Anything else, in words.
    #[error("{0}")]
    Other(String),
}

/// That `programs` holds `postgres`, `initdb` and `pg_ctl`, and that
/// `postgres` is a Postgres 18 (any minor, a beta included); else why not.
async fn checked(programs: &Programs, own: &Path) -> Result<(), Unchecked> {
    for name in ["postgres", "initdb", "pg_ctl"] {
        if !programs.program(name).is_file() {
            return Err(Unchecked::Other(format!("has no {name}")));
        }
    }
    let ran = tokio::time::timeout(
        VERSION_WAIT,
        child::run(
            programs.program("postgres"),
            own,
            own,
            &[OsStr::new("--version")],
            Kept::up_to(WORDS_BYTES),
            Kept::up_to(WORDS_BYTES),
        ),
    )
    .await
    .map_err(|_| {
        Unchecked::Other("has a postgres that did not say its version in time".to_owned())
    })?
    .map_err(|e| Unchecked::Other(format!("has a postgres that cannot be run ({e})")))?;
    let said = ran.out.text();
    // `postgres (PostgreSQL) 18.6`, and whatever a distribution adds after
    // the number (`(Homebrew)`, `(Debian 18.6-1)`) or in it (`18beta1`).
    let number = said
        .split_once("(PostgreSQL)")
        .and_then(|(_, rest)| rest.split_whitespace().next());
    let major = number
        .map(|number| {
            number
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|m| m.parse::<u32>().ok());
    match (major, number) {
        _ if !ran.status.success() => Err(Unchecked::Other(
            "has a postgres that did not say its version (it failed)".to_owned(),
        )),
        (Some(MAJOR), _) => Ok(()),
        (Some(_), Some(number)) => Err(Unchecked::Version(number.to_owned())),
        _ => Err(Unchecked::Other(
            "has a postgres that does not say its version".to_owned(),
        )),
    }
}

/// The project's local state: `.vibe/local/`.
pub(super) struct Local {
    pub dir: PathBuf,
}

/// The passwords of the local state, and whether the first run's set-up
/// was done.
pub(super) struct State {
    pub superuser: Secret,
    pub platform: Secret,
    pub ready: bool,
}

/// How waiting for the project's lock ended.
pub(super) enum Taken<T> {
    Lock(Lock),
    /// What the caller turned to instead.
    Other(T),
}

/// The lock of the project's local runs: held while the file is open; the
/// kernel lets go of it when the process ends, however it ends.
pub(super) struct Lock {
    _file: File,
}

impl Local {
    pub(super) fn of(project: &Path) -> Self {
        Self {
            dir: project.join(".vibe").join("local"),
        }
    }

    /// Whether a run ever made the private Postgres here.
    pub(super) fn has_run(&self) -> bool {
        self.data().join("PG_VERSION").is_file() && self.dir.join("state.json").is_file()
    }

    /// The data folder.
    pub(super) fn data(&self) -> PathBuf {
        self.dir.join("postgres")
    }

    /// Makes `.vibe/local/` (mode `0700`) unless it is there.
    pub(super) fn make(&self) -> Result<(), LocalProblem> {
        let cannot = |error: std::io::Error| LocalProblem::Io {
            path: self.dir.clone(),
            what: "made",
            error,
        };
        if let Some(parent) = self.dir.parent() {
            DirBuilder::new()
                .recursive(true)
                .create(parent)
                .map_err(cannot)?;
        }
        match crate::disk::create_private_folder(&self.dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                match fs::symlink_metadata(&self.dir) {
                    Ok(meta) if meta.is_dir() => Ok(()),
                    _ => Err(LocalProblem::NotAFolder {
                        dir: self.dir.clone(),
                    }),
                }
            }
            Err(error) => Err(cannot(error)),
        }
    }

    /// Empties the private Postgres's data folder, for a reset: what the
    /// local runs made goes with it. The caller holds the lock and has
    /// stopped the server.
    pub(super) fn empty_data(&self) -> Result<(), LocalProblem> {
        let data = self.data();
        empty_folder(&data).map_err(|error| LocalProblem::Io {
            path: data,
            what: "emptied",
            error,
        })
    }

    /// New passwords, for a reset: the state written anew, whole.
    pub(super) fn renew_state(&self) -> Result<State, StateFailed> {
        let state = State {
            superuser: Secret::generate().map_err(StateFailed::NoRandomness)?,
            platform: Secret::generate().map_err(StateFailed::NoRandomness)?,
            ready: false,
        };
        self.write_state(&state).map_err(StateFailed::State)?;
        Ok(state)
    }

    /// Takes the lock, trying every [`LOCK_POLL`] while another command
    /// holds it; the caller bounds the wait. While it is held, `other` is
    /// asked at each try whether what holds it is something the caller
    /// would rather turn to (a `vibe dev` that now listens): if so, the wait
    /// ends with that. `waiting` is called once, when the lock was found
    /// held at two tries in a row: a command that only looks whether the
    /// lock is held takes it for a moment, which is not worth a line.
    pub(super) async fn lock<T>(
        &self,
        waiting: impl FnOnce(),
        mut other: impl FnMut() -> Option<T>,
    ) -> Result<Taken<T>, LocalProblem> {
        let path = self.dir.join("lock");
        let nofollow = super::nofollow().ok_or_else(|| LocalProblem::NoNofollow {
            path: path.clone(),
            what: "opened",
        })?;
        let file = crate::disk::private_file(OpenOptions::new().read(true).write(true))
            .create(true)
            .truncate(false)
            // A link at the lock is not followed, nor its target made.
            .custom_flags(nofollow)
            .open(&path)
            .map_err(|error| LocalProblem::Io {
                path: path.clone(),
                what: "opened",
                error,
            })?;
        let mut waiting = Some(waiting);
        let mut held_before = false;
        // Tried every `LOCK_POLL`; the caller bounds the wait.
        let found = crate::wait::forever(LOCK_POLL, async || {
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => Some(Ok(None)),
                Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => {
                    if let Some(found) = other() {
                        return Some(Ok(Some(found)));
                    }
                    if held_before && let Some(waiting) = waiting.take() {
                        waiting();
                    }
                    held_before = true;
                    None
                }
                Err(error) => Some(Err(error)),
            }
        })
        .await;
        match found {
            Ok(None) => Ok(Taken::Lock(Lock { _file: file })),
            Ok(Some(found)) => Ok(Taken::Other(found)),
            Err(error) => Err(LocalProblem::CannotLock { path, error }),
        }
    }

    /// The state, made (new passwords) when it is not there.
    pub(super) fn state(&self) -> Result<State, StateFailed> {
        let path = self.dir.join("state.json");
        // A link at `state.json` is not followed, a pipe or a device is not
        // waited on, only a regular file is read, and at most its few
        // hundred bytes (far below `STATE_BYTES`).
        let read = super::read_plain_file(&path, STATE_BYTES);
        match read {
            Ok(Some(bytes)) => {
                // A file the tool wrote and a person may have touched: read as
                // written, and nothing else.
                let file: StateFile =
                    crate::open::read(&bytes).map_err(|_| StateFailed::State(self.broken()))?;
                Ok(State {
                    superuser: Secret(file.superuser),
                    platform: Secret(file.platform),
                    ready: file.ready,
                })
            }
            Ok(None) => {
                if self.data().exists() {
                    return Err(StateFailed::State(self.broken()));
                }
                let state = State {
                    superuser: Secret::generate().map_err(StateFailed::NoRandomness)?,
                    platform: Secret::generate().map_err(StateFailed::NoRandomness)?,
                    ready: false,
                };
                self.write_state(&state).map_err(StateFailed::State)?;
                Ok(state)
            }
            Err(error) => Err(StateFailed::State(LocalProblem::Io {
                path,
                what: "read",
                error,
            })),
        }
    }

    /// The local run's installation key: 32 random bytes in base64 in
    /// `.vibe/local/secret-key`, mode `0600`, made at the first run and read
    /// as it is from then on (blackbox/CONTRACT.md, "Resources and Grants in
    /// full: At start"). Never read from the environment, never printed;
    /// `vibe local reset` leaves it in place. A link there is not followed:
    /// the caller's check of the local state has named it already, and this
    /// refuses it too.
    pub(super) fn secret_key(
        &self,
    ) -> Result<crate::credentials::key::InstallationKey, StateFailed> {
        let path = self.dir.join("secret-key");
        let unreadable = |error: std::io::Error| {
            StateFailed::State(LocalProblem::KeyUnreadable {
                path: path.clone(),
                error,
            })
        };
        // The platform must be able to refuse a link, as the read below does.
        super::nofollow().ok_or_else(|| {
            StateFailed::State(LocalProblem::KeyNoNofollow { path: path.clone() })
        })?;
        match super::read_plain_file(&path, STATE_BYTES) {
            Ok(Some(bytes)) => {
                let text = String::from_utf8(bytes).map_err(|_| {
                    StateFailed::State(LocalProblem::KeyNotText { path: path.clone() })
                })?;
                crate::credentials::key::InstallationKey::from_base64(&text, || {
                    format!(
                        "{} is not an installation's key: it must be 32 random bytes in base64. Remove it, and the next run makes a new one (the local databases' Resources and own databases get new logins)",
                        path.display()
                    )
                })
                .map_err(|problem| StateFailed::State(LocalProblem::Key(problem)))
            }
            Ok(None) => {
                let key = crate::credentials::key::InstallationKey::random()
                    .ok_or(StateFailed::NoRandomness(NoRandomness::InstallationKey))?;
                // Made once and never replaced: `write_new_atomic` fails
                // (`AlreadyExists`) where anything is at the name, a link
                // too (never followed), as `create_new` with `O_NOFOLLOW`
                // did; it also works where hard links are refused.
                let text = key.to_base64_line();
                let written = crate::disk::write_new_atomic(
                    &path,
                    text.as_bytes(),
                    Some(crate::disk::PRIVATE_FILE),
                );
                match written {
                    Ok(()) => {}
                    Err(crate::disk::WriteNew::NoRandomness) => {
                        return Err(StateFailed::NoRandomness(NoRandomness::InstallationKey));
                    }
                    Err(crate::disk::WriteNew::Io(error)) => {
                        return Err(StateFailed::State(LocalProblem::Io {
                            path: path.clone(),
                            what: "written",
                            error,
                        }));
                    }
                }
                Ok(key)
            }
            Err(error) => Err(unreadable(error)),
        }
    }

    fn broken(&self) -> LocalProblem {
        LocalProblem::Broken {
            path: self.dir.join("state.json"),
        }
    }

    /// Writes the state whole: to a new file of mode `0600`, then renamed.
    pub(super) fn write_state(&self, state: &State) -> Result<(), LocalProblem> {
        let path = self.dir.join("state.json");
        let partial = self.dir.join(".state.json.partial");
        let text = serde_json::to_string(&StateFile {
            // Copies made on purpose, once, to be written to the file.
            platform: state.platform.0.clone(),
            ready: state.ready,
            superuser: state.superuser.0.clone(),
        })
        .map_err(|error| LocalProblem::NotWritten {
            path: path.clone(),
            error,
        })?;
        // The platform must be able to refuse a link, as it was asked to
        // before. The write itself follows none: its temporary file is made
        // with `create_new` (an existing name, a link too, is refused,
        // never followed) and the rename replaces a link at `state.json`
        // itself, not what it points to.
        super::nofollow().ok_or_else(|| LocalProblem::NoNofollow {
            path: path.clone(),
            what: "written",
        })?;
        let written = crate::disk::write_atomic(
            &path,
            text.as_bytes(),
            &crate::disk::Atomic {
                temporary: &partial,
                mode: Some(crate::disk::PRIVATE_FILE),
            },
        );
        written.map_err(|error| LocalProblem::Io {
            path,
            what: "written",
            error,
        })
    }

    /// Makes the data folder with initdb, unless it is there; then makes
    /// `pg_hba.conf` its one line. `own` is the command's own folder. Its
    /// step is `initdb`: making the data folder with initdb; it fails
    /// `timed-out` past [`INITDB_WAIT`], else `ended` (initdb failed). A
    /// data folder or `pg_hba.conf` that cannot be written is `local-state`.
    pub(super) async fn initdb(
        &self,
        programs: &Programs,
        state: &State,
        own: &Path,
    ) -> Result<(), StartFailed> {
        const STEP: &str = "initdb";
        const WHAT: &str = "making its data folder with initdb";
        let ended = |said: String| PgFailed::new(STEP, WHAT, Cause::Ended).said(said);
        let data = self.data();
        if data.join("PG_VERSION").is_file() {
            return Ok(());
        }
        // A folder left without a cluster (a reset's, or an initdb that
        // failed) is emptied, not removed: initdb takes an empty folder.
        empty_folder(&data).map_err(|error| {
            StartFailed::State(LocalProblem::Io {
                path: data.clone(),
                what: "made anew",
                error,
            })
        })?;
        // In the command's own folder (private, in TMPDIR), not the project.
        let password_file = own.join(".initdb-password");
        let written = crate::disk::write_atomic(
            &password_file,
            state.superuser.0.as_str().as_bytes(),
            &crate::disk::Atomic {
                temporary: &own.join(".initdb-password.partial"),
                mode: Some(crate::disk::PRIVATE_FILE),
            },
        );
        if let Err(error) = written {
            fs::remove_file(&password_file).ok();
            return Err(StartFailed::Own(LocalProblem::Io {
                path: password_file,
                what: "written",
                error,
            }));
        }
        let mut pwfile = OsString::from("--pwfile=");
        pwfile.push(&password_file);
        let args: [&OsStr; 11] = [
            OsStr::new("-D"),
            data.as_os_str(),
            OsStr::new("-U"),
            OsStr::new(SUPERUSER),
            pwfile.as_os_str(),
            OsStr::new("--auth=scram-sha-256"),
            OsStr::new("-E"),
            OsStr::new("UTF8"),
            OsStr::new("--no-locale"),
            OsStr::new("--no-sync"),
            OsStr::new("--no-instructions"),
        ];
        let ran = tokio::time::timeout(
            INITDB_WAIT,
            child::run(
                programs.program("initdb"),
                &self.dir,
                own,
                &args,
                Kept::up_to(WORDS_BYTES),
                Kept::up_to(WORDS_BYTES),
            ),
        )
        .await;
        fs::remove_file(&password_file).ok();
        let failed = |failed: StartFailed| {
            fs::remove_dir_all(&data).ok();
            failed
        };
        let ran = ran
            .map_err(|_| failed(PgFailed::timed_out(STEP, WHAT, INITDB_WAIT).into()))?
            .map_err(|e| failed(ended(format!("initdb cannot be run ({e})")).into()))?;
        if !ran.status.success() {
            let words = ran.err.text();
            let first: Vec<&str> = words
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(4)
                .collect();
            return Err(failed(
                ended(format!("initdb failed: {}", first.join(" / "))).into(),
            ));
        }
        fs::write(
            data.join("pg_hba.conf"),
            format!("# Written by vibe: password logins from {HOST} only.\nhost all all {HOST}/32 scram-sha-256\n"),
        )
        .map_err(|e| failed(StartFailed::State(LocalProblem::HbaNotWritten(e))))
    }

    /// The address of `database` as the superuser.
    pub(super) fn superuser_address(
        &self,
        state: &State,
        port: u16,
        database: &str,
    ) -> DatabaseAddress {
        DatabaseAddress::new(HOST, port, SUPERUSER, state.superuser.copy(), database)
    }

    /// The first run's set-up, once the server is up: the platform's role
    /// (step `platform-role`: making the platform's role, as the
    /// superuser). The caller records it done (`state.ready`).
    pub(super) async fn set_up(&self, state: &State, port: u16) -> Result<(), PgFailed> {
        const STEP: &str = "platform-role";
        const WHAT: &str = "making the platform's role";
        let address = self.superuser_address(state, port, "postgres");
        let connection = Connection::open(&address.config(CONNECT_WAIT), CONNECT_WAIT)
            .await
            .map_err(|e| PgFailed::db(STEP, "connecting as its superuser", &e))?;
        let verifier = state.platform.verifier();
        let statement = sql!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = {name}) THEN
                 CREATE ROLE {role} LOGIN CREATEDB CREATEROLE NOSUPERUSER;
               END IF;
             END $$;
             ALTER ROLE {role} PASSWORD {verifier}",
            name = Literal::quote(PLATFORM_ROLE),
            role = Ident::quote(PLATFORM_ROLE),
            verifier = Literal::quote(&verifier)
        );
        tokio::time::timeout(
            CONNECT_WAIT,
            connection.client().batch_execute(statement.sql()),
        )
        .await
        .map_err(|_| PgFailed::timed_out(STEP, WHAT, CONNECT_WAIT))?
        .map_err(|e| PgFailed::postgres(STEP, WHAT, &e))?;
        drop(connection);
        Ok(())
    }

    /// Stops a server a run killed outright left running, once it has shown
    /// it is this project's: it takes this project's superuser and
    /// password on the port `postmaster.pid` names and says its data folder
    /// is this one. Nothing when there is no `postmaster.pid`.
    ///
    /// A positive leftover has three outcomes:
    /// - **Stale**: a dead or invalid process id, or (on Linux) a live
    ///   process working elsewhere. Nobody is signalled, the file is removed
    ///   and the run goes on. On other platforms invalid-text files are left
    ///   alone as before.
    /// - **Unauthenticated** (Linux): a live positive process working in this
    ///   project's data folder when the server cannot be authenticated. With
    ///   a readable state and a valid port the existing attempt has already
    ///   answered `Answer::NotOurs`; without readable state, a valid port or
    ///   UTF-8 later lines it was not tried and no connection is opened.
    ///   Nothing is signalled: the process, file, data and state are left as
    ///   they are, and `LocalProblem::RunningAndNotOurs` refuses the run. A
    ///   matching working folder says only where the process works, never
    ///   that it is a Postgres or that it may be signalled.
    /// - **Confirmed**: only a readable state and valid port, whose server
    ///   answers `Answer::Ours`, take the existing stop and signal path.
    ///
    /// A negative first line is a standalone single-user backend's process
    /// id ([Postgres's `pidfile.h`](https://github.com/postgres/postgres/blob/REL_18_STABLE/src/include/utils/pidfile.h)):
    /// its positive counterpart is checked without being signalled, and if
    /// it may still be running the file and data are left as they are and
    /// [`LocalProblem::SingleUserRunning`] is returned. That check needs no
    /// passwords. `state` is `None` when a reset could not read the local
    /// state: then a positive leftover can only be refused by the Linux
    /// working-folder check, not authenticated.
    pub(super) async fn stop_leftover(&self, state: Option<&State>) -> Result<(), LocalProblem> {
        let pid_file = self.data().join("postmaster.pid");
        let not_believed = || {
            fs::remove_file(&pid_file)
                .or_else(|e| {
                    if e.kind() == ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(e)
                    }
                })
                .map_err(|error| LocalProblem::Io {
                    path: pid_file.clone(),
                    what: "removed",
                    error,
                })
        };
        // Only a regular file, no link followed, at most its first 4 KiB,
        // and never a wait on a pipe or a device. Not there: nothing to do.
        // Anything else is not believed: it is removed, and the run goes on
        // as with no such file.
        let leftover = match super::read_plain_file(&pid_file, PID_BYTES) {
            Ok(Some(bytes)) => parse_leftover(&bytes),
            Ok(None) => return Ok(()),
            // A regular file that cannot be read, or a folder, is left
            // alone, as before; a link, a pipe or a device there is not
            // believed.
            Err(_) => {
                let left = fs::symlink_metadata(&pid_file)
                    .is_ok_and(|meta| meta.is_file() || meta.is_dir());
                return if left { Ok(()) } else { not_believed() };
            }
        };
        let (pid, port) = match leftover {
            Leftover::Leave => return Ok(()),
            Leftover::Stale => return not_believed(),
            Leftover::Standalone(pid) => {
                return match test_kill_process(pid) {
                    // Definitely gone: the stale file is not believed.
                    Err(rustix::io::Errno::SRCH) => not_believed(),
                    // Alive, or its state cannot be confirmed: leave the file
                    // and the data, and signal nothing.
                    _ => Err(LocalProblem::SingleUserRunning {
                        process: pid.as_raw_nonzero(),
                    }),
                };
            }
            Leftover::Positive { pid, port } => (pid, port),
        };
        let (state, port) = match (state, port) {
            (Some(state), Some(port)) => (state, port),
            _ => {
                // Unauthenticated: no readable state or no port from valid
                // UTF-8 lines, so no connection is opened. On Linux a live
                // process working in this data folder refuses without a
                // signal; one working elsewhere (or no live process) is
                // stale.
                #[cfg(target_os = "linux")]
                {
                    if test_kill_process(pid).is_ok() && self.works_in_data(pid) {
                        return Err(LocalProblem::RunningAndNotOurs);
                    }
                    return not_believed();
                }
                // On other platforms a positive file without a port is
                // `Stale` from the parser; without a readable state it is
                // left for the reset to replace, as before.
                #[cfg(not(target_os = "linux"))]
                {
                    return Ok(());
                }
            }
        };
        // Confirmed path only: a dead process is stale; a live one is
        // stopped only after it answers as this project's server.
        if test_kill_process(pid).is_err() {
            return not_believed();
        }
        match self.answers_as_ours(state, port).await {
            Answer::Ours => {}
            Answer::NotOurs => {
                // On Linux a process whose working folder is this data folder
                // is refused, never signalled, when it does not answer as
                // ours; one elsewhere is stale. The authentication attempt
                // has already answered `NotOurs`; a matching folder says only
                // where the process works.
                #[cfg(target_os = "linux")]
                if self.works_in_data(pid) {
                    return Err(LocalProblem::RunningAndNotOurs);
                }
                return not_believed();
            }
        }
        for signal in [Signal::INT, Signal::QUIT] {
            kill_process(pid, signal).ok();
            if gone(pid, STOP_WAIT).await {
                return Ok(());
            }
        }
        // Only an old server that leads its own group is signalled as a
        // group. A guarded server's group leader is its guard, so the id
        // from postmaster.pid is never used as a group there.
        if rustix::process::getpgid(Some(pid)).ok() == Some(pid) {
            kill_process_group(pid, Signal::KILL).ok();
        }
        kill_process(pid, Signal::KILL).ok();
        if gone(pid, STOP_WAIT).await {
            Ok(())
        } else {
            Err(LocalProblem::DoesNotStop {
                process: pid.as_raw_nonzero(),
            })
        }
    }

    /// On Linux, whether `pid`'s working folder is this project's Postgres
    /// data folder. A matching working folder says only where the process
    /// works: it never identifies the process as a Postgres, and is used only
    /// to refuse a leftover (`local-state`), never authority to signal a
    /// process.
    #[cfg(target_os = "linux")]
    fn works_in_data(&self, pid: Pid) -> bool {
        let cwd = fs::read_link(format!("/proc/{}/cwd", pid.as_raw_nonzero()))
            .ok()
            .and_then(|c| fs::canonicalize(c).ok());
        let data = fs::canonicalize(self.data()).ok();
        cwd.is_some() && cwd == data
    }

    /// Whether a server on `port` is this project's: it takes this
    /// project's superuser and password, and says its data folder is this
    /// one. One starting up or shutting down (`57P03`) is waited for up to
    /// [`READY_WAIT`]; a refused connection is tried again for
    /// [`REFUSED_WAIT`].
    async fn answers_as_ours(&self, state: &State, port: u16) -> Answer {
        let address = self.superuser_address(state, port, "postgres");
        let started = tokio::time::Instant::now();
        // Each kind of failure has its own wait, so the probe says when to
        // give up; the deadline is the longer of the two.
        let connection = crate::wait::until(
            started + READY_WAIT.max(REFUSED_WAIT),
            LOCK_POLL,
            async || match Connection::open(&address.config(CONNECT_WAIT), CONNECT_WAIT).await {
                Ok(connection) => Probe::Done(connection),
                Err(error) => {
                    let waited = started.elapsed();
                    let again = match error.code() {
                        Some(code) => *code == SqlState::CANNOT_CONNECT_NOW && waited < READY_WAIT,
                        // No SQLSTATE: nothing answered (refused, or no
                        // answer in time).
                        None => !error.is_timeout() && waited < REFUSED_WAIT,
                    };
                    if again { Probe::Again } else { Probe::GiveUp }
                }
            },
        )
        .await;
        let Some(connection) = connection else {
            return Answer::NotOurs;
        };
        let said = tokio::time::timeout(
            CONNECT_WAIT,
            connection.client().query_one("SHOW data_directory", &[]),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|row| row.try_get::<_, String>("data_directory").ok());
        drop(connection);
        let theirs = said.and_then(|s| fs::canonicalize(s).ok());
        let mine = fs::canonicalize(self.data()).ok();
        if theirs.is_some() && theirs == mine {
            Answer::Ours
        } else {
            Answer::NotOurs
        }
    }
}

/// Removes everything inside `folder`, which stays; nothing when it is not
/// there. No link is followed: a link inside is removed, not its target.
fn empty_folder(folder: &Path) -> std::io::Result<()> {
    // The folder itself is looked at, never followed: a link there is not a
    // folder to empty. Not there is nothing to empty.
    match fs::symlink_metadata(folder) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "it is not a folder of the project's own",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// What the bounded bytes of a `postmaster.pid` say about a leftover.
enum Leftover {
    /// Not text, or otherwise left alone as before: nothing to do.
    Leave,
    /// No process can own the file (zero, malformed, `i32::MIN`, or on
    /// platforms other than Linux a positive id without a port): not
    /// believed, so the file is removed.
    Stale,
    /// A standalone single-user backend, whose positive process id Postgres
    /// stores negated on the file's first line.
    Standalone(Pid),
    /// A positive process id. `port` is present only when the whole file is
    /// valid UTF-8 and names a valid port, the only shape that can attempt
    /// authentication with a readable state. On Linux a positive first-line
    /// id is kept even when later lines are not UTF-8 or lack a port, for
    /// refusing a process working in the data folder.
    Positive { pid: Pid, port: Option<u16> },
}

/// Parses the bounded bytes of `postmaster.pid`: the negative-sign case from
/// the first line alone (later lines may be missing or not UTF-8), and on
/// Linux a positive first-line id, else the whole file as UTF-8.
fn parse_leftover(bytes: &[u8]) -> Leftover {
    let first = bytes.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let Ok(first_line) = std::str::from_utf8(first) else {
        // Not text: left alone, as before this read was bounded.
        return Leftover::Leave;
    };
    let raw = first_line.trim().parse::<i32>().ok();
    if let Some(raw) = raw
        && raw < 0
    {
        // Never pass a negative id to `Pid::from_raw`: use its positive
        // counterpart. `i32::MIN` has none.
        let positive = raw.checked_abs().filter(|&pid| pid > 0);
        let Some(pid) = positive.and_then(Pid::from_raw) else {
            return Leftover::Stale;
        };
        return Leftover::Standalone(pid);
    }
    // Strictly positive before constructing a `Pid`.
    let pid = match raw {
        Some(raw) if raw > 0 => Pid::from_raw(raw),
        _ => None,
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        // On Linux a positive first-line id is still inspected for a working
        // folder in this data directory; other platforms leave an invalid-text
        // file alone, as before.
        #[cfg(target_os = "linux")]
        if let Some(pid) = pid {
            return Leftover::Positive { pid, port: None };
        }
        // Not text: left alone, as before this read was bounded.
        return Leftover::Leave;
    };
    let Some(pid) = pid else {
        return Leftover::Stale;
    };
    let port = text
        .lines()
        .nth(3)
        .and_then(|l| l.trim().parse::<u16>().ok());
    #[cfg(target_os = "linux")]
    {
        Leftover::Positive { pid, port }
    }
    #[cfg(not(target_os = "linux"))]
    {
        match port {
            Some(port) => Leftover::Positive {
                pid,
                port: Some(port),
            },
            None => Leftover::Stale,
        }
    }
}

/// Why a file or folder of `.vibe/local/`, or of the private Postgres, cannot
/// be used: the tool's own words, which do not say the fix (the command that
/// ends with it says that).
#[derive(Debug, thiserror::Error)]
pub(super) enum LocalProblem {
    /// `<path> cannot be <what> (<the system's reason>)`.
    #[error("{} cannot be {what} ({error})", path.display())]
    Io {
        path: PathBuf,
        what: &'static str,
        error: std::io::Error,
    },
    #[error("{} is not a folder", dir.display())]
    NotAFolder { dir: PathBuf },
    #[error("{} cannot be {what} (the platform's O_NOFOLLOW does not fit an int)", path.display())]
    NoNofollow { path: PathBuf, what: &'static str },
    #[error("{} cannot be locked ({error})", path.display())]
    CannotLock {
        path: PathBuf,
        error: rustix::io::Errno,
    },
    #[error("{} cannot be read: the local databases cannot be opened", path.display())]
    Broken { path: PathBuf },
    #[error(
        "{} cannot be read ({error}); if it is a link or not this project's own key file, remove it",
        path.display()
    )]
    KeyUnreadable {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error(
        "{} cannot be read (the platform's O_NOFOLLOW does not fit an int), so no link there is followed",
        path.display()
    )]
    KeyNoNofollow { path: PathBuf },
    #[error(
        "{} is not an installation's key: remove it, and the next run makes a new one (the local databases' Resources and own databases get new logins)",
        path.display()
    )]
    KeyNotText { path: PathBuf },
    #[error("{0}")]
    Key(crate::credentials::key::KeyProblem),
    #[cfg(target_os = "linux")]
    #[error(
        "a process is working in this project's Postgres data directory: wait for it to exit and try again"
    )]
    RunningAndNotOurs,
    #[error(
        "postmaster.pid names a single-user Postgres (process {process}) that may still be running: confirm whether it is still running and wait for it to exit; it was not signalled, and its file and data were left as they are"
    )]
    SingleUserRunning { process: std::num::NonZeroI32 },
    #[error(
        "this project's Postgres that a killed run left (process {process}) does not stop, even when killed: run the command again in a moment"
    )]
    DoesNotStop { process: std::num::NonZeroI32 },
    #[error("no port is free on {HOST} ({0})")]
    NoPort(std::io::Error),
    #[error("pg_hba.conf cannot be written ({0})")]
    HbaNotWritten(std::io::Error),
    #[error("{0}")]
    Control(super::control::WriteFailed),
    #[error("{} cannot be written as JSON ({error})", path.display())]
    NotWritten {
        path: PathBuf,
        error: serde_json::Error,
    },
}

impl LocalProblem {
    /// Whether this is one of the typed refusals whose process may still be
    /// using the local files: the usual advice to start the local databases
    /// and Storage over is left out for these.
    pub(super) fn process_may_still_use_local_state(&self) -> bool {
        match self {
            Self::SingleUserRunning { .. } => true,
            #[cfg(target_os = "linux")]
            Self::RunningAndNotOurs => true,
            _ => false,
        }
    }
}

/// Why the local state could not be had: `.vibe/local/` that cannot be used
/// (`local-state`), or no randomness for a password or a secret (`failed`:
/// removing `.vibe/local/` would not help).
#[derive(Debug, thiserror::Error)]
pub(super) enum StateFailed {
    #[error("the local state cannot be used: {0}")]
    State(LocalProblem),
    #[error("no randomness for a secret: {0}")]
    NoRandomness(NoRandomness),
}

impl StateFailed {
    pub(super) fn ending(&self, command: &str) -> super::super::Ending {
        match self {
            Self::State(why) => super::local_problem_failed(why, command),
            Self::NoRandomness(why) => super::super::Ending::new(
                Exit::Failed,
                "failed",
                format!(
                    "{command} could not make a secret: {why}. The operating system gave no randomness, which is not a fault of .vibe/local/; run {command} again"
                ),
            ),
        }
    }
}

/// Why the private Postgres could not be made or started: Postgres's own
/// failure (`postgres-failed`); `.vibe/local/` that cannot be written
/// (`local-state`); or something of the program's own that is not
/// Postgres's, the command's own folder or a free port (`failed`).
#[derive(Debug, thiserror::Error)]
pub(super) enum StartFailed {
    #[error(transparent)]
    Pg(#[from] PgFailed),
    #[error("the local state cannot be used: {0}")]
    State(LocalProblem),
    #[error("the private Postgres could not be started: {0}")]
    Own(LocalProblem),
}

impl StartFailed {
    pub(super) fn ending(&self, command: &str) -> super::super::Ending {
        match self {
            Self::Pg(failed) => failed.ending(command),
            Self::State(why) => super::local_problem_failed(why, command),
            Self::Own(why) => super::super::Ending::new(
                Exit::Failed,
                "failed",
                format!(
                    "{command} could not start the private Postgres: {why}. Run {command} again"
                ),
            ),
        }
    }
}

/// Why a server started was not ready.
enum Ready {
    Ended(std::process::ExitStatus),
    /// The postmaster's ownership could not be confirmed before it was
    /// ready (for example `wait`/`try_wait` returned `ECHILD`).
    Lost,
    /// Not within [`READY_WAIT`].
    TimedOut,
}

/// What a server named by a `postmaster.pid` showed itself to be.
enum Answer {
    Ours,
    NotOurs,
}

/// Whether the process `pid` is gone within `limit`.
async fn gone(pid: Pid, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    crate::wait::until(deadline, POLL, async || {
        if test_kill_process(pid).is_err() {
            Probe::Done(())
        } else {
            Probe::Again
        }
    })
    .await
    .is_some()
}

/// The private Postgres, running. Stop it with [`Server::stop`]; dropped
/// running, it is killed.
pub(super) struct Server {
    child: tokio::process::Child,
    /// The postmaster's own process id, while it is not known reaped.
    pid: Option<Pid>,
    /// The guard leader when an MCP session owns this command.
    guard: Option<child::Guard>,
    /// The process group to kill: the guard's, or the postmaster's own.
    group: Option<Pid>,
    pub port: Port,
}

impl Server {
    /// Starts the server on the data folder of `local`, on a free port.
    /// Its step is `start`: starting it until it says it is ready; it
    /// fails `timed-out` past [`READY_WAIT`], else `ended`.
    pub(super) async fn start(local: &Local, programs: &Programs) -> Result<Self, StartFailed> {
        const STEP: &str = "start";
        const WHAT: &str = "starting";
        let ended = |said: String| PgFailed::new(STEP, WHAT, Cause::Ended).said(said);
        let log_path = local.dir.join("postgres.log");
        let nofollow = super::nofollow().ok_or_else(|| {
            StartFailed::State(LocalProblem::NoNofollow {
                path: log_path.clone(),
                what: "written",
            })
        })?;
        let mut last = ended(String::new());
        for _ in 0..PORT_ATTEMPTS {
            let port = Port::choose()
                .map_err(LocalProblem::NoPort)
                .map_err(StartFailed::Own)?;
            // In append mode (`O_APPEND`), which Postgres inherits: each of
            // its writes goes to the end of the file as it is at that
            // moment, so emptying the file while it runs ([`trim_log`])
            // makes its next line the first, not one after a hole of the
            // size the file had. Checked by hand: with `vibe dev` running,
            // the file emptied by truncate(1), the next line Postgres wrote
            // was the file's first (76 bytes, no NUL byte). Emptied here,
            // so that a run starts it anew.
            let log = crate::disk::private_file(OpenOptions::new().append(true))
                .create(true)
                // A link at `postgres.log` is not followed, nor its target
                // made or shortened.
                .custom_flags(nofollow)
                .open(&log_path)
                .and_then(|file| file.set_len(0).map(|()| file))
                .map_err(|error| {
                    StartFailed::State(LocalProblem::Io {
                        path: log_path.clone(),
                        what: "written",
                        error,
                    })
                })?;
            let log_too = log.try_clone().map_err(|error| {
                StartFailed::State(LocalProblem::Io {
                    path: log_path.clone(),
                    what: "written",
                    error,
                })
            })?;
            let guard = child::guard_for_command()
                .await
                .map_err(|e| ended(format!("postgres cannot be started ({e})")))?;
            let process_group = match &guard {
                Some(guard) => guard.group_raw(),
                None => 0,
            };
            let mut command = tokio::process::Command::new(programs.program("postgres"));
            command
                .arg("-D")
                .arg(local.data())
                .arg("-p")
                .arg(port.number().to_string())
                .args([
                    "-c",
                    "listen_addresses=127.0.0.1",
                    "-c",
                    "unix_socket_directories=",
                    "-c",
                    "max_connections=60",
                    "-c",
                    "shared_buffers=32MB",
                    // Everything in it can be made again (blackbox/CONTRACT.md,
                    // "The local databases do not wait on the disk"): nothing
                    // waits on the disk, and the local databases are not kept
                    // through a crash of the machine or a loss of power. A
                    // commit is still with the operating system before it is
                    // answered (synchronous_commit stays on), so a kill of vibe
                    // or of Postgres loses nothing answered.
                    "-c",
                    "fsync=off",
                    "-c",
                    "full_page_writes=off",
                ])
                .current_dir(local.data())
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(log_too)
                .process_group(process_group)
                // `Server` stops the group and kills the postmaster while
                // `pid` still proves the child is ours; never let a dropped
                // handle signal a possibly reused bare pid.
                .kill_on_drop(false);
            let child = match command.spawn() {
                Ok(child) => child,
                Err(e) => {
                    if let Some(guard) = guard {
                        guard.abort().await;
                    }
                    return Err(ended(format!("postgres cannot be started ({e})")).into());
                }
            };
            let pid = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw);
            let group = match &guard {
                Some(guard) => Some(guard.group()),
                None => pid,
            };
            let mut server = Self {
                child,
                pid,
                guard,
                group,
                port,
            };
            match server.ready(local).await {
                Ok(()) => return Ok(server),
                Err(cause) => {
                    server.stop().await;
                    let log = super::read_plain_file(&log_path, LOG_BYTES)
                        .ok()
                        .flatten()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                    let in_use = log.contains("could not bind") || log.contains("in use");
                    let first: Vec<&str> = log
                        .lines()
                        .filter(|l| l.contains("FATAL") || l.contains("ERROR"))
                        .take(3)
                        .collect();
                    let said = match &cause {
                        Ready::Ended(status) => {
                            format!("postgres ended ({status}) before it was ready")
                        }
                        Ready::Lost => {
                            "postgres process ownership was lost before it was ready".to_owned()
                        }
                        Ready::TimedOut => "postgres did not say it was ready".to_owned(),
                    };
                    let said = if first.is_empty() {
                        said
                    } else {
                        format!("{said}: {}", first.join(" / "))
                    };
                    last = match cause {
                        Ready::Ended(_) | Ready::Lost => ended(said),
                        Ready::TimedOut => PgFailed::timed_out(STEP, WHAT, READY_WAIT).said(said),
                    };
                    if !in_use {
                        break;
                    }
                }
            }
        }
        Err(last.into())
    }

    /// Waits until `postmaster.pid` says the server is ready.
    async fn ready(&mut self, local: &Local) -> Result<(), Ready> {
        let pid_file = local.data().join("postmaster.pid");
        let deadline = tokio::time::Instant::now() + READY_WAIT;
        let child = &mut self.child;
        let pid = &mut self.pid;
        let group = &mut self.group;
        let guarded = self.guard.is_some();
        let answer = crate::wait::until(deadline, POLL, async || {
            // The same rule as the leftover's read: a regular file only, no
            // link followed, never a wait on a pipe, its first 4 KiB.
            let ready = super::read_plain_file(&pid_file, PID_BYTES)
                .ok()
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| text.lines().nth(7).map(|l| l.trim() == "ready"))
                .unwrap_or(false);
            if ready {
                return Probe::Done(Ok(()));
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    // `try_wait` reaped it: its id is no longer ours to
                    // signal. Only a guarded server still has a valid group
                    // id, the unreaped guard's.
                    *pid = None;
                    if !guarded {
                        *group = None;
                    }
                    return Probe::Done(Err(Ready::Ended(status)));
                }
                Ok(None) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {
                    // Retry the check: do not clear ownership or treat it as
                    // exited.
                }
                Err(_) => {
                    // `ECHILD` or another failed check: ownership of the
                    // bare postmaster pid is no longer proven. Clear it (and
                    // an unguarded group id) before failing, keeping only a
                    // guarded server's still-owned guard group.
                    *pid = None;
                    if !guarded {
                        *group = None;
                    }
                    return Probe::Done(Err(Ready::Lost));
                }
            }
            Probe::Again
        })
        .await;
        answer.unwrap_or(Err(Ready::TimedOut))
    }

    fn kill_group(&self) {
        if let Some(group) = self.group {
            kill_process_group(group, Signal::KILL).ok();
        }
    }

    async fn finish(&mut self) {
        self.pid = None;
        self.group = None;
        if let Some(mut guard) = self.guard.take() {
            guard.close_lifeline();
            guard.reap().await;
        }
    }

    /// Stops the server (see the module's text) and waits for it.
    pub(super) async fn stop(mut self) {
        let mut ownership_lost = false;
        if let Some(pid) = self.pid {
            for signal in [Signal::INT, Signal::QUIT] {
                kill_process(pid, signal).ok();
                match child::wait_bounded(&mut self.child, STOP_WAIT).await {
                    BoundedWait::Reaped => {
                        // The postmaster is reaped now. Only a guard is
                        // still unreaped and holds a group id we may
                        // signal; an unguarded server's group id was the
                        // postmaster's own pid and is not ours to signal
                        // any more.
                        if self.guard.is_some() {
                            self.kill_group();
                        }
                        self.finish().await;
                        return;
                    }
                    BoundedWait::StillRunning => {}
                    BoundedWait::Lost => {
                        ownership_lost = true;
                        break;
                    }
                }
            }
        }
        if ownership_lost {
            // `child.wait()` failed: the bare postmaster pid is not proven
            // to be ours, so never signal it or its old group. A guarded
            // group is still owned through its unreaped guard handle.
            self.pid = None;
            if self.guard.is_none() {
                self.group = None;
            }
            self.kill_group();
            self.finish().await;
            return;
        }
        // Either the postmaster is not reaped (its id and unguarded group
        // are still ours) or `ready` reaped/lost it and cleared them when
        // there was no guard. A guarded group's id stays ours while its
        // guard is unreaped.
        self.kill_group();
        if self.pid.take().is_some() {
            // Only kill through the child handle while `pid` still proves
            // the postmaster is our unreaped child.
            self.child.start_kill().ok();
        }
        let _waited = child::wait_bounded(&mut self.child, STOP_WAIT).await;
        self.finish().await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Not stopped: the whole group is killed now, and the postmaster
        // itself only while its pid is still our unreaped child.
        self.kill_group();
        if self.pid.take().is_some() {
            self.child.start_kill().ok();
        }
        if let Some(guard) = &mut self.guard {
            guard.close_lifeline();
        }
    }
}

/// Empties `postgres.log` of `local` once it is larger than
/// [`crate::log::MAX_FILE_BYTES`], while the server writes it (see
/// [`Server::start`] for why that is safe). It reads the file system: the
/// caller runs it off the async workers.
pub(super) fn trim_log(local: &Local) {
    let path = local.dir.join("postgres.log");
    let large = fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.is_file() && meta.len() > crate::log::MAX_FILE_BYTES);
    let Some(nofollow) = super::nofollow() else {
        return;
    };
    if large
        && let Ok(file) = OpenOptions::new()
            .write(true)
            // A link is not followed (a look above would have found it not a
            // file; this also closes the gap).
            .custom_flags(nofollow)
            .open(&path)
    {
        file.set_len(0).ok();
    }
}

/// (Written and read by the tool alone, so read strictly; every file v0.1.4
/// wrote reads, `old_bytes_of_v0_1_4_read`.)
///
/// `.vibe/local/state.json`: the two passwords of the local Postgres and
/// whether it is ready. The passwords are in it as the file's own bytes and
/// in no other form (this type has no `Debug`).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    #[serde(serialize_with = "crate::hidden::store")]
    platform: HiddenText,
    #[serde(default)]
    ready: bool,
    #[serde(serialize_with = "crate::hidden::store")]
    superuser: HiddenText,
}

#[cfg(test)]
mod state_file_bytes {
    use super::StateFile;

    /// The bytes `state.json` had when its passwords were plain `String`s
    /// read, and are written as the same bytes.
    #[test]
    fn old_bytes_of_state_json_read_and_are_written_again() {
        let old = r#"{"platform":"p1","ready":true,"superuser":"s1"}"#;
        let file: StateFile = crate::open::read(old.as_bytes()).expect("read");
        assert_eq!(file.platform.as_str(), "p1");
        assert_eq!(file.superuser.as_str(), "s1");
        assert!(file.ready);
        assert_eq!(serde_json::to_string(&file).unwrap(), old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentences the readers of the local state returned as `String`s
    /// (HEAD).
    #[test]
    fn local_problems_are_the_sentences_they_were() {
        let path = || PathBuf::from("/p/.vibe/local/state.json");
        let io = || std::io::Error::other("why");
        let cases = [
            (
                LocalProblem::Io {
                    path: path(),
                    what: "made",
                    error: io(),
                },
                "/p/.vibe/local/state.json cannot be made (why)",
            ),
            (
                LocalProblem::Io {
                    path: path(),
                    what: "emptied",
                    error: io(),
                },
                "/p/.vibe/local/state.json cannot be emptied (why)",
            ),
            (
                LocalProblem::Io {
                    path: path(),
                    what: "made anew",
                    error: io(),
                },
                "/p/.vibe/local/state.json cannot be made anew (why)",
            ),
            (
                LocalProblem::NotAFolder { dir: path() },
                "/p/.vibe/local/state.json is not a folder",
            ),
            (
                LocalProblem::NoNofollow {
                    path: path(),
                    what: "opened",
                },
                "/p/.vibe/local/state.json cannot be opened (the platform's O_NOFOLLOW does not fit an int)",
            ),
            (
                LocalProblem::NoNofollow {
                    path: path(),
                    what: "written",
                },
                "/p/.vibe/local/state.json cannot be written (the platform's O_NOFOLLOW does not fit an int)",
            ),
            (
                LocalProblem::CannotLock {
                    path: path(),
                    error: rustix::io::Errno::NOENT,
                },
                "/p/.vibe/local/state.json cannot be locked (No such file or directory (os error 2))",
            ),
            (
                LocalProblem::Broken { path: path() },
                "/p/.vibe/local/state.json cannot be read: the local databases cannot be opened",
            ),
            (
                LocalProblem::KeyUnreadable {
                    path: path(),
                    error: io(),
                },
                "/p/.vibe/local/state.json cannot be read (why); if it is a link or not this project's own key file, remove it",
            ),
            (
                LocalProblem::KeyNoNofollow { path: path() },
                "/p/.vibe/local/state.json cannot be read (the platform's O_NOFOLLOW does not fit an int), so no link there is followed",
            ),
            (
                LocalProblem::KeyNotText { path: path() },
                "/p/.vibe/local/state.json is not an installation's key: remove it, and the next run makes a new one (the local databases' Resources and own databases get new logins)",
            ),
            #[cfg(target_os = "linux")]
            (
                LocalProblem::RunningAndNotOurs,
                "a process is working in this project's Postgres data directory: wait for it to exit and try again",
            ),
            (
                LocalProblem::SingleUserRunning {
                    process: std::num::NonZeroI32::new(4242).expect("non-zero"),
                },
                "postmaster.pid names a single-user Postgres (process 4242) that may still be running: confirm whether it is still running and wait for it to exit; it was not signalled, and its file and data were left as they are",
            ),
            (
                LocalProblem::NoPort(io()),
                "no port is free on 127.0.0.1 (why)",
            ),
            (
                LocalProblem::HbaNotWritten(io()),
                "pg_hba.conf cannot be written (why)",
            ),
        ];
        for (problem, expected) in cases {
            assert_eq!(problem.to_string(), expected);
        }
        assert_eq!(
            StateFailed::State(LocalProblem::Broken { path: path() }).to_string(),
            "the local state cannot be used: /p/.vibe/local/state.json cannot be read: the local databases cannot be opened"
        );
        assert_eq!(
            StateFailed::NoRandomness(NoRandomness::InstallationKey).to_string(),
            "no randomness for a secret: the operating system gave no randomness for the installation's key"
        );
    }

    /// A confirmed server that has not stopped may still use its files, so
    /// its final `local-state` Ending keeps the usual removal advice out.
    #[test]
    fn a_confirmed_server_that_does_not_stop_omits_local_removal_advice() {
        let problem = LocalProblem::DoesNotStop {
            process: std::num::NonZeroI32::new(4242).expect("non-zero"),
        };
        let (code, done) = super::super::local_problem_failed(&problem, "vibe request").printed();
        assert_eq!(code, 1, "expected exit code 1");
        assert!(
            done.text.contains("does not stop, even when killed")
                && done.text.contains("run the command again in a moment"),
            "expected the does-not-stop guidance, got {:?}",
            done.text
        );
        assert!(
            !done.text.to_lowercase().contains("remov"),
            "expected the message to omit advice about removing .vibe/local/, got {:?}",
            done.text
        );
    }

    /// The texts the hand-written `Display` gave (HEAD).
    #[test]
    fn unchecked_prints_what_it_printed() {
        assert_eq!(
            Unchecked::Version("17.2".to_owned()).to_string(),
            "holds Postgres 17.2, and the local run needs Postgres 18"
        );
        assert_eq!(
            Unchecked::Other("has no initdb".to_owned()).to_string(),
            "has no initdb"
        );
    }
}

#[cfg(test)]
mod old_bytes {
    use super::StateFile;

    /// The exact bytes v0.1.4's writer made (`json!(..).to_string()`).
    #[test]
    fn old_bytes_of_v0_1_4_read() {
        let file: StateFile =
            crate::open::read(br#"{"platform":"p","ready":true,"superuser":"s"}"#).expect("read");
        assert_eq!((file.platform.as_str(), file.ready), ("p", true));
        assert_eq!(file.superuser.as_str(), "s");
        assert!(crate::open::read::<StateFile>(br#"["p","s"]"#).is_err());
    }
}
