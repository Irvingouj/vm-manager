//! Probe outside the write turn. A checked connection travels with the
//! registration or the exact prior connection it can replace.

use std::time::Duration;

use authz::AccessLevel;
use tokio::sync::{Semaphore, SemaphorePermit};

use super::{
    Added, AfterCommit, Commands, Intent, Refused, Registration, ResourceLoginFailed,
    ResourceLoginWarning, ResourceLoginsReplaced, ResourceRegistered, known, row_write,
};
use crate::log;
use crate::resource_name::ResourceName;
use crate::resources::{
    self, Connection, ConnectionSnapshot, DatabaseHost, Login, NewReach, Resource, Unsettled,
    Warning,
};

const CHECK_WHOLE: Duration = Duration::from_secs(10);

pub(crate) struct Replaced {
    pub view: AfterCommit,
    pub warnings: Vec<Warning>,
}

/// Only the optional logins can be removed.
enum LoginEdit {
    Keep,
    Remove,
    Supply(Login),
}

impl LoginEdit {
    fn apply(self, current: Option<&Login>) -> Option<Login> {
        match self {
            Self::Keep => current.cloned(),
            Self::Remove => None,
            Self::Supply(login) => Some(login),
        }
    }
}

impl From<Option<Option<Login>>> for LoginEdit {
    fn from(value: Option<Option<Login>>) -> Self {
        match value {
            None => Self::Keep,
            Some(None) => Self::Remove,
            Some(Some(login)) => Self::Supply(login),
        }
    }
}

pub(crate) struct LoginsChange {
    host: Option<DatabaseHost>,
    port: Option<u16>,
    database: Option<String>,
    read: Option<Login>,
    write: LoginEdit,
    structure: LoginEdit,
    members: Vec<&'static str>,
}

struct Replacement<'a> {
    before: ConnectionSnapshot<'a>,
    members: Vec<&'static str>,
}

struct Candidate<T> {
    target: T,
    connection: Connection,
    only: Vec<AccessLevel>,
}

struct Checked<'a, T> {
    target: T,
    connection: Connection,
    warnings: Vec<Warning>,
    _place: SemaphorePermit<'a>,
}

impl AsRef<ResourceName> for Registration {
    fn as_ref(&self) -> &ResourceName {
        &self.name
    }
}

impl AsRef<ResourceName> for Replacement<'_> {
    fn as_ref(&self) -> &ResourceName {
        &self.before.resource().name
    }
}

impl<T: AsRef<ResourceName>> Candidate<T> {
    async fn check<'a>(self, probes: &'a Semaphore) -> Result<Checked<'a, T>, Refused> {
        let place = probes.try_acquire().map_err(|_| Refused::ChecksBusy)?;
        let Self {
            target,
            connection,
            only,
        } = self;
        let checked = match tokio::time::timeout(CHECK_WHOLE, connection.check_logins(&only)).await
        {
            Ok(checked) => checked,
            Err(_) => resources::Checked {
                failures: only
                    .into_iter()
                    .map(resources::Failure::timed_out)
                    .collect(),
                warnings: Vec::new(),
            },
        };
        if !checked.failures.is_empty() {
            for failure in &checked.failures {
                log::report(&ResourceLoginFailed {
                    resource: target.as_ref(),
                    login: failure.login,
                    why: failure.why,
                });
            }
            return Err(Refused::LoginFailed(checked.failures));
        }
        Ok(Checked {
            target,
            connection,
            warnings: checked.warnings,
            _place: place,
        })
    }
}

impl LoginsChange {
    pub(crate) fn new(
        host: Option<DatabaseHost>,
        port: Option<u16>,
        database: Option<String>,
        read: Option<Login>,
        write: Option<Option<Login>>,
        structure: Option<Option<Login>>,
    ) -> Option<Self> {
        let members: Vec<_> = [
            host.is_some().then_some("host"),
            port.is_some().then_some("port"),
            database.is_some().then_some("database"),
            read.is_some().then_some(AccessLevel::Read.word()),
            write.is_some().then_some(AccessLevel::Write.word()),
            structure.is_some().then_some(AccessLevel::Structure.word()),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!members.is_empty()).then_some(Self {
            host,
            port,
            database,
            read,
            write: write.into(),
            structure: structure.into(),
            members,
        })
    }

    /// Consume supplied fields. Only omitted fields need copying because
    /// the original connection must survive through the row comparison.
    fn into_candidate(
        self,
        before: ConnectionSnapshot<'_>,
    ) -> Result<Candidate<Replacement<'_>>, Refused> {
        let all = self.host.is_some() || self.port.is_some() || self.database.is_some();
        let mut only = Vec::new();
        let connection = match before.served() {
            Some(current) => {
                if !all {
                    if self.read.is_some() {
                        only.push(AccessLevel::Read);
                    }
                    if matches!(self.write, LoginEdit::Supply(_)) {
                        only.push(AccessLevel::Write);
                    }
                    if matches!(self.structure, LoginEdit::Supply(_)) {
                        only.push(AccessLevel::Structure);
                    }
                }
                Connection::new(
                    self.host.unwrap_or_else(|| current.database_host().clone()),
                    self.port.unwrap_or_else(|| current.port()),
                    self.database
                        .unwrap_or_else(|| current.database().to_owned()),
                    self.read.unwrap_or_else(|| current.read_login().clone()),
                    self.write.apply(current.write_login()),
                    self.structure.apply(current.structure_login()),
                )
            }
            None => {
                let mut missing = Vec::new();
                if self.host.is_none() {
                    missing.push("host");
                }
                if self.port.is_none() {
                    missing.push("port");
                }
                if self.database.is_none() {
                    missing.push("database");
                }
                if self.read.is_none() {
                    missing.push("read");
                }
                let (Some(host), Some(port), Some(database), Some(read)) =
                    (self.host, self.port, self.database, self.read)
                else {
                    return Err(Refused::Incomplete(missing));
                };
                Connection::new(
                    host,
                    port,
                    database,
                    read,
                    self.write.apply(None),
                    self.structure.apply(None),
                )
            }
        };
        if all {
            only = connection.logins();
        }
        Ok(Candidate {
            target: Replacement {
                before,
                members: self.members,
            },
            connection,
            only,
        })
    }
}

fn report_warnings(resource: &ResourceName, warnings: &[Warning]) {
    for warning in warnings {
        log::report(&ResourceLoginWarning {
            resource,
            login: warning.login,
            reason: warning.reason,
        });
    }
}

impl Commands<'_> {
    pub(super) async fn register_database(
        &self,
        registration: Registration,
        connection: Connection,
    ) -> Result<Added, Refused> {
        let candidate = Candidate {
            target: registration,
            only: connection.logins(),
            connection,
        };
        let checked = candidate.check(&self.changes.probes).await?;
        self.add_database(checked).await
    }

    async fn add_database(&self, checked: Checked<'_, Registration>) -> Result<Added, Refused> {
        let new = checked.target.ready(NewReach::Database(checked.connection));
        let resource = self.insert(new).await?;
        log::report(&ResourceRegistered {
            resource: &resource.name,
            kind: resource.kind.word(),
            by: self.actor(),
        });
        report_warnings(&resource.name, &checked.warnings);
        Ok(Added {
            resource,
            warnings: checked.warnings,
        })
    }

    pub(crate) async fn replace(
        &self,
        resource: &Resource,
        change: LoginsChange,
    ) -> Result<Replaced, Refused> {
        let resources = &self.changes.resources;
        if !resources.has_vault() {
            return Err(Refused::ReplacementNeedsKey);
        }
        if !resource.grants_known() {
            known(
                resource,
                resources
                    .read_back(resource, resources::read_back_deadline())
                    .await,
            )?;
        }
        let before = resource.connection_snapshot().ok_or(Refused::IsStorage)?;
        let candidate = change.into_candidate(before)?;
        let checked = candidate.check(&self.changes.probes).await?;
        self.replace_checked(checked).await
    }

    async fn replace_checked(
        &self,
        checked: Checked<'_, Replacement<'_>>,
    ) -> Result<Replaced, Refused> {
        let resources = &self.changes.resources;
        let Replacement { before, members } = checked.target;
        let resource = before.resource();
        let turn = self.turn(resource, Intent::Replace).await?;
        let mut unsettled = Unsettled::new(resources, resource);
        let written = row_write(
            "the replacement of the Resource's logins",
            resources.replace_connection(before, &checked.connection),
        )
        .await?;
        match written {
            resources::Replaced::Replaced => {}
            resources::Replaced::NoSuchResource => {
                resources.forget_removed(resource);
                unsettled.settled();
                return Err(Refused::Missing);
            }
            resources::Replaced::ChangedMeanwhile => {
                unsettled.settled();
                return Err(Refused::LoginsChanged);
            }
        }
        resources.install_connection(resource, checked.connection);
        unsettled.settled();
        log::report(&ResourceLoginsReplaced {
            resource: &resource.name,
            members: &members,
            by: self.actor(),
        });
        report_warnings(&resource.name, &checked.warnings);
        Ok(Replaced {
            view: self.after_commit(resource, turn).await?,
            warnings: checked.warnings,
        })
    }
}

#[cfg(test)]
impl LoginsChange {
    pub(crate) fn assert_login_sample(self) {
        let read = self;
        assert_eq!(
            (
                read.host
                    .as_ref()
                    .map(crate::resources::DatabaseHost::as_str),
                read.port,
                read.database
            ),
            (Some("h.example.test"), Some(5433), None)
        );
        assert_eq!(read.read.as_ref().map(|login| login.role()), Some("reader"));
        assert!(matches!(read.write, LoginEdit::Remove));
        assert!(matches!(read.structure, LoginEdit::Supply(login) if login.role() == "shaper"));
    }

    pub(crate) fn sample_members(self) -> Vec<&'static str> {
        self.members
    }
}
