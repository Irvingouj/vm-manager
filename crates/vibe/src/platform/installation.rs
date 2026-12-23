//! Installed services live from a successful bind until the listener stops.
use super::{Workers, not_ready};
use crate::api::{Api, Authentication, Signing};
use crate::credentials::{Vault, key::InstallationKey};
use crate::ingress::Installed;
use crate::oidc::{Oidc, OidcParts, connection};
use crate::origin::{Public, Scheme};
use crate::platform_db::{self, DatabaseAddress, PlatformDatabase, PoolLimits};
use crate::tool_credentials::{ToolCredentials, Unchecked};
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

/// The OIDC connection kept in the platform database cannot be opened with
/// this installation's key (or with none).
#[derive(serde::Serialize)]
struct OidcConnectionUnusable {
    reason: Unusable,
    message: &'static str,
}

impl log::Record for OidcConnectionUnusable {
    const EVENT: &'static str = "oidc-connection-unusable";
    const LEVEL: log::Severity = log::Severity::Warn;
}

/// Why the OIDC connection kept cannot be used.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Unusable {
    /// The program has no installation's key.
    NoSecretKey,
    /// It was sealed under another key.
    AnotherSecretKey,
}

/// The program serves: where, for which domain, the Applications it serves
/// at start, and how a request is signed in.
#[derive(serde::Serialize)]
struct Listening<'a> {
    address: String,
    domain: &'a str,
    applications: Vec<&'a str>,
    // A wire shape: the record's member is a bool, as it was always
    // written.
    stand_in_sign_in: bool,
    sign_in: SignInKind,
    tls: bool,
    outbound_private: &'a [String],
}

impl log::Record for Listening<'_> {
    const EVENT: &'static str = "listening";
    const LEVEL: log::Severity = log::Severity::Info;
}

/// How a request is signed in, as `listening` says it.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum SignInKind {
    Oidc,
    StandIn,
    None,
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
        let serving = match Self::open(site, &workers).await {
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
        let Self {
            installed,
            listener,
            tls,
            mut watching,
            writer,
            usage_writer,
            follower,
        } = serving;
        let scheduler = crate::scheduler::start(Arc::clone(&installed));
        server::serve_until(
            vec![listener],
            Arc::new(crate::hosts::Hosts::new(Arc::clone(&installed))),
            server::Limits::default(),
            tls,
            stop,
        )
        .await;
        drop(scheduler);
        installed.ingress().stop(SERVER_STOP_WAIT).await;
        watching.shutdown().await;
        workers.stop().await;
        drop(writer);
        drop(usage_writer);
        drop(follower);
        Ok(())
    }

    async fn open(site: Site<'_>, workers: &Workers) -> Result<Self, StartError> {
        let vault = site
            .key
            .as_ref()
            .map(|key| Vault::new(key).map(Arc::new))
            .transpose()?;
        let database = Arc::new(
            tokio::time::timeout(
                DATABASE_START_TIMEOUT,
                PlatformDatabase::open(site.address, &PoolLimits::default()),
            )
            .await
            .map_err(|_| not_ready(site.address, DATABASE_START_TIMEOUT))??,
        );
        let loaded = workers
            .load(
                super::Inputs {
                    address: site.address,
                    database: Arc::clone(&database),
                    vault,
                    root: site.storage_root,
                    executor: crate::executor::Limits::default(),
                    start: DATABASE_START_TIMEOUT,
                },
                crate::administrators::Administrators::follow,
            )
            .await?;
        let stand_in = matches!(site.login.method, Method::StandIn(_));
        let stored = tokio::time::timeout(DATABASE_START_TIMEOUT, connection::read(&database))
            .await
            .map_err(|_| StartError::DatabaseLate)?
            .map_err(StartError::ConnectionUnread)?;
        if stand_in && stored.is_some() {
            return Err(StartError::StandInWithOidc);
        }
        let renewal = site.session_renewal;
        let credentials = Arc::new(ToolCredentials::new(
            Arc::clone(&database),
            site.tool_credential_lifetime,
            renewal,
            if stand_in {
                Unchecked::Taken
            } else {
                Unchecked::Refused
            },
        ));
        let domain = site.domain;
        // The pair in use, the configuration built on it once, and the task
        // that looks at the files, owned here.
        let mut watching = tokio::task::JoinSet::new();
        let tls = match site.tls {
            None => None,
            Some(Certificate { files, loaded }) => {
                let in_use = own_tls::InUse::new(&loaded);
                let config = own_tls::server_config(&in_use)?;
                watching.spawn(own_tls::watch(
                    files,
                    Arc::clone(&domain),
                    in_use,
                    loaded.digest(),
                ));
                Some(server::Tls {
                    acceptor: tokio_rustls::TlsAcceptor::from(config),
                    handshake: own_tls::HANDSHAKE_LIMIT,
                })
            }
        };
        let serves_tls = tls.is_some();
        let listener = TcpListener::bind(site.login.listen)
            .await
            .map_err(|error| StartError::Listen {
                address: site.login.listen,
                error,
            })?;
        let address = listener
            .local_addr()
            .map_err(StartError::ListeningAddress)?;
        let public = Public::new(
            site.public_scheme,
            site.public_port.unwrap_or(match site.public_scheme {
                Scheme::Https => 443,
                Scheme::Http => address.port(),
            }),
        );
        let oidc = match site.key.as_ref().filter(|_| !stand_in) {
            Some(key) => Some(Arc::new(Oidc::new(
                key,
                OidcParts {
                    database: Arc::clone(&database),
                    credentials: Arc::clone(&credentials),
                    registry: Arc::clone(&loaded.registry),
                    administrators: Arc::clone(&loaded.administrators),
                    resources: Arc::clone(&loaded.resources),
                    domain: Arc::clone(&domain),
                    public,
                    renewal,
                    lifetime: site.session_lifetime,
                },
            )?)),
            None => None,
        };
        if let Some(stored) = &stored {
            let unusable = match &oidc {
                None => Some(Unusable::NoSecretKey),
                Some(oidc) if !oidc.take_stored(stored)? => Some(Unusable::AnotherSecretKey),
                Some(_) => None,
            };
            if let Some(reason) = unusable {
                log::report(&OidcConnectionUnusable {
                    reason,
                    message: "the OIDC connection in the platform database cannot be used with this installation's key: connect OIDC again (vibe setup, then vibe admin connect-oidc)",
                });
            }
        }
        let method = match site.login.method {
            Method::StandIn(group) => Authentication::StandIn { group },
            Method::Normal => oidc.map_or(Authentication::NoKey, Authentication::Oidc),
        };
        // Start execution last. There are no fallible steps after this point.
        let execution = loaded.activate(
            workers,
            &crate::runner::Limits::default(),
            site.outbound_private,
            crate::outbound::Itself {
                domain: Arc::clone(&domain),
                list: crate::outbound::ListOf::Installation,
            },
        )?;
        let usage::Started {
            usage,
            writer: usage_writer,
        } = usage::start(Arc::clone(&database));
        let connected = method.oidc().is_some_and(|o| o.connected().is_some());
        let sign_in_kind = match (connected, stand_in) {
            (true, _) => SignInKind::Oidc,
            (false, true) => SignInKind::StandIn,
            (false, false) => SignInKind::None,
        };
        let serving = loaded.registry.serving_names();
        log::report(&Listening {
            address: address.to_string(),
            domain: &domain,
            applications: serving.iter().map(AsRef::as_ref).collect(),
            stand_in_sign_in: stand_in,
            sign_in: sign_in_kind,
            tls: serves_tls,
            outbound_private: site.outbound_words,
        });
        let api = Api::new(
            loaded.registry,
            loaded.resources,
            loaded.outbound,
            execution.secrets,
            loaded.limits,
            loaded.storage,
            execution.log,
            Arc::clone(&execution.applications.logs),
            credentials,
            domain,
            Signing {
                method,
                administrators: loaded.administrators,
                database,
                public,
                everyone_write_page: crate::dashboard::everyone_write_page,
            },
        );
        Ok(Self {
            installed: Arc::new(Installed::new(execution.applications, api, public, usage)),
            listener,
            tls,
            watching,
            writer: execution.writer,
            usage_writer,
            follower: loaded.follower,
        })
    }
}
