//! Only the local Postgres launch selects this address. Opening it binds
//! local initialization to that pool, including across project rebuilds.

use std::sync::Arc;

use super::{DatabaseAddress, DbError, OpenError, PlatformDatabase, PoolLimits};

pub(crate) const HOST: &str = "127.0.0.1";
pub(crate) const PLATFORM_ROLE: &str = "vm";
const PLATFORM_DATABASE: &str = "vm";

pub(crate) struct Port(u16);

impl Port {
    /// A free loopback port for one launch. Postgres can still lose the
    /// race to bind it, in which case the tool retries with a new one.
    pub(crate) fn choose() -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind((HOST, 0))?;
        Ok(Self(listener.local_addr()?.port()))
    }

    pub(crate) fn number(&self) -> u16 {
        self.0
    }

    pub(crate) fn address(&self, password: String) -> Address {
        Address(DatabaseAddress::new(
            HOST,
            self.0,
            PLATFORM_ROLE,
            password,
            PLATFORM_DATABASE,
        ))
    }
}

pub(crate) struct Address(DatabaseAddress);

impl Address {
    pub(crate) fn database(&self) -> &DatabaseAddress {
        &self.0
    }

    pub(crate) async fn open(&self, pool: &PoolLimits) -> Result<Project, OpenError> {
        PlatformDatabase::open(&self.0, pool)
            .await
            .map(|database| Project(Arc::new(database)))
    }
}

/// No conversion from an existing platform database or a configured URL.
pub(crate) struct Project(Arc<PlatformDatabase>);

impl Project {
    pub(crate) fn database(&self) -> &Arc<PlatformDatabase> {
        &self.0
    }

    pub(crate) fn check(&self, database: &Arc<PlatformDatabase>) -> Result<(), DbError> {
        if Arc::ptr_eq(&self.0, database) {
            Ok(())
        } else {
            Err(DbError::unexpected("the database belongs to another run"))
        }
    }
}
