//! Each startup step consumes the preceding step's resources.
use super::{Certificate, DATABASE_START_TIMEOUT, Installation, Method, Site, StartError};
use crate::api::{Api, Authentication, Signing};
use crate::credentials::Vault;
use crate::ingress::Installed;
use crate::oidc::{Oidc, OidcParts, connection};
use crate::origin::{Public, Scheme};
use crate::platform::{Inputs, Loaded, Workers, not_ready};
use crate::platform_db::{PlatformDatabase, PoolLimits};
use crate::tool_credentials::{ToolCredentials, Unchecked};
use crate::{log, own_tls, server, usage};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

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

pub(super) struct VaultConfigured<'a> {
    site: Site<'a>,
    vault: Option<Arc<Vault>>,
}

pub(super) struct DatabaseConnected<'a> {
    site: Site<'a>,
    inputs: Inputs<'a>,
}

pub(super) struct LoadedSite<'a> {
    site: Site<'a>,
    workers: &'a Workers,
    loaded: Loaded<crate::administrators::Follower>,
}

struct Services<'a> {
    workers: &'a Workers,
    loaded: Loaded<crate::administrators::Follower>,
    credentials: Arc<ToolCredentials>,
}

pub(super) struct CredentialsReady<'a> {
    site: Site<'a>,
    services: Services<'a>,
    stored: Option<connection::Stored>,
}

pub(super) struct TlsConfigured<'a> {
    credentials: CredentialsReady<'a>,
    tls: Option<server::Tls>,
    watching: tokio::task::JoinSet<()>,
}

struct Endpoint {
    listener: TcpListener,
    address: SocketAddr,
    public: Public,
    tls: Option<server::Tls>,
    watching: tokio::task::JoinSet<()>,
}

pub(super) struct Bound<'a> {
    credentials: CredentialsReady<'a>,
    endpoint: Endpoint,
}

pub(super) struct Ready<'a> {
    services: Services<'a>,
    endpoint: Endpoint,
    method: Authentication,
    domain: Arc<str>,
    outbound_private: crate::outbound::PrivateRanges,
    outbound_words: &'a [String],
}

impl<'a> Site<'a> {
    pub(super) fn init_vault(self) -> Result<VaultConfigured<'a>, StartError> {
        let vault = self
            .key
            .as_ref()
            .map(|key| Vault::new(key).map(Arc::new))
            .transpose()?;
        Ok(VaultConfigured { site: self, vault })
    }
}

impl<'a> VaultConfigured<'a> {
    pub(super) async fn connect_database(self) -> Result<DatabaseConnected<'a>, StartError> {
        let Self { mut site, vault } = self;
        let database = Arc::new(
            tokio::time::timeout(
                DATABASE_START_TIMEOUT,
                PlatformDatabase::open(site.address, &PoolLimits::default()),
            )
            .await
            .map_err(|_| not_ready(site.address, DATABASE_START_TIMEOUT))??,
        );
        let inputs = Inputs {
            address: site.address,
            database,
            vault,
            root: site.storage_root.take(),
            executor: crate::executor::Limits::default(),
            start: DATABASE_START_TIMEOUT,
        };
        Ok(DatabaseConnected { site, inputs })
    }
}

impl<'a> DatabaseConnected<'a> {
    pub(super) async fn load_platform(
        self,
        workers: &'a Workers,
    ) -> Result<LoadedSite<'a>, StartError> {
        let loaded = workers
            .load(self.inputs, crate::administrators::Administrators::follow)
            .await?;
        loaded.own.close_pending_logins().await.map_err(|error| {
            crate::platform_db::OpenError::of(
                &error,
                format!("cannot close the logins of retiring own databases: {error}"),
            )
        })?;
        Ok(LoadedSite {
            site: self.site,
            workers,
            loaded,
        })
    }
}

impl<'a> LoadedSite<'a> {
    pub(super) async fn load_credentials(self) -> Result<CredentialsReady<'a>, StartError> {
        let Self {
            site,
            workers,
            loaded,
        } = self;
        let stand_in = matches!(site.login.method, Method::StandIn(_));
        let stored =
            tokio::time::timeout(DATABASE_START_TIMEOUT, connection::read(&loaded.database))
                .await
                .map_err(|_| StartError::DatabaseLate)?
                .map_err(StartError::ConnectionUnread)?;
        if stand_in && stored.is_some() {
            return Err(StartError::StandInWithOidc);
        }
        use crate::hosted_git::external::Network;
        let network = if stand_in {
            Network::StandIn
        } else {
            Network::Installation
        };
        tokio::time::timeout(
            DATABASE_START_TIMEOUT,
            loaded
                .registry
                .configure_git(network, loaded.vault.as_deref()),
        )
        .await
        .map_err(|_| StartError::DatabaseLate)?
        .map_err(|_| StartError::GitBindings)?;
        let credentials = Arc::new(ToolCredentials::new(
            Arc::clone(&loaded.database),
            site.tool_credential_lifetime,
            site.session_renewal,
            if stand_in {
                Unchecked::Taken
            } else {
                Unchecked::Refused
            },
        ));
        Ok(CredentialsReady {
            site,
            services: Services {
                workers,
                loaded,
                credentials,
            },
            stored,
        })
    }
}

impl<'a> CredentialsReady<'a> {
    pub(super) fn configure_tls(mut self) -> Result<TlsConfigured<'a>, StartError> {
        let site = &mut self.site;
        // The pair in use, the configuration built on it once, and the task
        // that looks at the files, owned here.
        let mut watching = tokio::task::JoinSet::new();
        let tls = match site.tls.take() {
            None => None,
            Some(Certificate { files, loaded }) => {
                let in_use = own_tls::InUse::new(&loaded);
                let config = own_tls::server_config(&in_use)?;
                watching.spawn(own_tls::watch(
                    files,
                    Arc::clone(&site.domain),
                    in_use,
                    loaded.digest(),
                ));
                Some(server::Tls {
                    acceptor: tokio_rustls::TlsAcceptor::from(config),
                    handshake: own_tls::HANDSHAKE_LIMIT,
                })
            }
        };
        Ok(TlsConfigured {
            credentials: self,
            tls,
            watching,
        })
    }
}

impl<'a> TlsConfigured<'a> {
    pub(super) async fn bind_listener(self) -> Result<Bound<'a>, StartError> {
        let Self {
            credentials,
            tls,
            watching,
        } = self;
        let site = &credentials.site;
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
        Ok(Bound {
            credentials,
            endpoint: Endpoint {
                listener,
                address,
                public,
                tls,
                watching,
            },
        })
    }
}

impl<'a> Bound<'a> {
    pub(super) fn configure_oidc(self) -> Result<Ready<'a>, StartError> {
        let CredentialsReady {
            site,
            services,
            stored,
        } = self.credentials;
        let endpoint = self.endpoint;
        let loaded = &services.loaded;
        let oidc = match site
            .key
            .as_ref()
            .filter(|_| matches!(site.login.method, Method::Normal))
        {
            Some(key) => Some(Arc::new(Oidc::new(
                key,
                OidcParts {
                    database: Arc::clone(&loaded.database),
                    credentials: Arc::clone(&services.credentials),
                    registry: Arc::clone(&loaded.registry),
                    administrators: Arc::clone(&loaded.administrators),
                    resources: Arc::clone(&loaded.resources),
                    domain: Arc::clone(&site.domain),
                    public: endpoint.public,
                    renewal: site.session_renewal,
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
        Ok(Ready {
            services,
            endpoint,
            method,
            domain: site.domain,
            outbound_private: site.outbound_private,
            outbound_words: site.outbound_words,
        })
    }
}

impl Ready<'_> {
    pub(super) fn activate(self) -> Result<Installation, StartError> {
        let Services {
            workers,
            loaded,
            credentials,
        } = self.services;
        let endpoint = self.endpoint;
        // Start execution last. There are no fallible steps after this point.
        let execution = loaded.activate(
            workers,
            &crate::runner::Limits::default(),
            self.outbound_private,
            crate::outbound::Itself {
                domain: Arc::clone(&self.domain),
                list: crate::outbound::ListOf::Installation,
            },
        )?;
        let usage::Started {
            usage,
            writer: usage_writer,
        } = usage::start(Arc::clone(&loaded.database));
        let method = self.method;
        let stand_in = method.stand_in();
        let connected = method.oidc().is_some_and(|o| o.connected().is_some());
        let sign_in_kind = match (connected, stand_in) {
            (true, _) => SignInKind::Oidc,
            (false, true) => SignInKind::StandIn,
            (false, false) => SignInKind::None,
        };
        let serving = loaded.registry.serving_names();
        log::report(&Listening {
            address: endpoint.address.to_string(),
            domain: &self.domain,
            applications: serving.iter().map(AsRef::as_ref).collect(),
            stand_in_sign_in: stand_in,
            sign_in: sign_in_kind,
            tls: endpoint.tls.is_some(),
            outbound_private: self.outbound_words,
        });
        let api = Api::new(
            loaded.registry,
            loaded.resources,
            loaded.outbound,
            execution.secrets,
            loaded.limits,
            loaded.retention,
            loaded.storage,
            execution.log,
            Arc::clone(&execution.applications.logs),
            credentials,
            self.domain,
            Signing {
                method,
                administrators: loaded.administrators,
                database: loaded.database,
                public: endpoint.public,
                everyone_write_page: crate::dashboard::everyone_write_page,
            },
        );
        Ok(Installation {
            installed: Arc::new(Installed::new(
                execution.applications,
                api,
                endpoint.public,
                usage,
            )),
            listener: endpoint.listener,
            tls: endpoint.tls,
            watching: endpoint.watching,
            writer: execution.writer,
            usage_writer,
            follower: loaded.follower,
        })
    }
}
