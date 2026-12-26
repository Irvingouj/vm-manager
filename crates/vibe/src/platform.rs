//! The installation and the local run share database loading and execution.
//! Only an installation connects the API, follows administrators, counts Usage
//! and starts the Scheduler. Only a project opens a private Postgres.

mod installation;
mod local;

pub use installation::{
    Certificate, DATABASE_START_TIMEOUT, Installation, Login, Site, StartError,
};
pub(crate) use local::{DRAIN_WAIT, LOCAL_DOMAIN, Local, LocalError, LocalSettings};

use std::sync::Arc;
use std::time::Duration;

use crate::administrators::Administrators;
use crate::app_logs::{self, Writer};
use crate::credentials::Vault;
use crate::executor;
use crate::gateway::{Accounting, Gateway, JobSubmission, OutboundCalls, PlatformGateway};
use crate::ingress::Applications;
use crate::oplog::OperationLog;
use crate::outbound::{Outbound, PrivateRanges};
use crate::own_db::OwnDatabases;
use crate::platform_db::{self, Cause, DatabaseAddress, OpenError, PlatformDatabase};
use crate::registry::Registry;
use crate::resources::Resources;
use crate::runner::{self, RequestRunner};
use crate::shares::Mentions;
use crate::storage::{self, Files, Root, Storage};

/// The first threads started. Closing the channel does not wait for a disk
/// on cancellation. An ordinary failure or shutdown waits for the threads.
struct Workers {
    files: Arc<Files>,
    mentions: Arc<Mentions>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.files.close();
    }
}

fn not_ready(address: &DatabaseAddress, start: Duration) -> OpenError {
    OpenError::new(
        Some(Cause::TimedOut(start)),
        format!(
            "the platform database \"{}\" on Postgres at {} was not ready within {} s",
            address.database(),
            address.server(),
            platform_db::seconds_text(start)
        ),
    )
}

/// Named facts shared by both launch paths before any request can run.
struct Loaded<F> {
    follower: F,
    database: Arc<PlatformDatabase>,
    vault: Option<Arc<Vault>>,
    own: Arc<OwnDatabases>,
    registry: Arc<Registry>,
    resources: Arc<Resources>,
    outbound: Arc<Outbound>,
    storage: Arc<Storage>,
    administrators: Arc<Administrators>,
    limits: Arc<crate::limits::Installation>,
    retention: Arc<crate::retention::Installation>,
}

struct Inputs<'a> {
    address: &'a DatabaseAddress,
    database: Arc<PlatformDatabase>,
    vault: Option<Arc<Vault>>,
    root: Option<Root>,
    executor: executor::Limits,
    start: Duration,
}

impl Workers {
    fn start() -> Result<Self, OpenError> {
        let mentions = Arc::new(Mentions::default());
        let files = Files::start(Arc::clone(&mentions))
            .map_err(|e| OpenError::new(None, format!("cannot start the file threads: {e}")))?;
        Ok(Self { files, mentions })
    }

    async fn stop(&self) {
        self.files.stop(storage::files::STOP_WAIT).await;
    }

    async fn load<F>(
        &self,
        inputs: Inputs<'_>,
        follow: impl FnOnce(&Arc<Administrators>) -> F,
    ) -> Result<Loaded<F>, OpenError> {
        let Inputs {
            address,
            database,
            vault,
            root,
            executor,
            start,
        } = inputs;
        let root = root.map(Arc::new);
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
        let loaded = tokio::time::timeout(start, async {
            // The limits first: the pools of the own databases and of the
            // Resources take their statements' limits from them. A table that
            // cannot be read fails the start, as the outbound list's does.
            let limits = crate::limits::Installation::load(Arc::clone(&database))
                .await
                .map_err(unreadable("the limits"))?;
            let retention = Arc::new(
                crate::retention::Installation::load(Arc::clone(&database))
                    .await
                    .map_err(unreadable("the retention period"))?,
            );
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
            // Follow immediately: registry loading and bringing own databases
            // to form can outlast several administrator refresh intervals.
            let follower = follow(&administrators);
            let groups = Arc::clone(administrators.groups());
            // One bound on readings of what memory does not know, for both.
            let read_backs = crate::resources::read_backs();
            let cursors = storage::cursor::Sealer::from_database(&database)
                .await
                .map_err(unreadable("the key of the listing cursors"))?;
            let private_root = Arc::new(storage::PrivateRoot::new(
                Arc::clone(&database),
                root.as_ref().map(Arc::clone),
                Arc::clone(&self.files),
                &cursors,
            ));
            let registry = Registry::load(
                Arc::clone(&database),
                Arc::clone(&own),
                Arc::clone(&read_backs),
                Arc::clone(&groups),
                Arc::clone(&retention),
                Arc::clone(&private_root),
            )
            .await
            .map_err(unreadable("the Applications"))?;
            let resources = Resources::load(
                Arc::clone(&database),
                vault.as_ref().map(Arc::clone),
                executor,
                current,
                read_backs,
                Arc::clone(&self.files),
                root.as_ref().map(Arc::clone),
                groups,
            )
            .await
            .map_err(unreadable("the Resources and their Grants"))?;
            let outbound = Outbound::load(Arc::clone(&database))
                .await
                .map_err(unreadable("the list of the hosts Applications may call"))?;
            let storage = Arc::new(Storage {
                files: Arc::clone(&self.files),
                open: Arc::new(storage::Open::new(Arc::clone(&self.mentions))),
                cursors,
                root,
                private_root,
            });
            Ok::<_, OpenError>(Loaded {
                follower,
                database,
                vault,
                own,
                registry: Arc::new(registry),
                resources: Arc::new(resources),
                outbound: Arc::new(outbound),
                storage,
                administrators,
                limits: Arc::new(limits),
                retention,
            })
        })
        .await
        .map_err(|_| not_ready(address, start))??;
        // Each own database has its own time limits. Ship outboxes without
        // delaying service once the migration roles have closed.
        loaded.own.bring_to_form().await;
        loaded.own.ship_all();
        Ok(loaded)
    }
}

struct Execution {
    applications: Applications,
    writer: Writer,
    log: Arc<OperationLog>,
    gateway: Arc<PlatformGateway>,
    secrets: Arc<crate::credentials::application::Secrets>,
}

impl<F> Loaded<F> {
    fn activate(
        &self,
        workers: &Workers,
        runner: &runner::Limits,
        outbound_private: PrivateRanges,
        itself: crate::outbound::Itself,
    ) -> Result<Execution, OpenError> {
        let domain = Arc::clone(&itself.domain);
        let app_logs::Started { logs, writer } = app_logs::start(Arc::clone(&self.database));
        let log = Arc::new(OperationLog::new(Arc::clone(&self.database)));
        let network = crate::outbound::wire::Network::new(
            Arc::clone(&self.outbound),
            outbound_private,
            itself,
            crate::outbound::Program::new(Arc::clone(&workers.mentions)),
        );
        let sender = crate::credentials::application::Sender::new(
            Arc::clone(&self.database),
            self.vault.as_ref().map(Arc::clone),
            self.registry.verifier(),
            network,
        );
        let secrets = sender.management();
        let gateway = Arc::new(PlatformGateway::new(
            Arc::clone(&self.resources),
            Arc::clone(&self.storage),
            Arc::clone(&self.own),
            Arc::clone(&log),
            OutboundCalls::new(sender),
            JobSubmission {
                database: Arc::clone(&self.database),
                registry: Arc::downgrade(&self.registry),
            },
            Accounting::new(
                tokio::runtime::Handle::current(),
                Arc::clone(&workers.mentions),
            ),
        ));
        let as_gateway: Arc<dyn Gateway> = Arc::clone(&gateway) as Arc<dyn Gateway>;
        let runner = Arc::new(
            RequestRunner::start(
                runner,
                Arc::clone(self.limits.current()),
                &as_gateway,
                Arc::clone(&workers.mentions),
            )
            .map_err(|e| OpenError::new(None, format!("cannot start the engine threads: {e}")))?,
        );
        // A Version is made only of a bundle that loads, loaded by the runner.
        self.registry
            .use_loader(Arc::clone(&runner) as Arc<dyn crate::load::Loader>);
        Ok(Execution {
            applications: Applications {
                domain,
                registry: Arc::clone(&self.registry),
                resources: Arc::clone(&self.resources),
                runner,
                logs: Arc::new(logs),
            },
            writer,
            log,
            gateway,
            secrets,
        })
    }
}
