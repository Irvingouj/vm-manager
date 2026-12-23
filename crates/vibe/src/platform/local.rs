//! The project's execution services. Only a private Postgres launch can
//! supply the address, and each rebuild borrows authority for that pool.

use std::sync::Arc;
use std::time::Duration;

use super::{Inputs, Workers, not_ready};
use crate::ingress::Ingress;
use crate::limits::LimitSet;
use crate::outbound::{Entry, Itself, ListOf, PrivateRanges};
use crate::platform_db::{DbError, OpenError, PoolLimits, project};
use crate::registry::ProjectVersions;
use crate::resources::StandIns;

pub(crate) const LOCAL_DOMAIN: &str = "localhost";
pub(crate) const DRAIN_WAIT: Duration = Duration::from_secs(10);
const PLATFORM_WAIT: Duration = Duration::from_secs(60);

pub(crate) struct LocalSettings {
    pub pool: usize,
    pub runner: crate::runner::Limits,
    pub root: Option<crate::storage::Root>,
    pub vault: Arc<crate::credentials::Vault>,
    pub private: PrivateRanges,
    pub hosts: Vec<String>,
    pub limits: LimitSet,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LocalError {
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error(transparent)]
    Project(#[from] DbError),
    #[error("cannot remove {0} from the local list of outbound hosts")]
    Remove(String),
    #[error("cannot add the project's outbound hosts")]
    Add,
}

pub(crate) struct Local {
    project: project::Project,
    workers: Workers,
    writer: crate::app_logs::Writer,
    limits: Arc<crate::limits::Installation>,
    resources: Arc<crate::resources::Resources>,
    pub own: Arc<crate::own_db::OwnDatabases>,
    pub storage: Arc<crate::storage::Storage>,
    pub log: Arc<crate::oplog::OperationLog>,
    pub gateway: Arc<crate::gateway::PlatformGateway>,
    pub ingress: Ingress,
}

impl Local {
    pub(crate) async fn open(
        address: &project::Address,
        settings: LocalSettings,
    ) -> Result<Self, LocalError> {
        let workers = Workers::start()?;
        let files = Arc::clone(&workers.files);
        let opened = Self::assemble(address, settings, workers).await;
        if opened.is_err() {
            files.stop(crate::storage::files::STOP_WAIT).await;
        }
        opened
    }

    async fn assemble(
        address: &project::Address,
        settings: LocalSettings,
        workers: Workers,
    ) -> Result<Self, LocalError> {
        let pool = PoolLimits {
            size: settings.pool,
            ..PoolLimits::default()
        };
        let project = tokio::time::timeout(PLATFORM_WAIT, address.open(&pool))
            .await
            .map_err(|_| not_ready(address.database(), PLATFORM_WAIT))??;
        let loaded = workers
            .load(
                Inputs {
                    address: address.database(),
                    database: Arc::clone(project.database()),
                    vault: Some(settings.vault),
                    root: settings.root,
                    executor: crate::executor::Limits {
                        size: 2,
                        ..crate::executor::Limits::default()
                    },
                    start: PLATFORM_WAIT,
                },
                |_| (),
            )
            .await?;
        loaded
            .limits
            .hold_for_local_run(&project, settings.limits)?;
        replace_hosts(&loaded.outbound, &settings.hosts).await?;
        let execution = loaded.activate(
            &workers,
            &settings.runner,
            settings.private,
            Itself {
                domain: Arc::from(LOCAL_DOMAIN),
                list: ListOf::LocalRun,
            },
        )?;
        let ingress = Ingress::local(execution.applications, &project)?;
        let super::Execution {
            writer,
            log,
            gateway,
            ..
        } = execution;
        Ok(Self {
            project,
            workers,
            writer,
            limits: loaded.limits,
            resources: loaded.resources,
            own: loaded.own,
            storage: loaded.storage,
            log,
            gateway,
            ingress,
        })
    }

    pub(crate) fn database(&self) -> &Arc<crate::platform_db::PlatformDatabase> {
        self.project.database()
    }

    pub(crate) fn stand_ins(&self) -> Result<StandIns<'_>, DbError> {
        self.resources.stand_ins(&self.project)
    }

    pub(crate) fn versions(&self) -> Result<ProjectVersions<'_>, DbError> {
        self.ingress.registry().project_versions(&self.project)
    }

    pub(crate) fn apply_limits(&self, set: LimitSet) -> Result<(), DbError> {
        self.limits.hold_for_local_run(&self.project, set)
    }

    /// Finish queued records before the caller stops the private Postgres.
    pub(crate) async fn close(self) {
        self.ingress.stop(DRAIN_WAIT).await;
        self.gateway.drain(DRAIN_WAIT).await;
        self.workers.stop().await;
        if let Some(logs) = Arc::into_inner(self.ingress.into_logs()) {
            self.writer.finish(logs, DRAIN_WAIT).await;
        }
    }
}

/// The file is the entire list, including when the project removed a host.
async fn replace_hosts(
    outbound: &Arc<crate::outbound::Outbound>,
    hosts: &[String],
) -> Result<(), LocalError> {
    let entries: Vec<_> = hosts
        .iter()
        .filter_map(|host| Entry::parse(host).ok())
        .collect();
    let wanted: std::collections::BTreeSet<_> = entries.iter().map(Entry::text).collect();
    for kept in outbound.entries() {
        if !wanted.contains(kept.host())
            && let Ok(entry) = Entry::parse(kept.host())
        {
            outbound
                .remove(&entry)
                .await
                .map_err(|_| LocalError::Remove(kept.host().to_owned()))?;
        }
    }
    for entry in entries {
        outbound
            .add(&entry, "local")
            .await
            .map_err(|_| LocalError::Add)?;
    }
    Ok(())
}
