use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::executor::{self, Level, Levels, Password, Source, Target};

use super::{Checked, check};

/// Where a Resource's database is and its logins, as the Platform
/// administrator gave them: the read login, and optionally the write login
/// and the structure login. Never printed: its `Debug` shows nothing.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    host: String,
    pub(super) port: u16,
    database: String,
    pub(super) read: Login,
    /// Absent in what was stored before write logins existed.
    #[serde(default)]
    pub(super) write: Option<Login>,
    /// The login the Structure puller prefers (blackbox/CONTRACT.md, "The
    /// structure login"). Absent in what was stored before it existed.
    #[serde(default)]
    pub(super) structure: Option<Login>,
}

/// A login to a shared database. Never printed: it has no `Debug` of its
/// own, and the [`Connection`] that holds it shows nothing.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Login {
    pub(super) role: String,
    password: String,
}

impl Login {
    pub fn new(role: String, password: String) -> Self {
        Self { role, password }
    }

    /// The role's name, where a check needs it.
    pub fn role(&self) -> &str {
        &self.role
    }

    /// The password, where a check connects with it. Never printed.
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connection(<hidden>)")
    }
}

impl Connection {
    /// Checks the logins this connection gives, or only `only` of them.
    pub async fn check_logins(&self, only: &[check::Which]) -> Checked {
        check::check(self, only).await
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn read_login(&self) -> &Login {
        &self.read
    }

    pub fn write_login(&self) -> Option<&Login> {
        self.write.as_ref()
    }

    pub fn structure_login(&self) -> Option<&Login> {
        self.structure.as_ref()
    }

    /// Which logins it gives, in the order read, write, structure.
    pub fn logins(&self) -> Vec<check::Which> {
        let mut logins = vec![check::Which::Read];
        if self.write.is_some() {
            logins.push(check::Which::Write);
        }
        if self.structure.is_some() {
            logins.push(check::Which::Structure);
        }
        logins
    }

    pub fn new(
        host: String,
        port: u16,
        database: String,
        read: Login,
        write: Option<Login>,
        structure: Option<Login>,
    ) -> Self {
        Self {
            host,
            port,
            database,
            read,
            write,
            structure,
        }
    }

    /// The pools of `resource`: the read login's, and the write login's and
    /// the structure login's if there are, each with `limits`.
    pub(super) fn into_pools(self, resource: &str, limits: &executor::Limits) -> Pools {
        let target = |login: Login, host: String, database: String| {
            Target::new(
                host,
                self.port,
                database,
                login.role,
                Password::new(login.password),
            )
        };
        let write = self.write.map(|login| {
            // Copied: each pool owns its target, and this is done once, as
            // the Resource is registered or loaded.
            let target = target(login, self.host.clone(), self.database.clone());
            let source = Source::Resource(resource.to_owned());
            Arc::new(executor::Pool::new(
                source,
                Levels::Only(Level::Write),
                target,
                limits.clone(),
            ))
        });
        let structure = self.structure.map(|login| {
            // Copied, as the write login's target is.
            let target = target(login, self.host.clone(), self.database.clone());
            let source = Source::Resource(resource.to_owned());
            Arc::new(executor::Pool::new(
                source,
                Levels::Only(Level::Read),
                target,
                limits.clone(),
            ))
        });
        let read = target(self.read, self.host, self.database);
        Pools {
            read: Arc::new(executor::Pool::new(
                Source::Resource(resource.to_owned()),
                Levels::Only(Level::Read),
                read,
                limits.clone(),
            )),
            write,
            structure,
        }
    }
}

/// A Resource's pools, one per login. Their `Debug` names the Resource
/// and the level only. Each is shared: an operation holds the pool it was
/// sent with to its end, so that the logins can be replaced under it and
/// the old pool closes when its last operation lets it go.
#[derive(Debug)]
pub(super) struct Pools {
    pub(super) read: Arc<executor::Pool>,
    pub(super) write: Option<Arc<executor::Pool>>,
    /// The structure login's, which reads in read-only transactions only.
    pub(super) structure: Option<Arc<executor::Pool>>,
}

/// The pools of a served Resource, shared with the operations that take
/// them.
pub(super) struct HeldPools {
    pub(super) read: Arc<executor::Pool>,
    pub(super) write: Option<Arc<executor::Pool>>,
    pub(super) structure: Option<Arc<executor::Pool>>,
}

/// The stored form of a [`Connection`] (and of a Storage Resource's
/// location): the one place that writes and reads it.
///
/// A connection is the sealed form of crate::credentials::seal (`1 || nonce ||
/// ciphertext || tag`), sealed under the key of its use with the Resource's
/// id and name as the associated data (crate::credentials). The form of
/// before this ticket is the connection as JSON, which begins with `{`; it
/// is told from the sealed form without a key and is never used, only
/// sealed at the first start with the key.
///
/// A Storage Resource's location is not a credential: it is stored as
/// before, as JSON.
pub(super) mod sealed {
    use super::Connection;
    use crate::credentials::{Vault, resource_connection_bound};

    /// `connection` sealed for the Resource `id`, whose name is `name`.
    pub(in crate::resources) fn seal(
        connection: &Connection,
        vault: &Vault,
        id: i64,
        name: &str,
    ) -> Option<Vec<u8>> {
        let plain = serde_json::to_vec(connection).ok()?;
        let bound = resource_connection_bound(id, name);
        vault.resource_sealer().seal_bytes(plain, &bound)
    }

    /// What `stored` holds, sealed for the Resource `id`, whose name is
    /// `name`; `None` if it does not open. The reason is not given, as it
    /// could quote what is stored.
    pub(in crate::resources) fn open(
        stored: &[u8],
        vault: &Vault,
        id: i64,
        name: &str,
    ) -> Option<Connection> {
        let bound = resource_connection_bound(id, name);
        let opened = vault.resource_sealer().open_bytes(stored, &bound)?;
        serde_json::from_slice(&opened).ok()
    }

    /// A Storage Resource's location, kept as before.
    pub(in crate::resources) fn seal_location(
        location: &crate::storage::Location,
    ) -> Option<Vec<u8>> {
        serde_json::to_vec(location).ok()
    }

    pub(in crate::resources) fn open_location(stored: &[u8]) -> Option<crate::storage::Location> {
        serde_json::from_slice(stored).ok()
    }
}
