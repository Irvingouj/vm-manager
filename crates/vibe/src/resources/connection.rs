use std::sync::Arc;

use authz::AccessLevel;
use serde::{Deserialize, Serialize};

use crate::credentials::{NotServed, Vault};
use crate::executor::{self, Level, Levels, Password, Source, Target};
use crate::outbound::target::MOST_HOST_BYTES;

use super::{Checked, check};

/// Where a Resource's database is and its logins, as the Platform
/// administrator gave them: the read login, and optionally the write login
/// and the structure login. Never printed: its `Debug` shows nothing.
#[derive(Clone, Serialize, Deserialize)]
pub struct Connection {
    host: DatabaseHost,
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

/// What the program can serve from a database Resource's row. A login
/// check also depends on this state when the Resource needs a whole repair.
pub(super) enum ConnectionState<C = Connection> {
    Served(C),
    Unserved(NotServed),
}

impl ConnectionState {
    pub(super) fn read(
        stored: &[u8],
        vault: Option<&Vault>,
        id: i64,
        name: &crate::resource_name::ResourceName,
    ) -> Self {
        let Some(vault) = vault else {
            return Self::Unserved(NotServed::NoSecretKey);
        };
        // A legacy clear value can only be sealed at startup or replaced
        // in full. It must never supply a login.
        if !crate::credentials::seal::is_sealed(stored) {
            return Self::Unserved(NotServed::NotSealed);
        }
        match sealed::open(stored, vault, id, name) {
            Some(connection) => Self::Served(connection),
            None => Self::Unserved(NotServed::DoesNotOpen),
        }
    }

    pub(super) fn as_ref(&self) -> ConnectionState<&Connection> {
        match self {
            Self::Served(connection) => ConnectionState::Served(connection),
            Self::Unserved(problem) => ConnectionState::Unserved(*problem),
        }
    }
}

impl ConnectionState<&Connection> {
    pub(super) fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Served(a), Self::Served(b)) => a.same(b),
            (Self::Unserved(a), Self::Unserved(b)) => a == b,
            (Self::Served(_), Self::Unserved(_)) | (Self::Unserved(_), Self::Served(_)) => false,
        }
    }
}

/// The host of a shared database, as a Platform administrator gives it: 1 to
/// [`MOST_HOST_BYTES`] bytes with no NUL (a name or an address, as the
/// database is reached; the outbound list's rules of an entry do not apply
/// to it). Made only by [`DatabaseHost::new`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct DatabaseHost(String);

/// A text that is no database's host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a database's host is 1 to {MOST_HOST_BYTES} bytes, with no NUL")]
pub struct NotADatabaseHost;

impl DatabaseHost {
    pub fn new(text: &str) -> Result<Self, NotADatabaseHost> {
        Self::from_owned(text.to_owned())
    }

    pub fn from_owned(text: String) -> Result<Self, NotADatabaseHost> {
        if text.is_empty() || text.len() > MOST_HOST_BYTES || text.contains('\0') {
            Err(NotADatabaseHost)
        } else {
            Ok(Self(text))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl AsRef<str> for DatabaseHost {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for DatabaseHost {
    type Error = NotADatabaseHost;

    fn try_from(text: String) -> Result<Self, NotADatabaseHost> {
        Self::from_owned(text)
    }
}

/// A login to a shared database. Never printed: it has no `Debug` of its own,
/// and the [`Connection`] that holds it shows nothing. Its password is a
/// [`Password`] (a hidden text), stored as the text it is (it is sealed whole
/// in the platform database).
#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    pub(super) role: String,
    #[serde(serialize_with = "store_password")]
    password: Password,
}

/// A login's password is written where the login is sealed: through its
/// `sealed_form`, the named place.
fn store_password<S: serde::Serializer>(
    password: &Password,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&password.sealed_form(), serializer)
}

impl Login {
    pub fn new(role: String, password: String) -> Self {
        Self {
            role,
            password: Password::new(password),
        }
    }

    /// A login whose password is already held as a secret (read from a body).
    pub fn of(role: String, password: crate::hidden::HiddenText) -> Self {
        Self {
            role,
            password: Password::from_hidden(password),
        }
    }

    /// Whether the two are the same login: the password in constant time.
    pub fn same(&self, other: &Self) -> bool {
        self.role == other.role && self.password.same(&other.password)
    }

    /// The role's name, where a check needs it.
    pub fn role(&self) -> &str {
        &self.role
    }

    /// The password, where a check connects with it. Never printed.
    pub fn password(&self) -> &str {
        self.password.expose()
    }
}

/// Whether two optional logins are the same.
fn same_login(a: Option<&Login>, b: Option<&Login>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (None, None) => true,
        _ => false,
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connection(<hidden>)")
    }
}

impl Connection {
    /// Whether the two are the same connection: the passwords compared in
    /// constant time (a `Connection` has no `==`).
    pub fn same(&self, other: &Self) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.database == other.database
            && self.read.same(&other.read)
            && same_login(self.write.as_ref(), other.write.as_ref())
            && same_login(self.structure.as_ref(), other.structure.as_ref())
    }

    /// Checks the logins this connection gives, or only `only` of them.
    pub async fn check_logins(&self, only: &[AccessLevel]) -> Checked {
        check::check(self, only).await
    }

    pub(crate) fn database_host(&self) -> &DatabaseHost {
        &self.host
    }

    pub fn host(&self) -> &str {
        self.host.as_str()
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
    pub fn logins(&self) -> Vec<AccessLevel> {
        let mut logins = vec![AccessLevel::Read];
        if self.write.is_some() {
            logins.push(AccessLevel::Write);
        }
        if self.structure.is_some() {
            logins.push(AccessLevel::Structure);
        }
        logins
    }

    pub fn new(
        host: DatabaseHost,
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
    pub(super) fn into_pools(
        self,
        resource: &crate::resource_name::ResourceName,
        limits: &executor::Limits,
        current: &Arc<crate::limits::Current>,
    ) -> Pools {
        let target = |login: Login, host: DatabaseHost, database: String| {
            Target::new(
                host.into_string(),
                self.port,
                database,
                login.role,
                login.password,
            )
        };
        let write = self.write.map(|login| {
            // Copied: each pool owns its target, and this is done once, as
            // the Resource is registered or loaded.
            let target = target(login, self.host.clone(), self.database.clone());
            let source = Source::Resource(resource.clone());
            Arc::new(executor::Pool::new(
                source,
                Levels::Only(Level::Write),
                target,
                limits.clone(),
                Arc::clone(current),
            ))
        });
        let structure = self.structure.map(|login| {
            // Copied, as the write login's target is.
            let target = target(login, self.host.clone(), self.database.clone());
            let source = Source::Resource(resource.clone());
            Arc::new(executor::Pool::new(
                source,
                Levels::Only(Level::Read),
                target,
                limits.clone(),
                Arc::clone(current),
            ))
        });
        let read = target(self.read, self.host, self.database);
        Pools {
            read: Arc::new(executor::Pool::new(
                Source::Resource(resource.clone()),
                Levels::Only(Level::Read),
                read,
                limits.clone(),
                Arc::clone(current),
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
        name: &crate::resource_name::ResourceName,
    ) -> Option<Vec<u8>> {
        let plain = serde_json::to_vec(connection).ok()?;
        let bound = resource_connection_bound(id, name.as_str());
        vault.resource_sealer().seal_bytes(plain, &bound)
    }

    /// What `stored` holds, sealed for the Resource `id`, whose name is
    /// `name`; `None` if it does not open. The reason is not given, as it
    /// could quote what is stored.
    pub(in crate::resources) fn open(
        stored: &[u8],
        vault: &Vault,
        id: i64,
        name: &crate::resource_name::ResourceName,
    ) -> Option<Connection> {
        let bound = resource_connection_bound(id, name.as_str());
        let opened = vault.resource_sealer().open_bytes(stored, &bound)?;
        crate::open::read(&opened).ok()
    }

    /// A Storage Resource's location, kept as before.
    pub(in crate::resources) fn seal_location(
        location: &crate::storage::Location,
    ) -> Option<Vec<u8>> {
        serde_json::to_vec(location).ok()
    }

    pub(in crate::resources) fn open_location(stored: &[u8]) -> Option<crate::storage::Location> {
        crate::open::read(stored).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_host_is_1_to_253_bytes_with_no_nul_and_serde_takes_the_same_rule() {
        let longest = "h".repeat(253);
        for text in [
            "db",
            "db.example",
            "10.0.0.5",
            "[::1]",
            "::1",
            "名",
            &longest,
        ] {
            assert_eq!(
                DatabaseHost::new(text).map(DatabaseHost::into_string),
                Ok(text.to_owned()),
                "{text}"
            );
        }
        let too_long = "h".repeat(254);
        for text in ["", "a\0b", &too_long] {
            assert_eq!(DatabaseHost::new(text), Err(NotADatabaseHost), "{text:?}");
        }
        // A host is not an outbound entry: no wildcard, no port is read.
        assert!(DatabaseHost::new("*.example").is_ok());
        assert!(DatabaseHost::new("db:5432").is_ok());
        assert_eq!(
            serde_json::to_string(&DatabaseHost::new("db").expect("host"))
                .ok()
                .as_deref(),
            Some("\"db\"")
        );
        assert!(serde_json::from_str::<DatabaseHost>("\"\"").is_err());
        assert!(serde_json::from_str::<DatabaseHost>("\"db\"").is_ok());
    }

    /// The bytes that are sealed: a fixed text from the code before the
    /// password had a type that writes itself only through `sealed_form`.
    #[test]
    fn a_connection_is_stored_as_it_always_was() {
        let connection = Connection::new(
            DatabaseHost::new("db.example").expect("a host"),
            5432,
            "app".to_owned(),
            Login::new("reader".to_owned(), "pw-read".to_owned()),
            Some(Login::new("writer".to_owned(), "pw-write".to_owned())),
            None,
        );
        let expected = r#"{"host":"db.example","port":5432,"database":"app","read":{"role":"reader","password":"pw-read"},"write":{"role":"writer","password":"pw-write"},"structure":null}"#;
        assert_eq!(
            serde_json::to_string(&connection).ok().as_deref(),
            Some(expected)
        );
        let back: Result<Connection, _> = serde_json::from_str(expected);
        assert!(back.is_ok_and(|back| back.same(&connection)));
    }

    #[test]
    fn a_password_differs_by_one_character_and_is_not_the_same() {
        let a = Login::new("r".to_owned(), "abc".to_owned());
        assert!(a.same(&Login::new("r".to_owned(), "abc".to_owned())));
        assert!(!a.same(&Login::new("r".to_owned(), "abd".to_owned())));
        assert!(!a.same(&Login::new("s".to_owned(), "abc".to_owned())));
    }
}
