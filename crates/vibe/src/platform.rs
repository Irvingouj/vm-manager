//! The program's parts, put together: what `vibe serve` serves with, and what
//! the local run (`vibe request`, crate::tool's `local`) runs one request
//! with. One assembly for both callers, so that the local run is the
//! installation's own machinery pointed at another Postgres.
//!
//! In order: the platform database (connected, made if it is not there, its
//! structure brought up to date), the own databases, the Application
//! registry, the Resources and their Grants, all within `start` (a time
//! limit); then every own database brought to form and its outbox shipped;
//! Logs' writer, the usage's writer, the Operation log, the Operation
//! gateway and the Request runner's engine threads.

use std::sync::Arc;
use std::time::Duration;

use crate::app_logs::{self, Logs, Writer};
use crate::executor;
use crate::gateway::{Accounting, Gateway, JobSubmission, OutboundCalls, PlatformGateway};
use crate::oplog::OperationLog;
use crate::outbound::{Outbound, PrivateRanges};
use crate::own_db::OwnDatabases;
use crate::platform_db::{self, Cause, DatabaseAddress, OpenError, PlatformDatabase, PoolLimits};
use crate::registry::Registry;
use crate::resources::Resources;
use crate::runner::{self, RequestRunner};
use crate::storage::{self, Files, Root, Storage};
use crate::usage::{self, Usage};

/// The bounds the parts are made with.
pub struct Limits {
    /// The platform database's pool.
    pub pool: PoolLimits,
    /// Each Resource's pools.
    pub executor: executor::Limits,
    /// The Request runner.
    pub runner: runner::Limits,
    /// The longest the platform database may take to be connected, made,
    /// brought up to date and read.
    pub start: Duration,
}

/// The parts, assembled.
pub struct Platform {
    pub database: Arc<PlatformDatabase>,
    pub own: Arc<OwnDatabases>,
    pub registry: Arc<Registry>,
    pub resources: Arc<Resources>,
    /// The one list of hosts Applications may call, in memory.
    pub outbound: Arc<Outbound>,
    pub secrets: Arc<crate::credentials::application::Secrets>,
    /// The installation's limits, in memory (crate::limits).
    pub limits: Arc<crate::limits::Installation>,
    pub logs: Arc<Logs>,
    /// The writer of Logs: owned here; dropping it ends its task, and
    /// [`Writer::finish`] waits for what is queued.
    pub writer: Writer,
    pub log: Arc<OperationLog>,
    pub gateway: Arc<PlatformGateway>,
    pub runner: Arc<RequestRunner>,
    /// What each request an Application's code was given is counted in.
    pub usage: Arc<Usage>,
    /// The writer of the counts: owned here; dropping it ends its task.
    pub usage_writer: usage::Writer,
    /// The file threads, the budget of bodies, the cursors' key and the
    /// storage root. Its threads are ended by [`Files::stop`], which the
    /// caller calls as it stops.
    pub storage: Arc<Storage>,
    /// Who is a Platform administrator, followed from the platform
    /// database.
    pub administrators: Arc<crate::administrators::Administrators>,
    /// The task that follows the list: owned here; dropping it ends it.
    pub administrators_follower: crate::administrators::Follower,
}

impl Platform {
    /// Assembles the parts on the platform database at `address`. The
    /// error is a message for whoever started the program; it never holds
    /// the password. `outbound_private` is the ranges the operator of the
    /// machine opened for outbound calls.
    pub async fn open(
        address: &DatabaseAddress,
        limits: Limits,
        storage_root: Option<Root>,
        outbound_private: PrivateRanges,
        itself: crate::outbound::Itself,
        vault: Option<Arc<crate::credentials::Vault>>,
    ) -> Result<Self, OpenError> {
        let mentions = Arc::new(crate::shares::Mentions::default());
        let files = Files::start(Arc::clone(&mentions))
            .map_err(|e| OpenError::new(None, format!("cannot start the file threads: {e}")))?;
        let opened = Self::assemble(
            address,
            limits,
            storage_root,
            outbound_private,
            itself,
            mentions,
            Arc::clone(&files),
            vault,
        )
        .await;
        if opened.is_err() {
            files.stop(storage::files::STOP_WAIT).await;
        }
        opened
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one platform, each named: where it stores, what it limits, how it starts"
    )]
    async fn assemble(
        address: &DatabaseAddress,
        limits: Limits,
        storage_root: Option<Root>,
        outbound_private: PrivateRanges,
        itself: crate::outbound::Itself,
        mentions: Arc<crate::shares::Mentions>,
        files: Arc<Files>,
        vault: Option<Arc<crate::credentials::Vault>>,
    ) -> Result<Self, OpenError> {
        let Limits {
            pool,
            executor,
            runner,
            start,
        } = limits;
        let root = storage_root.map(Arc::new);
        let not_ready = || {
            OpenError::new(
                Some(Cause::TimedOut(start)),
                format!(
                    "the platform database \"{}\" on Postgres at {} was not ready within {} s",
                    address.database(),
                    address.server(),
                    platform_db::seconds_text(start)
                ),
            )
        };
        let database =
            match tokio::time::timeout(start, PlatformDatabase::open(address, &pool)).await {
                Ok(opened) => Arc::new(opened?),
                Err(_) => return Err(not_ready()),
            };
        // Before the parts that serve are read: what a platform database
        // from before this ticket holds in clear is sealed in place, one row
        // at a time, within its own 15 seconds (blackbox/CONTRACT.md,
        // "Resources and Grants in full: At start"). It is not part of the
        // start-up time above, and it never stops the program from serving.
        if let Some(vault) = &vault {
            vault.seal_old(&database).await;
        }
        // Each part read names what it could not read: an operator whose
        // start fails on the administrators' list is pointed at that list.
        let unreadable = |what: &'static str| {
            move |e: platform_db::DbError| {
                OpenError::of(
                    &e,
                    format!(
                        "cannot read {what} from the platform database \"{}\": {e}",
                        address.database()
                    ),
                )
            }
        };
        let started = tokio::time::timeout(start, async {
            // The limits first: the pools of the own databases and of the
            // Resources take their statements' limits from them. A table that
            // cannot be read fails the start, as the outbound list's does.
            let limits = crate::limits::Installation::load(Arc::clone(&database))
                .await
                .map_err(unreadable("the limits"))?;
            let current = Arc::clone(limits.current());
            let own = Arc::new(
                OwnDatabases::load(
                    Arc::clone(&database),
                    address,
                    vault.as_ref().map(Arc::clone),
                    Arc::clone(&current),
                )
                .await
                .map_err(unreadable("the Applications' own databases"))?,
            );
            // The administrators' list and the Groups of the platform first:
            // the Applications and the Resources decide with the Groups.
            let administrators = crate::administrators::Administrators::load(Arc::clone(&database))
                .await
                .map_err(unreadable(
                    "the administrators' list and the Groups of the platform",
                ))?;
            let groups = Arc::clone(administrators.administrators.groups());
            // One bound on readings of what memory does not know, for both.
            let read_backs = crate::resources::read_backs();
            let registry = Registry::load(
                Arc::clone(&database),
                Arc::clone(&own),
                Arc::clone(&read_backs),
                Arc::clone(&groups),
            )
            .await
            .map_err(unreadable("the Applications"))?;
            let resources = Resources::load(
                Arc::clone(&database),
                vault.as_ref().map(Arc::clone),
                executor,
                current,
                read_backs,
                Arc::clone(&files),
                root.as_ref().map(Arc::clone),
                groups,
            )
            .await
            .map_err(unreadable("the Resources and their Grants"))?;
            let outbound = Outbound::load(Arc::clone(&database))
                .await
                .map_err(unreadable("the list of the hosts Applications may call"))?;
            let cursors = storage::cursor::Sealer::from_database(&database)
                .await
                .map_err(unreadable("the key of the listing cursors"))?;
            Ok::<_, OpenError>((
                own,
                registry,
                resources,
                outbound,
                cursors,
                administrators,
                limits,
            ))
        })
        .await;
        let (
            own,
            registry,
            resources,
            outbound,
            cursors,
            crate::administrators::Loaded {
                administrators,
                follower: administrators_follower,
            },
            limits,
        ) = match started {
            Ok(started) => started?,
            Err(_) => return Err(not_ready()),
        };
        // Before serving: every own database in this program's form, its
        // migration role closed (each within its own time limits).
        own.bring_to_form().await;
        // Then what every outbox holds is shipped, without delaying serving
        // (blackbox/CONTRACT.md, "Shipping: When").
        own.ship_all();
        let registry = Arc::new(registry);
        let resources = Arc::new(resources);
        let outbound = Arc::new(outbound);
        let limits = Arc::new(limits);
        let app_logs::Started { logs, writer } = app_logs::start(Arc::clone(&database));
        let logs = Arc::new(logs);
        let usage::Started {
            usage,
            writer: usage_writer,
        } = usage::start(Arc::clone(&database));
        let log = Arc::new(OperationLog::new(Arc::clone(&database)));
        let storage = Arc::new(Storage {
            files,
            open: Arc::new(storage::Open::new(Arc::clone(&mentions))),
            cursors,
            root,
        });
        let network = crate::outbound::wire::Network::new(
            Arc::clone(&outbound),
            outbound_private,
            itself,
            crate::outbound::Program::new(Arc::clone(&mentions)),
        );
        let sender = crate::credentials::application::Sender::new(
            Arc::clone(&database),
            vault,
            registry.verifier(),
            network,
        );
        let secrets = sender.management();
        let gateway = Arc::new(PlatformGateway::new(
            Arc::clone(&resources),
            Arc::clone(&storage),
            Arc::clone(&own),
            Arc::clone(&log),
            OutboundCalls::new(sender),
            JobSubmission {
                database: Arc::clone(&database),
                registry: Arc::downgrade(&registry),
            },
            Accounting::new(tokio::runtime::Handle::current(), Arc::clone(&mentions)),
        ));
        let as_gateway: Arc<dyn Gateway> = Arc::clone(&gateway) as Arc<dyn Gateway>;
        let runner = Arc::new(
            RequestRunner::start(&runner, Arc::clone(limits.current()), &as_gateway, mentions)
                .map_err(|e| {
                    OpenError::new(None, format!("cannot start the engine threads: {e}"))
                })?,
        );
        // A Version is made only of a bundle that loads, loaded by the runner.
        registry.use_loader(Arc::clone(&runner) as Arc<dyn crate::load::Loader>);
        Ok(Self {
            database,
            own,
            registry,
            resources,
            outbound,
            secrets,
            limits,
            logs,
            writer,
            log,
            gateway,
            runner,
            usage,
            usage_writer,
            storage,
            administrators,
            administrators_follower,
        })
    }
}
