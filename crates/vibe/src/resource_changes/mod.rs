//! Changes to a Resource by a Platform administrator. A command borrows
//! its approval. Probes and filesystem checks finish before a row write.
//! The Resource's write turn covers both the transaction and publication.

mod locations;
mod logins;
mod recovery;

use std::sync::Arc;
use std::time::Duration;

use authz::AccessLevel;
use serde::{Deserialize, Serialize};
use tokio::sync::{MutexGuard, Semaphore};

use crate::api_login::Approval;
use crate::executor::ProbeWhy;
use crate::log;
use crate::platform_db::DbError;
use crate::registry::{ApplicationName, Found, Registry};
use crate::resource_name::ResourceName;
use crate::resources::{
    self, Connection, GrantsPage, NewReach, NewResource, ReadBack, Registered, Resource,
    ResourceKind, Resources, Unsettled, WRITE_ROW_WAIT, WRITE_TURN_WAIT,
};
use crate::storage::{Storage, directory};
use crate::who::People;

pub(crate) use locations::Relocated;
pub(crate) use logins::LoginsChange;

/// Registration and replacement share two places. A third never queues.
pub const CHECKS_AT_ONCE: usize = 2;
pub(crate) const MAX_GRANTS_SHOWN: usize = 200;
const CLEAN_WAIT: Duration = Duration::from_secs(5);

pub(crate) struct Changes {
    recovery: recovery::Recovery,
    resources: Arc<Resources>,
    storage: Arc<Storage>,
    probes: Semaphore,
}

impl Changes {
    pub(crate) fn has_storage_root(&self) -> bool {
        self.storage.root.is_some()
    }

    pub(crate) fn new(resources: Arc<Resources>, storage: Arc<Storage>) -> Arc<Self> {
        Arc::new(Self {
            recovery: recovery::Recovery::default(),
            resources,
            storage,
            probes: Semaphore::new(CHECKS_AT_ONCE),
        })
    }

    pub(crate) fn by<'a>(self: &'a Arc<Self>, approval: &'a Approval) -> Commands<'a> {
        Commands {
            changes: self,
            approval,
        }
    }
}

pub(crate) struct Commands<'a> {
    changes: &'a Arc<Changes>,
    approval: &'a Approval,
}

pub(crate) struct Registration {
    pub name: ResourceName,
    pub description: String,
    pub owner: String,
    pub contact: String,
}

pub(crate) enum Source {
    Database(Connection),
    Directory(String),
}

impl Registration {
    fn ready(self, reach: NewReach) -> NewResource {
        let Self {
            name,
            description,
            owner,
            contact,
        } = self;
        NewResource {
            name,
            description,
            owner,
            contact,
            reach,
        }
    }
}

pub(crate) struct Added {
    pub resource: Arc<Resource>,
    pub warnings: Vec<resources::Warning>,
}

/// Snapshot the Grants under the turn. Resolving the people among them
/// after releasing it cannot turn a successful write into a failed one.
pub(crate) struct AfterCommit {
    pub grants: GrantsPage,
    pub people: People,
}

pub(crate) struct Removal {
    pub grants_removed: u64,
    pub declared_by: Vec<RemovedDeclaredBy>,
    pub declared_by_more: u64,
    pub removed: RemovedResource,
}

pub(crate) enum RemovedResource {
    Database,
    Storage(Cleanup),
}

pub(crate) enum Cleanup {
    Cleaned,
    Left,
}

pub(crate) enum Refused {
    Database(DbError),
    RegistrationNeedsKey,
    ReplacementNeedsKey,
    Taken,
    Full,
    ChecksBusy,
    LoginFailed(Vec<resources::Failure>),
    Storage(directory::Refused),
    Missing,
    IsStorage,
    IsDatabase,
    Unknown(ResourceName),
    Changing,
    Removing,
    Incomplete(Vec<&'static str>),
    LoginsMovedWhileChecked,
    LoginsChanged,
    LocationChanged,
}

impl From<DbError> for Refused {
    fn from(error: DbError) -> Self {
        Self::Database(error)
    }
}

impl From<directory::Refused> for Refused {
    fn from(refusal: directory::Refused) -> Self {
        Self::Storage(refusal)
    }
}

enum Intent {
    Edit,
    Remove,
    Replace,
}

impl Commands<'_> {
    fn actor(&self) -> &str {
        self.approval.record().user.id.as_str()
    }

    pub(crate) async fn register(
        &self,
        registration: Registration,
        source: Source,
    ) -> Result<Added, Refused> {
        let resources = &self.changes.resources;
        let name = &registration.name;
        let taken = match &source {
            Source::Database(_) => {
                if !resources.has_vault() {
                    return Err(Refused::RegistrationNeedsKey);
                }
                resources.get(name.as_str()).is_some()
            }
            // Read back an uncertain registration before touching the path.
            Source::Directory(_) => resources.find(name).await?.is_some(),
        };
        if taken {
            return Err(Refused::Taken);
        }
        if resources.full() {
            return Err(Refused::Full);
        }
        match source {
            Source::Database(connection) => self.register_database(registration, connection).await,
            Source::Directory(directory) => self.register_storage(registration, &directory).await,
        }
    }

    async fn insert(&self, new: NewResource) -> Result<Arc<Resource>, Refused> {
        match self
            .changes
            .resources
            .register(new, self.approval.administrator())
            .await?
        {
            Registered::Registered(resource) => Ok(resource),
            Registered::NameTaken => Err(Refused::Taken),
            Registered::TooMany => Err(Refused::Full),
        }
    }

    async fn turn<'r>(
        &self,
        resource: &'r Resource,
        intent: Intent,
    ) -> Result<MutexGuard<'r, ()>, Refused> {
        let turn = resource
            .writing(WRITE_TURN_WAIT)
            .await
            .ok_or(match intent {
                Intent::Edit | Intent::Replace => Refused::Changing,
                Intent::Remove => Refused::Removing,
            })?;
        if !resource.grants_known() {
            let read = self.read_locked(resource).await;
            // The probe preceded recovery. Only a missing row takes
            // precedence over the refusal to use that stale check.
            if matches!(intent, Intent::Replace) && !matches!(read, Err(Refused::Missing)) {
                return Err(Refused::LoginsMovedWhileChecked);
            }
            read?;
        }
        Ok(turn)
    }

    async fn read_locked(&self, resource: &Resource) -> Result<(), Refused> {
        let read = self
            .changes
            .resources
            .read_back_locked(resource, resources::read_back_deadline())
            .await;
        known(resource, read)
    }

    async fn after_commit(
        &self,
        resource: &Resource,
        turn: MutexGuard<'_, ()>,
    ) -> Result<AfterCommit, Refused> {
        self.read_locked(resource).await?;
        let grants = resource
            .grants_page(MAX_GRANTS_SHOWN)
            .ok_or_else(|| unknown(resource))?;
        drop(turn);
        let people = self
            .changes
            .resources
            .people_after_commit(grants.entries.iter().map(|entry| &entry.holder))
            .await;
        Ok(AfterCommit { grants, people })
    }

    pub(crate) async fn patch(
        &self,
        resource: &Resource,
        change: TextChange,
    ) -> Result<AfterCommit, Refused> {
        let resources = &self.changes.resources;
        let turn = self.turn(resource, Intent::Edit).await?;
        let mut unsettled = Unsettled::new(resources, resource);
        let written = row_write(
            "the change of the Resource's row",
            resources.change_texts(
                resource.id(),
                &resource.name,
                change.description.as_deref(),
                change.owner.as_deref(),
                change.contact.as_deref(),
            ),
        )
        .await?;
        let Some(texts) = written else {
            resources.forget_removed(resource);
            unsettled.settled();
            return Err(Refused::Missing);
        };
        resource.set_texts(texts);
        unsettled.settled();
        log::report(&ResourceChanged {
            resource: &resource.name,
            fields: change.fields(),
            by: self.actor(),
        });
        self.after_commit(resource, turn).await
    }

    pub(crate) async fn remove(
        &self,
        resource: &Resource,
        registry: &Registry,
    ) -> Result<Removal, Refused> {
        let resources = &self.changes.resources;
        let mut declared_by = Vec::new();
        let mut declaring: u64 = 0;
        for application in registry.serving_names() {
            if ApplicationName::check_shaped(&application).is_ok()
                && let Found::Known(kept) = registry.find(&application)
                && let Some(serving) = kept.serving()
                && let Some(declaration) = serving.declared.resources.get(resource.name.as_str())
            {
                declaring = declaring.saturating_add(1);
                if declared_by.len() < 100 {
                    declared_by.push(RemovedDeclaredBy {
                        application,
                        version: serving.version,
                        access: declaration.level,
                    });
                }
            }
        }
        let declared_by_more =
            declaring.saturating_sub(u64::try_from(declared_by.len()).unwrap_or(u64::MAX));
        let _turn = self.turn(resource, Intent::Remove).await?;
        // The read-back that discovers a lost COMMIT owes the same record.
        resource.expect_removal(self.actor());
        let mut unsettled = Unsettled::new(resources, resource);
        let removed = row_write(
            "the removal of the Resource",
            resources.remove(resource.id(), &resource.name),
        )
        .await?;
        resource.clear_removal();
        let held = resources.forget_removed(resource);
        unsettled.settled();
        let resources::Removed::Removed { grants } = removed else {
            return Err(Refused::Missing);
        };
        resource.report_removal(self.actor());
        let removed = match resource.kind {
            ResourceKind::Postgres => RemovedResource::Database,
            ResourceKind::Storage => {
                let cleanup = if let (Some(directory), Some(hold)) = (resource.storage(), held)
                    && directory.clean(hold, CLEAN_WAIT).await
                {
                    Cleanup::Cleaned
                } else {
                    Cleanup::Left
                };
                RemovedResource::Storage(cleanup)
            }
        };
        Ok(Removal {
            grants_removed: grants,
            declared_by,
            declared_by_more,
            removed,
        })
    }
}

fn unknown(resource: &Resource) -> Refused {
    // The refusal outlives the lookup.
    Refused::Unknown(resource.name.clone())
}

fn known(resource: &Resource, read: ReadBack) -> Result<(), Refused> {
    match read {
        ReadBack::Known => Ok(()),
        ReadBack::Removed => Err(Refused::Missing),
        ReadBack::Unknown => Err(unknown(resource)),
    }
}

async fn row_write<T>(
    operation: &'static str,
    write: impl Future<Output = Result<T, DbError>>,
) -> Result<T, DbError> {
    tokio::time::timeout(WRITE_ROW_WAIT, write)
        .await
        .map_err(|_| DbError::timed_out(operation, WRITE_ROW_WAIT))?
}

log::record_type! {
    /// A login of a Resource did not pass its check, so nothing was written.
    ResourceLoginFailed<'a> = "resource-login-failed", Warn {
        resource: &'a ResourceName,
        login: AccessLevel,
        why: ProbeWhy,
    }
}

log::record_type! {
    /// A login of a Resource passed its check with a warning.
    ResourceLoginWarning<'a> = "resource-login-warning", Warn {
        resource: &'a ResourceName,
        login: AccessLevel,
        reason: resources::WarningReason,
    }
}

log::record_type! {
    /// A Resource was registered.
    ResourceRegistered<'a> = "resource-registered", Info {
        resource: &'a ResourceName,
        kind: &'static str,
        by: &'a str,
    }
}

log::record_type! {
    /// A Resource's description, owner or contact was changed.
    ResourceChanged<'a> = "resource-changed", Info {
        resource: &'a ResourceName,
        fields: Vec<&'static str>,
        by: &'a str,
    }
}

log::record_type! {
    /// A Resource's connection was replaced; which members were given.
    ResourceLoginsReplaced<'a> = "resource-logins-replaced", Info {
        resource: &'a ResourceName,
        members: &'a [&'static str],
        by: &'a str,
    }
}

/// A change of the Resource’s description, owner or contact.
pub(crate) struct TextChange {
    description: Option<String>,
    owner: Option<String>,
    contact: Option<String>,
}

impl TextChange {
    pub(crate) fn new(
        description: Option<String>,
        owner: Option<String>,
        contact: Option<String>,
    ) -> Option<Self> {
        (description.is_some() || owner.is_some() || contact.is_some()).then_some(Self {
            description,
            owner,
            contact,
        })
    }

    pub(crate) fn fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.description.is_some() {
            fields.push("description");
        }
        if self.owner.is_some() {
            fields.push("owner");
        }
        if self.contact.is_some() {
            fields.push("contact");
        }
        fields
    }
}

/// An Application that declares a Resource that was removed.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RemovedDeclaredBy {
    /// A name of the registry's, which may be one of the platform's own.
    #[serde(deserialize_with = "crate::application_name::shaped_member")]
    pub application: ApplicationName,
    pub version: u64,
    pub access: AccessLevel,
}

#[cfg(test)]
impl TextChange {
    pub(crate) fn assert_patch_sample(self) {
        let read = self;
        assert_eq!(
            (
                read.description.as_deref(),
                read.owner,
                read.contact.as_deref()
            ),
            (Some("d"), None, Some("c"))
        );
    }
}
