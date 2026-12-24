//! Installed services live from a successful bind until the listener stops.
mod startup;

use super::Workers;
use crate::credentials::key::InstallationKey;
use crate::ingress::Installed;
use crate::origin::Scheme;
use crate::platform_db::{self, DatabaseAddress};
use crate::{log, own_tls, server, usage};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// The longest start-up may spend on the platform database: connecting,
/// creating it, bringing its structure up to date, reading what serves.
pub const DATABASE_START_TIMEOUT: Duration = Duration::from_secs(12);
const SERVER_STOP_WAIT: Duration = Duration::from_secs(5);

/// The platform database is not a Postgres of the major version the
/// platform needs: nothing was written to it.
#[derive(serde::Serialize)]
struct PostgresVersionUnsupported<'a> {
    found: &'a str,
    /// The version needed, as text (as it was always written).
    needed: String,
}

impl log::Record for PostgresVersionUnsupported<'_> {
    const EVENT: &'static str = "postgres-version-unsupported";
    const LEVEL: log::Severity = log::Severity::Warn;
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Open(#[from] platform_db::OpenError),
    #[error(transparent)]
    OwnTls(#[from] own_tls::Problem),
    #[error(transparent)]
    Key(#[from] crate::credentials::key::KeyProblem),
    #[error(transparent)]
    Trust(#[from] crate::trust::ConfigError),
    #[error(
        "--stand-in-sign-in is for tests and the local run only: it needs a loopback --listen address, not {0}"
    )]
    StandInNotOnLoopback(SocketAddr),
    #[error("the platform database did not answer in time")]
    DatabaseLate,
    #[error(
        "Cannot load VIBE_GIT_BINDINGS: check private files, HTTPS destinations and Application ids"
    )]
    GitBindings,
    #[error("the OIDC connection cannot be read: {0}")]
    ConnectionUnread(platform_db::DbError),
    #[error(
        "--stand-in-sign-in cannot be switched on: this platform database holds an OIDC connection, and the stand-in cannot be on together with OIDC (it is for tests and the local run only)"
    )]
    StandInWithOidc,
    #[error("cannot listen on {address}: {error}")]
    Listen {
        address: SocketAddr,
        error: std::io::Error,
    },
    #[error("cannot read the listening address: {0}")]
    ListeningAddress(std::io::Error),
}

enum Method {
    StandIn(Option<Arc<crate::user::ProviderGroup<'static>>>),
    Normal,
}

pub struct Login {
    listen: SocketAddr,
    method: Method,
}

impl Login {
    pub fn normal(listen: SocketAddr) -> Self {
        Self {
            listen,
            method: Method::Normal,
        }
    }

    pub fn stand_in(
        listen: SocketAddr,
        administrators_group: Option<&str>,
    ) -> Result<Self, StartError> {
        if !listen.ip().is_loopback() {
            return Err(StartError::StandInNotOnLoopback(listen));
        }
        Ok(Self {
            listen,
            method: Method::StandIn(
                administrators_group.map(|name| Arc::new(crate::user::ProviderGroup::from(name))),
            ),
        })
    }
}

pub struct Certificate {
    pub files: own_tls::Files,
    pub loaded: own_tls::Loaded,
}

pub struct Site<'a> {
    pub address: &'a DatabaseAddress,
    pub domain: Arc<str>,
    pub login: Login,
    pub key: Option<InstallationKey>,
    pub storage_root: Option<crate::storage::Root>,
    pub outbound_private: crate::outbound::PrivateRanges,
    pub outbound_words: &'a [String],
    pub tls: Option<Certificate>,
    pub public_scheme: Scheme,
    pub public_port: Option<u16>,
    pub session_renewal: Duration,
    pub session_lifetime: Duration,
    pub tool_credential_lifetime: Duration,
}

pub struct Installation {
    installed: Arc<Installed>,
    listener: TcpListener,
    tls: Option<server::Tls>,
    watching: tokio::task::JoinSet<()>,
    writer: crate::app_logs::Writer,
    usage_writer: usage::Writer,
    follower: crate::administrators::Follower,
}

impl Installation {
    pub async fn serve(site: Site<'_>, stop: impl Future<Output = ()>) -> Result<(), StartError> {
        let workers = Workers::start()?;

        let Self {
            installed,
            listener,
            tls,
            mut watching,
            // Keep these tasks alive through worker shutdown. Locals drop in reverse order.
            follower: _follower,
            usage_writer: _usage_writer,
            writer: _writer,
        } = match Self::open(site, &workers).await {
            Ok(serving) => serving,
            Err(error) => {
                workers.stop().await;
                if let StartError::Open(failed) = &error
                    && let Some(found) = &failed.unsupported_version
                {
                    log::report(&PostgresVersionUnsupported {
                        found,
                        needed: platform_db::POSTGRES_MAJOR.to_string(),
                    });
                }
                return Err(error);
            }
        };

        {
            let _retention = installed.ingress().registry().start_retention();
            let _scheduler = crate::scheduler::start(Arc::clone(&installed));

            server::serve_until(
                vec![listener],
                Arc::new(crate::hosts::Hosts::new(Arc::clone(&installed))),
                server::Limits::default(),
                tls,
                stop,
            )
            .await;
        }

        installed
            .ingress()
            .registry()
            .stop_git(SERVER_STOP_WAIT)
            .await;
        installed.ingress().stop(SERVER_STOP_WAIT).await;
        watching.shutdown().await;
        workers.stop().await;
        Ok(())
    }

    async fn open(site: Site<'_>, workers: &Workers) -> Result<Self, StartError> {
        site.init_vault()?
            .connect_database()
            .await?
            .load_platform(workers)
            .await?
            .load_credentials()
            .await?
            .configure_tls()?
            .bind_listener()
            .await?
            .configure_oidc()?
            .activate()
    }
}
