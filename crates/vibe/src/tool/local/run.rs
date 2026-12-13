//! What every local command does, one implementation for all of them
//! (`vibe request` alone or answered by `vibe dev`, `vibe dev`, `vibe local
//! reset`): the private Postgres started ([`programs`], [`lock_project`],
//! [`start_server`]); the installation's parts on it ([`Live`]); **the
//! project brought up** ([`bring_up`]: the stand-ins, the Grants of
//! `vibe.dev.json`, the build, the local Version and its migrations, the test
//! rows); and **one request served as a test User**, with what it recorded
//! collected ([`serve_and_collect`]).
//!
//! **The same code as an installation.** The request goes through the
//! installation's own [`Ingress`], signed in by [`LocalSignIn`] as the test
//! User put in its extensions; its operations are decided and run by the
//! installation's Operation gateway, recorded in the installation's
//! Operation log and Change history, in the private Postgres.
//!
//! **Collecting.** Once the response is there the request's context has
//! ended (the engine answers after it dropped it). Then, each for at most
//! [`DRAIN_WAIT`]: the operations still under way ([`PlatformGateway::drain`],
//! which takes every one under way: the caller makes sure no other
//! request's run meanwhile, `vibe dev` by its lock); the log entry, written
//! by Logs' writer ([`Logs::settled`]); the changes, shipped to the Change
//! history ([`OwnDatabases::ship_and_wait`]).

use crate::answer::RefusalReason;
use crate::registry::ApplicationName;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;

use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::header::{HOST, HeaderName, HeaderValue};
use hyper::{Method, Request};
use serde::Serialize;

use super::super::Format;
use super::super::check::{self, Found, Packages, StaticManifest};
use super::super::deploy;
use super::super::project_tools::{Cx, Who, node_is_there, tool_failed};
use super::super::static_folder;
use super::super::test_users::{self, BUILDER, TestUser, TestUsersFile};
use super::super::wire::Notice;
use super::super::{Ending, Exit};
use super::Start;
use super::postgres::{
    self, CONNECT_WAIT, HOST as LOOPBACK, Local, PLATFORM_DATABASE, PLATFORM_ROLE, Programs, Server,
};
use super::rows::LoadedFile;
use super::standins::{self, Origin, Placed, Standin};
use super::{
    DOMAIN, DRAIN_WAIT, KEPT_VERSIONS, NO_COMMIT, PLATFORM_WAIT, PgFailed, Progress, Stage,
    control, database_failed, local_state_failed, open_failed, rows,
};
use crate::api::wire::{Extras, MigrationFailed, MigrationRefused};
use crate::api::{Api, Signing, read_version};
use crate::app_logs::{self, Query, Writer};
use crate::executor;
use crate::gateway::PlatformGateway;
use crate::ingress::{GivenToCode, Ingress, REQUEST_ID_HEADER, StaticServed};
use crate::open::Open;
use crate::oplog::{LoggedEntry, OperationLog};
use crate::origin::Public;
use crate::own_db::{OwnDatabases, Recorded};
use crate::platform::{Limits, Platform};
use crate::platform_db::{Connection, DatabaseAddress, DbError, PlatformDatabase, PoolLimits};
use crate::registry::{NewVersion, Registry, Sent};
use crate::resource_name::ResourceName;
use crate::resources::ResourceKind;
use crate::resources::{self, Login, NewReach, NewResource, Resources};
use crate::runner;
use crate::sign_in::{ChosenTestUser, LocalSignIn};
use crate::static_serve::LocalFolder;
use crate::storage::{self, Storage};
use crate::tool_credentials::{DEFAULT_LIFETIME, ToolCredentials, Unchecked};
use crate::user::{ProviderGroup, User};

/// Where a local command works, and how it names itself.
pub(super) struct Base<'a> {
    pub project: &'a Path,
    /// The command's own folder in `TMPDIR`.
    pub own: &'a Path,
    pub who: &'a Who,
    pub json: bool,
}

impl Base<'_> {
    /// What the command prints.
    pub(super) fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else {
            Format::Words
        }
    }
}

/// A line of the command's words on standard error, unless it prints JSON.
pub(super) fn tell(format: Format, line: &str) {
    if format == Format::Words {
        let mut err = std::io::stderr().lock();
        writeln!(err, "{line}").and_then(|()| err.flush()).ok();
    }
}

/// What a local command holds outside the future that does its work, to let
/// go of after it however it ended: the private Postgres (stopped and
/// waited for), then the project's lock. Each lock here is held only to
/// put in or take out, never across an await.
#[derive(Default)]
pub(super) struct Held {
    server: Mutex<Option<Server>>,
    lock: Mutex<Option<postgres::Lock>>,
}

impl Held {
    fn keep_server(&self, server: Server) {
        *self.server.lock() = Some(server);
    }

    pub(super) fn keep_lock(&self, lock: postgres::Lock) {
        *self.lock.lock() = Some(lock);
    }

    /// Stops the private Postgres, if it runs, and waits for it. Every
    /// connection to it was dropped before (see the module's text of
    /// `local`).
    pub(super) async fn stop_server(&self) {
        let server = self.server.lock().take();
        if let Some(server) = server {
            server.stop().await;
        }
    }

    /// Stops the private Postgres, then lets go of the lock.
    pub(super) async fn release(&self) {
        self.stop_server().await;
        drop(self.lock.lock().take());
    }
}

/// The programs of the private Postgres, found or downloaded.
pub(super) async fn programs(base: &Base<'_>, progress: &Progress) -> Result<Programs, Ending> {
    progress.set(Stage::Programs);
    let format = base.format();
    postgres::programs(base.own, base.who.command, |line| tell(format, line)).await
}

/// `node` and the project's packages, as every run needs them.
pub(super) async fn tools(base: &Base<'_>, progress: &Progress) -> Result<Packages, Ending> {
    let cx = Cx::new(base.project, base.own, base.who);
    progress.set(Stage::Node);
    node_is_there(&cx, base.who).await?;
    progress.set(Stage::Packages);
    packages(base.project, base.who).await
}

/// Makes `.vibe/local/`, takes the project's lock (waiting for another local
/// command of the project, as long as the caller lets it), and starts
/// `vibe.log` anew. A file that finds a `vibe dev` is a killed one's now, and
/// is removed. `Some` instead of the lock: while it waited, a `vibe dev` of
/// the project began to listen (one other than `tried`), and the command
/// is to be handed to it.
pub(super) async fn lock_project(
    base: &Base<'_>,
    local: &Local,
    progress: &Progress,
    held: &Held,
    tried: Option<&control::Found>,
) -> Result<Option<control::Found>, Ending> {
    let name = base.who.command;
    // Checked again just before anything is made: a link planted while the
    // command started is not followed. (The window that is left: a link
    // swapped in between this look and the creation.)
    super::check_local_state(base.project, name)?;
    local.make().map_err(|why| local_state_failed(&why, name))?;
    progress.set(Stage::Waiting);
    let format = base.format();
    let taken = local
        .lock(
            || {
                tell(
                    format,
                    "Another local command of this project (vibe request, vibe dev or vibe local) is running: waiting for it to end.",
                );
            },
            || control::found_while_waiting(local, tried),
        )
        .await
        .map_err(|why| local_state_failed(&why, name))?;
    let lock = match taken {
        postgres::Taken::Lock(lock) => lock,
        postgres::Taken::Other(found) => return Ok(Some(found)),
    };
    held.keep_lock(lock);
    control::remove_left(local);
    // The parts' own records go to .vibe/local/vibe.log, not the terminal;
    // started anew by every run, so that it does not grow from run to run
    // (and bounded while one runs: see crate::log).
    let nofollow = super::nofollow().ok_or_else(|| super::no_flags(name))?;
    if let Ok(file) = crate::disk::private_file(OpenOptions::new().create(true).write(true))
        .truncate(true)
        // A link planted at `vibe.log` is not followed, even now.
        .custom_flags(nofollow)
        .open(local.dir.join("vibe.log"))
    {
        crate::log::to_file(file);
    }
    Ok(None)
}

/// The private Postgres, running: where it is and its passwords.
pub(super) struct Pg {
    pub local: Local,
    pub state: postgres::State,
    pub port: u16,
}

impl Pg {
    /// The platform's address in it.
    pub(super) fn platform_address(&self) -> DatabaseAddress {
        DatabaseAddress::new(
            LOOPBACK,
            self.port,
            PLATFORM_ROLE,
            self.state.platform.copy(),
            PLATFORM_DATABASE,
        )
    }

    /// The address of `database` as its superuser.
    pub(super) fn superuser(&self, database: &str) -> DatabaseAddress {
        self.local
            .superuser_address(&self.state, self.port, database)
    }
}

/// Starts the private Postgres of the project (whose lock the caller
/// holds): a server a killed run left is stopped, the data folder made
/// (emptied and made anew, with new passwords, when [`Start::Fresh`]: a reset), the server started
/// (into `held`), the first run's set-up done.
pub(super) async fn start_server(
    base: &Base<'_>,
    programs: &Programs,
    progress: &Progress,
    held: &Held,
    start: Start,
) -> Result<Pg, Ending> {
    let name = base.who.command;
    // Checked again before the private Postgres is started or reset: a link
    // planted while the command ran is not followed, and a reset (also one
    // a running `vibe dev` does) empties nothing through one
    // (blackbox/CONTRACT.md, "Storage: The local loop").
    super::check_local_state(base.project, name)?;
    progress.set(Stage::Starting);
    let local = Local::of(base.project);
    if start == Start::Fresh {
        // A server a killed run left is stopped first, when the state that
        // shows it is ours can be read; then the data goes.
        if let Ok(state) = local.state() {
            local
                .stop_leftover(&state)
                .await
                .map_err(|why| local_state_failed(&why, name))?;
        }
        local
            .empty_data()
            .map_err(|why| local_state_failed(&why, name))?;
        local.renew_state().map_err(|failed| failed.ending(name))?;
    }
    let mut state = local.state().map_err(|failed| failed.ending(name))?;
    local
        .stop_leftover(&state)
        .await
        .map_err(|why| local_state_failed(&why, name))?;
    local
        .initdb(programs, &state, base.own)
        .await
        .map_err(|failed| failed.ending(name))?;
    let server = Server::start(&local, programs)
        .await
        .map_err(|failed| failed.ending(name))?;
    let port = server.port;
    held.keep_server(server);
    if !state.ready {
        local
            .set_up(&state, port)
            .await
            .map_err(|failed| failed.ending(name))?;
        state.ready = true;
        local
            .write_state(&state)
            .map_err(|why| local_state_failed(&why, name))?;
    }
    Ok(Pg { local, state, port })
}

/// A pool of the platform database for a local run: a few connections.
fn pool_limits(size: usize) -> PoolLimits {
    PoolLimits {
        size,
        ..PoolLimits::default()
    }
}

/// The installation's parts on the private Postgres, with the Ingress the
/// requests go through.
pub(super) struct Live {
    pub database: Arc<PlatformDatabase>,
    pub own: Arc<OwnDatabases>,
    pub registry: Arc<Registry>,
    pub resources: Arc<Resources>,
    /// Owned here: dropping it ends Logs' writing task.
    writer: Writer,
    pub log: Arc<OperationLog>,
    pub gateway: Arc<PlatformGateway>,
    pub ingress: Ingress,
    /// The file threads: ended by [`Live::close`].
    storage: Arc<Storage>,
    /// The limits requests run under: the file's, taken again by each
    /// bring-up (a rebuild of `vibe dev` included).
    limits: Arc<crate::limits::Installation>,
}

/// The local Storage's root, from the project's path (passed as a path), the
/// one its Storage Resources are beneath. Its failure is a `local-state`
/// that says what is true (the project's path must be UTF-8), not a reading
/// of the project's files that ended abnormally.
fn local_storage_root(project: &Path, command: &str) -> Result<crate::storage::Root, Ending> {
    let path = project.join(".vibe").join("local").join("storage");
    crate::storage::Root::from_path(&path).map_err(|why| {
        Ending::new(
            Exit::Failed,
            "local-state",
            format!(
                "The project's local Storage (.vibe/local/storage/) cannot be used: {why}. The local Storage is a folder of the project's own; run {command} from a project whose path is valid UTF-8, or give one with --project"
            ),
        )
    })
}

/// How many requests the parts are made for.
pub(super) struct Size {
    /// Connections of the platform database's pool.
    pub pool: usize,
    pub runner: runner::Limits,
}

impl Live {
    pub(super) async fn open(
        pg: &Pg,
        project: &Path,
        size: Size,
        who: &Who,
    ) -> Result<Self, Ending> {
        // The local Storage's root, only when the project has a pulled
        // Storage Resource: a project without one runs exactly as before
        // Storage, its path included. The path is passed as a path: a
        // project's path is not turned into a string that could alter it.
        let root = if standins::has_storage_pull(project) {
            Some(local_storage_root(project, who.command)?)
        } else {
            None
        };
        // The project's own list of hosts and ranges (blackbox/CONTRACT.md,
        // "Outbound calls: The local run"): `outbound` of the file, which
        // the command read and checked already; a file that is not there
        // has none.
        // And its limits (blackbox/CONTRACT.md, "Limits per request: The
        // local run"): `limits` of the file, the defaults without.
        let (hosts, private, set) = {
            let path = project.to_path_buf();
            let command = who.command;
            match off_thread(move || test_users::read(&path, command)).await {
                Some(Ok(Some(file))) => (file.outbound_hosts, file.outbound_private, file.limits),
                _ => (Vec::new(), Vec::new(), crate::limits::LimitSet::DEFAULTS),
            }
        };
        let private_ranges =
            crate::outbound::PrivateRanges::parse(&private).map_err(|problem| {
                Ending::new(
                    Exit::Failed,
                    "test-users-file",
                    format!(
                        "{} has `outbound.private` that is not a list of ranges ({problem})",
                        test_users::FILE
                    ),
                )
            })?;
        // The local run's own installation key: `.vibe/local/secret-key`,
        // made at the first run, never read from the environment
        // (blackbox/CONTRACT.md, "Resources and Grants in full: At start").
        let key = pg
            .local
            .secret_key()
            .map_err(|failed| failed.ending(who.command))?;
        let vault = Arc::new(crate::credentials::Vault::new(&key).map_err(|problem| {
            Ending::new(
                Exit::Failed,
                "failed",
                format!("{} could not make its keys: {problem}", who.command),
            )
        })?);
        let Platform {
            database,
            own,
            registry,
            resources,
            logs,
            writer,
            log,
            gateway,
            runner,
            // The local run counts nothing: its writer ends here.
            usage: _,
            usage_writer: _,
            storage,
            outbound,
            secrets,
            administrators,
            // The local run has no other process that changes the list:
            // nothing to follow, and the task ends here.
            administrators_follower: _,
            limits,
        } = Platform::open(
            &pg.platform_address(),
            Limits {
                pool: pool_limits(size.pool),
                executor: executor::Limits {
                    size: 2,
                    ..executor::Limits::default()
                },
                runner: size.runner,
                start: PLATFORM_WAIT,
            },
            root,
            private_ranges,
            crate::outbound::Itself {
                domain: Arc::from(DOMAIN),
                list: crate::outbound::ListOf::LocalRun,
            },
            Some(vault),
        )
        .await
        .map_err(|error| open_failed(error, who.command))?;
        // The local run's limits are the file's, held in memory only: the
        // local platform database's table is not written.
        limits.hold_for_local_run(set);
        // The list a local call is decided with: the project's hosts, put
        // into the local platform database as an administrator's would be.
        // Whatever an earlier run of the project left there and the file no
        // longer names goes: the file is the list.
        let wanted: std::collections::BTreeSet<String> = hosts
            .iter()
            .filter_map(|host| crate::outbound::Entry::parse(host).ok())
            .map(|entry| entry.text().to_owned())
            .collect();
        for kept in outbound.entries() {
            if !wanted.contains(kept.host())
                && let Ok(entry) = crate::outbound::Entry::parse(kept.host())
                && outbound.remove(&entry).await.is_err()
            {
                return Err(Ending::new(
                    Exit::Failed,
                    "local-state",
                    format!(
                        "{} could not take {} out of the local list of outbound hosts: run {} again",
                        test_users::FILE,
                        kept.host(),
                        who.command
                    ),
                ));
            }
        }
        for host in &hosts {
            if let Ok(entry) = crate::outbound::Entry::parse(host)
                && outbound.add(&entry, "local").await.is_err()
            {
                return Err(Ending::new(
                    Exit::Failed,
                    "local-state",
                    format!(
                        "{} could not put outbound.hosts into the local platform database: run {} again",
                        test_users::FILE,
                        who.command
                    ),
                ));
            }
        }
        // The local run has no sign-in of the tool through the browser, so
        // no credential of it is ever renewed (the renewal is its lifetime).
        // Its program is never started with OIDC, and its own Postgres never
        // holds a connection: credentials made without a sign-in are taken,
        // as with the stand-in.
        let credentials = Arc::new(ToolCredentials::new(
            Arc::clone(&database),
            DEFAULT_LIFETIME,
            DEFAULT_LIFETIME,
            Unchecked::Taken,
        ));
        let ingress = Ingress {
            domain: Arc::from(DOMAIN),
            registry: Arc::clone(&registry),
            resources: Arc::clone(&resources),
            api: Api::new(
                Arc::clone(&registry),
                Arc::clone(&resources),
                outbound,
                secrets,
                Arc::clone(&limits),
                Arc::clone(&storage),
                Arc::clone(&log),
                Arc::clone(&logs),
                Arc::clone(&credentials),
                Arc::from(DOMAIN),
                Signing {
                    stand_in: false,
                    stand_in_group: None,
                    administrators,
                    oidc: None,
                    database: Arc::clone(&database),
                    public: Public::local(),
                    everyone_write_page: crate::dashboard::everyone_write_page,
                },
            ),
            sign_in: Box::new(LocalSignIn),
            oidc: None,
            public: Public::local(),
            credentials,
            runner,
            logs,
            // The same bound as `vibe serve` (blackbox/CONTRACT.md, "What an
            // Application is handed"); `vibe request`'s own `--data` and
            // `--data-file` stay at [`MAX_BODY_BYTES`].
            max_request_body_bytes: crate::ingress::MAX_REQUEST_BODY_BYTES,
            decides_opening: false,
            usage: None,
        };
        Ok(Self {
            database,
            own,
            registry,
            resources,
            writer,
            log,
            gateway,
            ingress,
            storage,
            limits,
        })
    }

    /// Ends every part: the engine threads (each once its requests ended,
    /// up to [`DRAIN_WAIT`]), the operations under way, Logs' writer once
    /// what is queued is written; then every pool is dropped (its
    /// connections' tasks ended, their sockets closed), before the caller
    /// stops Postgres.
    pub(super) async fn close(self) {
        let Self {
            database,
            own,
            registry,
            resources,
            writer,
            log,
            gateway,
            ingress,
            storage,
            limits,
        } = self;
        // Held by the API too, which goes below: nothing to end.
        drop(limits);
        let Ingress {
            runner, logs, api, ..
        } = ingress;
        drop(api);
        runner.stop(DRAIN_WAIT).await;
        gateway.drain(DRAIN_WAIT).await;
        drop(gateway);
        storage.files.stop(storage::files::STOP_WAIT).await;
        if let Some(logs) = Arc::into_inner(logs) {
            writer.finish(logs, DRAIN_WAIT).await;
        }
        drop(log);
        drop(resources);
        drop(registry);
        drop(own);
        drop(database);
    }
}

/// What a run says beside its result.
#[derive(Default)]
pub(super) struct Said {
    pub warnings: Vec<Notice>,
    pub notes: Vec<Notice>,
}

/// A pulled Resource, and whether this bring-up made its stand-in.
#[derive(Serialize)]
pub(super) struct StandinMade<'a> {
    pub made: bool,
    pub resource: &'a ResourceName,
}

/// A pulled Storage Resource, its local folder, and whether this run made it.
#[derive(Serialize)]
pub(super) struct StorageMade<'a> {
    pub directory: String,
    pub made: bool,
    pub resource: &'a ResourceName,
}

/// A file of test rows loaded, and how many rows it changed.
#[derive(Serialize)]
pub(super) struct RowsLoaded<'a> {
    pub file: &'a str,
    pub rows: u64,
}

/// What bringing the project up did.
pub(super) struct Brought {
    pub application: ApplicationName,
    pub version: u64,
    /// Those this bring-up applied.
    pub migrations_applied: Vec<String>,
    /// Every pulled Resource, and whether this bring-up made its stand-in.
    pub standins: Vec<Placed>,
    /// Every pulled Storage Resource, and whether this run made its folder
    /// because it was not there (a reset that empties one that was there
    /// says false).
    pub storages: Vec<Placed>,
    /// The kind the Manifest declared for each Resource: the page
    /// `/_vm/test-user` shows a Structure Grant as holding nothing on a
    /// Storage Resource.
    pub kinds: BTreeMap<String, String>,
    /// The files of test rows this bring-up loaded, in name order, and the
    /// rows each changed.
    pub test_rows: Vec<LoadedFile>,
    /// The Manifest's `static`: the folder the run serves from the disk.
    pub static_files: Option<StaticManifest>,
    pub said: Said,
}

impl Brought {
    pub(super) fn standins_json(&self) -> Vec<StandinMade<'_>> {
        self.standins
            .iter()
            .map(|placed| StandinMade {
                made: placed.origin == Origin::Made,
                resource: &placed.resource,
            })
            .collect()
    }

    pub(super) fn storages_json(&self) -> Vec<StorageMade<'_>> {
        self.storages
            .iter()
            .map(|placed| StorageMade {
                directory: format!(".vibe/local/storage/{}", placed.resource),
                made: placed.origin == Origin::Made,
                resource: &placed.resource,
            })
            .collect()
    }

    pub(super) fn test_rows_json(&self) -> Vec<RowsLoaded<'_>> {
        self.test_rows
            .iter()
            .map(|loaded| RowsLoaded {
                file: &loaded.name,
                rows: loaded.rows,
            })
            .collect()
    }

    /// What a later request that caused no bring-up reports of this one:
    /// every pulled Resource, none made, nothing applied or loaded, and the
    /// warnings and notes every bring-up gives again.
    pub(super) fn standing(&self) -> Self {
        let again = |items: &[Notice]| -> Vec<Notice> {
            items
                .iter()
                .filter(|item| item.reason != "stand-in-incomplete")
                // Copied: a few small objects, once per request that
                // caused no bring-up.
                .cloned()
                .collect()
        };
        Self {
            // Copied: the names are printed by the request too.
            application: self.application.clone(),
            version: self.version,
            migrations_applied: Vec::new(),
            standins: self
                .standins
                .iter()
                .map(|placed| Placed {
                    resource: placed.resource.clone(),
                    origin: Origin::Found,
                })
                .collect(),
            storages: self
                .storages
                .iter()
                .map(|placed| Placed {
                    resource: placed.resource.clone(),
                    origin: Origin::Found,
                })
                .collect(),
            // Copied: a later request's page reads it; small, once a
            // request that caused no bring-up.
            kinds: self.kinds.clone(),
            test_rows: Vec::new(),
            static_files: self.static_files.clone(),
            said: Said {
                warnings: again(&self.said.warnings),
                notes: again(&self.said.notes),
            },
        }
    }
}

/// `test-users-file` for a project without `vibe.dev.json`.
pub(super) fn no_test_users_file(command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "test-users-file",
        format!(
            "The project has no {}: it holds the test Users a request is sent as. Make it as a new project has it (vibe new makes one), or run vibe pull <resource>, which adds your own; then run {command} again",
            test_users::FILE,
        ),
    )
}

/// `vibe.dev.json` of the project, which must be there.
pub(super) fn test_users_of(project: &Path, command: &str) -> Result<TestUsersFile, Ending> {
    test_users::read(project, command)?.ok_or_else(|| no_test_users_file(command))
}

/// Runs `work`, which reads or writes the file system, on a thread of its
/// own and not on the async worker: the one way the local commands do it
/// (`vibe dev` serves every connection on the tool's one thread). `None` when
/// that thread ended abnormally.
pub(super) async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

/// What a local command says when a read of the project's files ended
/// abnormally.
pub(super) fn read_failed(command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "failed",
        format!(
            "{command} could not read the project's files (the reading ended abnormally): run {command} again"
        ),
    )
}

/// [`test_users_of`], off the async worker.
pub(super) async fn test_users(project: &Path, who: &Who) -> Result<TestUsersFile, Ending> {
    let command = who.command;
    // Copied: the read owns its path on its own thread; once a read.
    let project = project.to_path_buf();
    off_thread(move || test_users_of(&project, command))
        .await
        .unwrap_or_else(|| Err(read_failed(command)))
}

/// The project's packages (`check::packages`), off the async worker.
pub(super) async fn packages(project: &Path, who: &Who) -> Result<Packages, Ending> {
    let who = *who;
    // Copied: the read owns its path on its own thread; once a read.
    let project = project.to_path_buf();
    off_thread(move || check::packages(&project, &who))
        .await
        .unwrap_or_else(|| Err(read_failed(who.command)))
}

/// The pulled Resources (`standins::pulled`), off the async worker.
pub(super) async fn pulled(
    project: &Path,
    kinds: &std::collections::BTreeMap<String, String>,
    who: &Who,
) -> Result<standins::Pulled, Ending> {
    let command = who.command;
    // Copied: the read owns its path and the Manifest's kinds on its own
    // thread; once a read.
    let project = project.to_path_buf();
    let kinds = kinds.clone();
    off_thread(move || standins::pulled(&project, &kinds, command))
        .await
        .ok_or_else(|| read_failed(command))
}

/// `no-such-test-user`, naming those there are.
pub(super) fn no_such_test_user(file: &TestUsersFile, id: &str) -> Ending {
    let there: Vec<&str> = file.users.iter().map(|u| u.id.as_str()).collect();
    Ending::theirs(
        Exit::Failed,
        "no-such-test-user",
        &format!(
            "{id} is not a test User of {}; those there are: {}. Send the request as one of them (--as <id>), or add the User to {}",
            test_users::FILE,
            there.join(", "),
            test_users::FILE
        ),
    )
}

/// Brings the project up on the private Postgres `pg` and its parts
/// `live`: the stand-ins of the pulled Resources (made when their
/// structure changed) with the local Storage of each pulled Storage
/// Resource and the Grants of `file`, the build, the local Version (a new
/// one when the bundle, the Declared access or the migrations differ) with
/// the migrations it adds, and the test rows that changed. [`Start::Fresh`] is a
/// reset's: every local Storage folder is emptied, its marks kept.
pub(super) async fn bring_up(
    base: &Base<'_>,
    pg: &Pg,
    live: &Live,
    file: &TestUsersFile,
    packages: &Packages,
    progress: &Progress,
    start: Start,
) -> Result<Brought, Ending> {
    let who = base.who;
    // The file's limits, read again with the file (blackbox/CONTRACT.md,
    // "Limits per request: The local run"): a `vibe.dev.json` changed while
    // `vibe dev` runs holds from its next rebuild on.
    live.limits.hold_for_local_run(file.limits);
    let cx = Cx::new(base.project, base.own, who);
    let mut said = Said::default();

    // The Manifest's kinds are needed before the stand-ins, for the kind a
    // folder holding both kinds' pulled files takes (blackbox/CONTRACT.md,
    // "Storage: The local loop"). Its reading is reported where it was
    // reported before Storage: after the stand-ins, so a database project
    // sees the same refusals in the same order and the same `warnings` in
    // the same order; a timeout in it says what it said before, "building
    // the project".
    progress.set(Stage::Building);
    let mut found = Found::default();
    let manifest = check::manifest(&cx, packages, &mut found, who).await?;
    // Copied: the stand-ins own the kinds on their own thread; once a
    // bring-up.
    let kinds = manifest
        .as_ref()
        .map(|manifest| manifest.kinds.clone())
        .unwrap_or_default();

    progress.set(Stage::Standins);
    let (standins, storages) = standins_of(base, pg, live, file, &kinds, start, &mut said).await?;

    let manifest = match manifest {
        Some(manifest) if found.problems.is_empty() => manifest,
        _ => {
            return Err(match check::report(found, "") {
                Err(ending) => ending,
                Ok(_) => tool_failed("the SDK's tooling (manifest)", "gave no Manifest", who),
            });
        }
    };
    said.warnings.append(&mut found.warnings);
    said.notes.append(&mut found.notes);
    // The static folder is refused here as `vibe check` refuses it, and
    // read again at each request (blackbox/CONTRACT.md, "Static files: The
    // local run").
    if let Some(wanted) = &manifest.static_files {
        folder_now(base.project, wanted)
            .await
            .map_err(|problems| folder_ending(&problems, wanted, who))?;
    }

    progress.set(Stage::Building);
    // The bundle's source map stays in the run's own folder, to place a
    // load's refusal in the project (blackbox/CONTRACT.md, "A Version is
    // made only of a bundle that loads: The local run").
    let map = crate::tool::load::source_map(packages, cx.own);
    let bundle = match deploy::bundled(&cx, packages, map.as_deref(), who).await? {
        deploy::Bundled::Built(bundle) => bundle,
        deploy::Bundled::BuildFailed { said, errors } => {
            return Err(deploy::build_failed(said.as_deref(), errors, who));
        }
    };
    let migrations = {
        let who = *who;
        // Copied: the read owns its path on its own thread; once a
        // bring-up.
        let project = base.project.to_path_buf();
        off_thread(move || deploy::project_migrations(&project, &who))
            .await
            .unwrap_or_else(|| Err(read_failed(who.command)))?
    };
    let body = deploy::body(
        &bundle,
        &manifest,
        NO_COMMIT,
        &migrations,
        &BTreeMap::new(),
        // The local run serves its folder from the disk: nothing is sent.
        None,
        who,
    )?;
    drop(bundle);
    drop(migrations);
    let version = read_version(&body).map_err(|why| {
        tool_failed(
            "the SDK's tooling",
            &format!("gave what is not a Version ({why})"),
            who,
        )
    })?;
    drop(body);
    // Copied: a remade own database (test rows) needs them again, after the
    // Version took its own; the project's migrations, once per bring-up.
    let list: Vec<crate::own_db::Migration> = version
        .migrations
        .iter()
        .map(|m| crate::own_db::Migration::new(m.name.clone(), m.sql.clone()))
        .collect();

    // The manifest's name is text from the SDK's tooling: the edge. A name
    // the platform does not take is refused as `vibe deploy` refuses it
    // (before this, the local registry would have made an Application of it).
    let Ok(application) = ApplicationName::shaped(&manifest.name) else {
        return Err(tool_failed(
            "the SDK's tooling (manifest)",
            "gave a name the platform does not take",
            who,
        ));
    };
    progress.set(Stage::Version);
    let mapper = crate::tool::load::Mapper {
        cx: &cx,
        tooling: &packages.tooling,
        map: map.as_deref(),
    };
    let (number, mut applied) =
        local_version(live, &application, &manifest, version, who, &mapper).await?;

    progress.set(Stage::Rows);
    let loaded = rows::load(
        &rows::Target {
            project: base.project,
            pg,
            live,
            application: &application,
            migrations: &list,
            who,
        },
        &standins,
        &manifest.kinds,
        &mut said,
    )
    .await?;
    if let Some(remade) = loaded.remade {
        applied = remade;
    }
    Ok(Brought {
        application,
        version: number,
        migrations_applied: applied,
        standins: standins
            .into_iter()
            .map(|standin| Placed {
                resource: standin.resource,
                origin: standin.origin,
            })
            .collect(),
        storages,
        // Copied: the page that shows each pulled Resource's access reads
        // it; once a bring-up.
        kinds: kinds.clone(),
        test_rows: loaded.files,
        static_files: manifest.static_files,
        said,
    })
}

/// The static folder as it is on the disk now, for the request that is
/// handed it; what is refused of it when it is refused. Read off the async
/// workers.
pub(super) async fn folder_now(
    project: &Path,
    wanted: &StaticManifest,
) -> Result<LocalFolder, Vec<static_folder::Problem>> {
    // Copied: the read owns its path on its own thread; once a request.
    let project = project.to_path_buf();
    let directory = wanted.directory.clone();
    let not_found = wanted.not_found;
    off_thread(move || static_folder::read(&project, &directory).map(|f| f.disk(not_found)))
        .await
        .unwrap_or_else(|| {
            Err(vec![static_folder::Problem::Directory {
                directory: wanted.directory.clone(),
            }])
        })
}

/// The ending of a command that finds the folder refused: the first
/// problem's, as `vibe check` words it.
pub(super) fn folder_ending(
    problems: &[static_folder::Problem],
    wanted: &StaticManifest,
    who: &Who,
) -> Ending {
    match problems.first() {
        Some(problem) => static_folder::ending(problem, &wanted.directory),
        None => tool_failed("the static folder", "was refused for no reason", who),
    }
}

/// The folder a request of `brought`'s project is handed, read now: none
/// when the Manifest has no `static`.
pub(super) async fn folder_for(
    project: &Path,
    brought: &Brought,
    who: &Who,
) -> Result<Option<LocalFolder>, Ending> {
    match &brought.static_files {
        Some(wanted) => folder_now(project, wanted)
            .await
            .map(Some)
            .map_err(|problems| folder_ending(&problems, wanted, who)),
        None => Ok(None),
    }
}

/// Makes and readies the stand-ins and the local Storage of the pulled
/// Resources, then makes them the Resources of the run, with the Grants of
/// `vibe.dev.json`: those of the file, all of them and no other. Answers
/// the stand-ins and each Storage Resource with whether this bring-up made
/// it.
async fn standins_of(
    base: &Base<'_>,
    pg: &Pg,
    live: &Live,
    file: &TestUsersFile,
    kinds: &std::collections::BTreeMap<String, String>,
    start: Start,
    said: &mut Said,
) -> Result<(Vec<Standin>, Vec<Placed>), Ending> {
    let name = base.who.command;
    let pulled = pulled(base.project, kinds, base.who).await?;
    said.warnings.extend(pulled.warnings);
    let address = pg.superuser("postgres");
    let ready = {
        let connection = Connection::open(&address.config(CONNECT_WAIT), CONNECT_WAIT)
            .await
            .map_err(|e| {
                database_failed(
                    "stand-in-connect",
                    "connecting as its superuser to make the stand-ins",
                    &e,
                    name,
                )
            })?;
        let mut ready = Vec::with_capacity(pulled.files.len());
        for file in &pulled.files {
            ready.push(
                standins::ready(
                    file,
                    connection.client(),
                    &address,
                    &mut said.warnings,
                    name,
                )
                .await?,
            );
        }
        let kept: Vec<&str> = ready.iter().map(|s| s.database.as_str()).collect();
        standins::remove_others(connection.client(), &kept)
            .await
            .map_err(|failed| failed.ending(name))?;
        ready
    };
    let resources = &live.resources;
    let registering = |e: DbError| {
        database_failed(
            "stand-in-register",
            "making the stand-ins the Resources of the run",
            &e,
            name,
        )
    };
    for resource in resources.list() {
        resources
            .unregister(&resource.name)
            .await
            .map_err(registering)?;
    }
    for standin in &ready {
        // Copied: the stand-in is kept (its write login loads its test
        // rows) and the Resource owns what it is registered with; once a
        // bring-up.
        let connection = resources::Connection::new(
            resources::DatabaseHost::new(LOOPBACK).map_err(|_| {
                database_failed(
                    "stand-in-register",
                    "making the stand-ins the Resources of the run",
                    &DbError::unexpected("the loopback address is not a host"),
                    name,
                )
            })?,
            pg.port,
            standin.database.clone(),
            Login::new(standin.read.role.clone(), standin.read.secret.copy()),
            Some(Login::new(
                standin.write.role.clone(),
                standin.write.secret.copy(),
            )),
            None,
        );
        resources
            .register(
                NewResource {
                    description: format!("The local stand-in of {}", standin.resource),
                    owner: "the local run".to_owned(),
                    contact: standin.contact.clone(),
                    reach: NewReach::Database(connection),
                    name: standin.resource.clone(),
                },
                BUILDER,
            )
            .await
            .map_err(registering)?;
    }
    // A local Storage for each pulled Storage Resource: its folder made by
    // this run when it was not there (emptied, by a reset), one no longer
    // pulled removed, and each registered as an installation registers one.
    // The root is built when a Storage Resource is first pulled here: one
    // pulled while `vibe dev` runs has its folder and its entry from the
    // next rebuild on, as if `vibe dev` had been started after the pull.
    let borrowed = live.storage.root.as_ref().map(Arc::clone);
    let root = match borrowed {
        Some(root) => Some(root),
        None if pulled.storages.is_empty() => None,
        None => Some(Arc::new(local_storage_root(base.project, name)?)),
    };
    let storages = standins::register_storages(
        base.project,
        root.as_ref(),
        &live.storage,
        resources,
        &pulled.storages,
        &pulled.unusable,
        start,
        name,
    )
    .await?;
    for grant in &file.grants {
        let level = Some(grant.access);
        let Some(resource) = resources.get(grant.resource.as_str()) else {
            said.notes.push(
                Notice::new(
                    "grant-without-resource",
                    format!(
                        "{} grants {} on {}, which has no stand-in here (it is not pulled): the Grant does nothing in the local run. Run vibe pull {} to have it",
                        test_users::FILE, grant.group, grant.resource, grant.resource
                    ),
                )
                .with("resource", grant.resource.as_str())
                .with("group", grant.group.as_str()),
            );
            continue;
        };
        let Some(level) = level else {
            // The file's Grants are checked when it is read; not reached.
            said.notes.push(
                Notice::new(
                    "grant-without-resource",
                    format!(
                        "{} grants {} on {} at a level that is not one of structure, read and write: the Grant does nothing in the local run",
                        test_users::FILE, grant.group, grant.resource
                    ),
                )
                .with("resource", grant.resource.as_str())
                .with("group", grant.group.as_str()),
            );
            continue;
        };
        // A Storage Resource has read and write only: a Grant at
        // `structure` is a note, and holds nothing (blackbox/CONTRACT.md,
        // "Storage: The local loop").
        if resource.kind == ResourceKind::Storage && level == authz::AccessLevel::Structure {
            said.notes.push(
                Notice::new(
                    "grant-level-not-for-kind",
                    format!(
                        "{} grants {} the level structure on {}, which is a Storage Resource: its levels are read and write only, so this Grant holds nothing. Give it read or write instead",
                        test_users::FILE, grant.group, grant.resource
                    ),
                )
                .with("resource", grant.resource.as_str())
                .with("group", grant.group.as_str())
                .with("access", &grant.access.word()),
            );
            continue;
        }
        resources
            .grant(&grant.resource, &grant.group, level)
            .await
            .map_err(registering)?;
    }
    Ok((ready, storages))
}

/// The local Version: the latest one when the bundle, the Declared access
/// and the migrations are its own, else a new one sent as a deploy sends
/// it. Its number, and the migrations this sending applied.
async fn local_version(
    live: &Live,
    application: &ApplicationName,
    manifest: &check::Manifest,
    version: NewVersion,
    who: &Who,
    mapper: &crate::tool::load::Mapper<'_>,
) -> Result<(u64, Vec<String>), Ending> {
    let name = who.command;
    let failed =
        |e: DbError| database_failed("local-version", "making the local Version", &e, name);
    let registry = &live.registry;
    let latest = match registry.application(application).await.map_err(failed)? {
        None => {
            registry
                .create_application(application, manifest.description.as_deref(), BUILDER)
                .await
                .map_err(failed)?;
            None
        }
        Some(record) => match record.latest_version {
            Some(number) => match crate::version_number::VersionNumber::new(number) {
                Ok(number) => registry
                    .version(application, number)
                    .await
                    .map_err(failed)?,
                Err(_) => None,
            },
            None => None,
        },
    };
    // Copies of the names and digests: once per `vibe request`, which
    // reads the project's files anyway.
    let ours: Vec<Recorded> = version
        .migrations
        .iter()
        .map(|m| Recorded {
            name: m.name.clone(),
            sha256: m.sha256.clone(),
        })
        .collect();
    let bundle_sha256 = crate::hex::sha256(version.bundle.as_bytes());
    let declared = crate::open::Open::from_typed(&version.declared_access).ok();
    let theirs: Option<Vec<Recorded>> = latest
        .as_ref()
        .and_then(|l| l.migrations.to::<Vec<Recorded>>().ok());
    if let Some(latest) = &latest
        && latest.bundle_sha256 == bundle_sha256
        && Some(&latest.declared_access) == declared.as_ref()
        && theirs.as_ref() == Some(&ours)
    {
        return Ok((latest.number, Vec::new()));
    }
    let before: BTreeSet<&str> = theirs.iter().flatten().map(|m| m.name.as_str()).collect();
    let added: Vec<String> = version
        .migrations
        .iter()
        .filter(|m| !before.contains(m.name.as_str()))
        .map(|m| m.name.clone())
        .collect();
    let diverged_at = theirs.as_ref().and_then(|theirs| {
        theirs
            .iter()
            .enumerate()
            .find(|(at, recorded)| ours.get(*at) != Some(*recorded))
            .map(|(_, recorded)| recorded.name.clone())
    });
    // The local run's Builder, in no Group: the Contributor who created
    // the local Application.
    let builder = crate::user::User::new(
        crate::user::UserId::new(BUILDER)
            .map_err(|_| tool_failed(name, "the local run's Builder is not a user id", who))?,
        Vec::new(),
    );
    match registry
        .send_version(application, version, &builder)
        .await
        .map_err(failed)?
    {
        Sent::Sent(record) => {
            registry
                .forget_versions(application, KEPT_VERSIONS)
                .await
                .map_err(failed)?;
            Ok((record.number, added))
        }
        Sent::Diverged => {
            let migration = diverged_at.unwrap_or_default();
            Err(Ending::theirs(
                Exit::Failed,
                "local-migrations-diverged",
                &format!(
                    "migrations/ no longer begins with what the local own database has: it has the migration {migration}, which migrations/ does not have as it was (a migration not yet deployed was generated again). Removing the folder .vibe/local/ (or vibe local reset) starts the local databases anew (their test rows are loaded again); then run {name} again"
                ),
            ))
        }
        Sent::MigrationFailed {
            migration,
            code,
            message,
            ..
        } => Err(migration_failed(&migration, &code, &message, name)),
        Sent::MigrationRefused {
            migration,
            rule,
            message,
            ..
        } => Err(migration_refused(&migration, rule, &message, name)),
        Sent::OwnDatabaseUnavailable { step, cause } => {
            Err(own_database_unavailable(step, cause, name))
        }
        Sent::NotLoaded(refusal) => Err(crate::tool::load::refused(
            mapper,
            refusal.reason(),
            &refusal.message(),
            &refusal.members(),
        )
        .await),
        Sent::LoadUnavailable
        | Sent::Busy
        | Sent::NoSuchApplication
        | Sent::NotAContributor
        | Sent::GroupsUnknown
        | Sent::OwnDatabaseNotServed
        | Sent::StaticRefused(_)
        | Sent::StaticFileMissing { .. }
        | Sent::NoSecretKey => Err(tool_failed(name, "could not make the local Version", who)),
    }
}

pub(super) fn migration_failed(migration: &str, code: &str, message: &str, name: &str) -> Ending {
    let said = format!(
        "The migration {migration} failed in the local own database: {message} (SQLSTATE {code}). Nothing was changed: the local own database is as it was. Correct src/db/schema.ts or the migration while it is not deployed, then run {name} again"
    );
    deploy::detailed_refusal(
        RefusalReason::MigrationFailed.word(),
        &said,
        Extras::MigrationFailed(MigrationFailed {
            migration: migration.to_owned(),
            code: code.to_owned(),
            database_message: message.to_owned(),
        }),
    )
}

pub(super) fn migration_refused(migration: &str, rule: &str, message: &str, name: &str) -> Ending {
    let said = format!(
        "The migration {migration} breaks the platform's rule {rule}: {message}. Nothing was applied, locally as at a deploy. Correct the migration while it is not deployed, then run {name} again"
    );
    deploy::detailed_refusal(
        RefusalReason::MigrationRefused.word(),
        &said,
        Extras::MigrationRefused(MigrationRefused {
            migration: migration.to_owned(),
            rule: rule.to_owned(),
        }),
    )
}

/// The local own database could not be made ready: its step (the own
/// database's own list, [`crate::own_db::steps`]) and why.
pub(super) fn own_database_unavailable(
    step: crate::own_db::Step,
    cause: crate::platform_db::Cause,
    name: &str,
) -> Ending {
    PgFailed::new(
        step.name,
        format!("making the local own database ready ({})", step.words),
        cause,
    )
    .ending(name)
}

/// The request a local command sends.
pub(super) struct Asked<'a> {
    /// `<path>`, with its query.
    pub path: &'a str,
    pub user: &'a TestUser,
    pub method: Method,
    pub headers: &'a [(HeaderName, HeaderValue)],
    pub body: Bytes,
    /// The static folder as it is now, when the Manifest has `static`.
    pub folder: Option<LocalFolder>,
}

/// What came of a request, and what it recorded.
pub(super) struct Served {
    pub parts: hyper::http::response::Parts,
    pub body: Bytes,
    pub request_id: String,
    /// Its operations' entries in the local Operation log, oldest first.
    pub operations: Vec<LoggedEntry>,
    pub printed: Open,
    pub uncaught: Open,
    /// The limits the request reached, as its entry of the Logs has them.
    pub limits: Vec<app_logs::LimitRecord>,
    /// `records-incomplete`, for each part that did not come in time.
    pub warnings: Vec<Notice>,
    /// Whether `vibe dev` says the request in a line of its own.
    pub line: Line,
}

/// Whether `vibe dev` says a request in a `request` line: it says one the
/// Application's code was given and one a static file answered, and no
/// other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Line {
    Said,
    Unsaid,
}

impl Line {
    /// Of a response: the marks Ingress put in its extensions.
    pub(super) fn of(response: &hyper::http::Extensions) -> Self {
        if response.get::<GivenToCode>().is_some() || response.get::<StaticServed>().is_some() {
            Self::Said
        } else {
            Self::Unsaid
        }
    }
}

/// The warning of a part of what the request recorded that did not come
/// in time.
fn incomplete(part: &str, what: &str) -> Notice {
    Notice::new(
        "records-incomplete",
        format!("{what}. The response above is the Application's all the same."),
    )
    .with("part", part)
}

/// Hands `asked` to the Application `application` through the
/// installation's Ingress as its test User, and collects what the request
/// recorded (see the module's text). The caller makes sure no other
/// request runs meanwhile.
pub(super) async fn serve_and_collect(
    live: &Live,
    application: &ApplicationName,
    asked: &Asked<'_>,
    progress: &Progress,
    who: &Who,
) -> Result<Served, Ending> {
    let name = who.command;
    progress.set(Stage::Request);
    let mut request = Request::builder()
        .method(asked.method.clone())
        .uri(asked.path)
        .header(HOST, format!("{application}.{DOMAIN}"));
    for (header, value) in asked.headers {
        request = request.header(header, value);
    }
    let mut request = request
        // A cheap copy: `Bytes` is shared.
        .body(Full::new(asked.body.clone()))
        .map_err(|e| tool_failed(name, &format!("cannot make the request ({e})"), who))?;
    request.extensions_mut().insert(ChosenTestUser(User::new(
        // Copied: the request owns its User; once a request.
        asked.user.id.clone(),
        asked
            .user
            .groups
            .iter()
            .map(|g| ProviderGroup::from(g.as_str()))
            .collect(),
    )));
    if let Some(folder) = &asked.folder {
        // A cheap clone: the folder is shared.
        request.extensions_mut().insert(folder.clone());
    }
    let response = crate::hosts::direct(&live.ingress, request).await;
    let line = Line::of(response.extensions());
    let (parts, body) = response.into_parts();
    // The body is read whole here, as the tool prints it: a body being sent
    // in process hands its chunks over as they come. A body that fails on
    // the way keeps what came of it, and a warning below says so.
    let mut body = body;
    let mut collected = BytesMut::new();
    let mut body_failed = false;
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => {
                if let Ok(data) = frame.into_data() {
                    collected.extend_from_slice(&data);
                }
            }
            Err(_) => {
                body_failed = true;
                break;
            }
        }
    }
    let body = collected.freeze();
    // A response to HEAD has no body, as on the wire.
    let body = if asked.method == Method::HEAD {
        Bytes::new()
    } else {
        body
    };
    let request_id = parts
        .headers
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();

    progress.set(Stage::Recording);
    let mut warnings = Vec::new();
    if body_failed {
        warnings.push(incomplete(
            "body",
            "the response's body was cut short while it was being sent: the body above is what came of it",
        ));
    }
    if !live.gateway.drain(DRAIN_WAIT).await {
        warnings.push(incomplete(
            "operations",
            &format!(
                "the request's operations did not all end within {} seconds of its response: the operations below may lack some, and their entries in the local Operation log may come later or not at all",
                DRAIN_WAIT.as_secs()
            ),
        ));
    }
    if live.own.has_own_database(application) {
        let shipped = tokio::time::timeout(DRAIN_WAIT, live.own.ship_and_wait(application)).await;
        if shipped != Ok(true) {
            warnings.push(incomplete(
                "changes",
                &format!(
                    "the changes the request made in the own database did not reach the local Change history within {} seconds: vibe local change-history may lack them until a later run ships them",
                    DRAIN_WAIT.as_secs()
                ),
            ));
        }
    }
    if !live.ingress.logs.settled(DRAIN_WAIT).await {
        warnings.push(incomplete(
            "log",
            &format!(
                "the request's log entry was not written within {} seconds: printed and uncaught may lack what the code printed",
                DRAIN_WAIT.as_secs()
            ),
        ));
    }
    let (operations, entry) = if request_id.is_empty() {
        (Vec::new(), None)
    } else {
        let operations = live.log.of_request(&request_id).await.map_err(|e| {
            database_failed(
                "request-records",
                "reading what the request recorded",
                &e,
                name,
            )
        })?;
        let entry = app_logs::read(
            &live.database,
            application,
            &Query {
                limit: 1,
                after: None,
                // Copied: the query owns its text; once a request.
                request: Some(request_id.clone()),
            },
        )
        .await
        .map_err(|e| {
            database_failed(
                "request-records",
                "reading what the request recorded",
                &e,
                name,
            )
        })?
        .entries
        .first()
        .and_then(|entry| Open::from_typed(entry).ok());
        (operations, entry)
    };
    // What an entry of the Logs holds of `part`; none when there is no entry
    // is an empty list.
    let part = |key: &str| {
        entry
            .as_ref()
            .and_then(|e| e.to::<BTreeMap<String, Open>>().ok())
            .and_then(|mut members| members.remove(key))
            .unwrap_or_else(|| Open::from_typed(&Vec::<u8>::new()).unwrap_or_default())
    };
    Ok(Served {
        printed: part("printed"),
        uncaught: part("uncaught"),
        limits: part("limits")
            .to::<Vec<app_logs::LimitRecord>>()
            .unwrap_or_default(),
        parts,
        body,
        request_id,
        operations,
        warnings,
        line,
    })
}
