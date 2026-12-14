//! The Resources' paths of the API (blackbox/CONTRACT.md, "Resources and
//! Grants in full"): a handler for each method of each path, registered in
//! [`super::routes`], and what each does on the [`Api`].
//!
//! Where the contract orders a refusal first (a Resource that is not there
//! is `404` before a method the path does not take is `405`), the path's
//! wrong-method handler ([`found_then_405`], [`grants_then_405`]) looks it up
//! before it answers `405`.

use std::borrow::Cow;
use std::sync::Arc;

use crate::executor::ProbeWhy;
use authz::AccessLevel;
use axum::extract::State;
use hyper::StatusCode;

use super::error::{
    ApiError, Full, Meanwhile, PullFailed, Sealing, Stopped, Taken, Unavailable, WrongKind,
};
use super::extract::{Administrator, ApiJson, RequestId, Signed, WrongMethod};
use super::forms::{
    FormProblem, GRANT_FORM, GrantAsked, GrantIn, LOGINS_FORM, LocationIn, LoginsIn, PATCH_FORM,
    PatchIn, RESOURCE_FORM, RegisterIn, ToRegister,
};
use super::inputs::{ApiQuery, GroupPath, Named, RawSegment, ResourcePath};
use super::queries::HolderQuery;
use super::wire::{
    AdminChangedView, AdminLocation, Backend, GrantRevoked, GrantSet, GrantView, GrantsView,
    LocationChangedView, RegisteredView, RemoveView, RemovedDeclaredBy, ResourceRead, ResourceView,
    ResourcesView, StorageStructureView, StructureView,
};
use super::{Api, ApiHost, MAX_GRANTS_LISTED};
use crate::answer::Answer;
use crate::log;
use crate::oplog::{Ending, Outcome, Pull};
use crate::platform_db::DbError;
use crate::resource_name::ResourceName;
use crate::resources::{
    self, GrantWritten, GrantsPage, NewReach, NewResource, Registered, ResourceKind, WRITE_ROW_WAIT,
};
use crate::storage::{self};
use crate::structure;
use crate::user::User;
use crate::who::{Asked, HolderView, NamedView};

/// The whole check of a registration's or a replacement's logins: 10
/// seconds (blackbox/CONTRACT.md, "Resources and Grants in full: Bounds").
const CHECK_WHOLE: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest a write waits for the Resource's turn: the bound of a write
/// to the platform database.
const WRITE_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// `GET /v1/resources`, by anyone signed in.
pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
) -> Result<Answer, ApiError> {
    host.api().resources_list(&signed.user).await
}

/// `POST /v1/resources`, by a Platform administrator.
pub(super) async fn register<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    body: ApiJson<RegisterIn>,
) -> Result<Answer, ApiError> {
    let body = body.read()?;
    host.api()
        .register_resource(&administrator.user, body)
        .await
}

/// `GET /v1/resources/<name>`, by anyone signed in.
pub(super) async fn show<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(ResourcePath(name)): Named<ResourcePath>,
) -> Result<Answer, ApiError> {
    host.api().resource(&signed.user, &name).await
}

/// A method a path of a Resource does not take, where `404` for a Resource
/// that is not there comes first.
pub(super) async fn found_then_405<H: ApiHost>(
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    wrong: WrongMethod,
) -> ApiError {
    match host.api().found(&name).await {
        Ok(_) => wrong.error(),
        Err(error) => error,
    }
}

/// `PATCH /v1/resources/<name>`, by a Platform administrator.
pub(super) async fn patch<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<PatchIn>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let resource = api.found(&name).await?;
    api.patch_resource(&administrator.user, &resource, body)
        .await
}

/// `DELETE /v1/resources/<name>`, by a Platform administrator.
pub(super) async fn remove<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let resource = api.found(&name).await?;
    api.remove_resource(&administrator.user, &resource).await
}

/// `PUT /v1/resources/<name>/connection`, by a Platform administrator.
pub(super) async fn connection<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<LoginsIn>,
) -> Result<Answer, ApiError> {
    host.api()
        .connection(&administrator.user, &name, body)
        .await
}

/// `PUT /v1/resources/<name>/location`, by a Platform administrator.
pub(super) async fn location<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<LocationIn>,
) -> Result<Answer, ApiError> {
    host.api().location(&administrator.user, &name, body).await
}

/// `GET /v1/resources/<name>/grants`, by a Platform administrator.
pub(super) async fn grants_list<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
) -> Result<Answer, ApiError> {
    host.api().grants_listed(&name).await
}

/// `POST /v1/resources/<name>/grants`, by a Platform administrator.
pub(super) async fn grants_give<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<GrantIn>,
) -> Result<Answer, ApiError> {
    host.api()
        .grant_given(&administrator.user, &name, body)
        .await
}

/// `DELETE /v1/resources/<name>/grants?<who>`, by a Platform
/// administrator: the Resource found first, then the query read.
pub(super) async fn grants_revoke_holder<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    query: Result<ApiQuery<HolderQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .revoke_holder(&administrator.user, &name, query.map(|query| query.0))
        .await
}

/// A method the Grants' path does not take: `403` for who is not a Platform
/// administrator, then `404` for a Resource that is not there, then `405`.
pub(super) async fn grants_then_405<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    wrong: WrongMethod,
) -> ApiError {
    match host.api().found(&name).await {
        Ok(_) => wrong.error(),
        Err(error) => error,
    }
}

/// `DELETE /v1/resources/<name>/grants/<group>`, by a Platform
/// administrator. The Group is read after the Resource is found: `404`
/// comes before a Group written wrongly.
pub(super) async fn grant_revoke<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    group: Result<RawSegment<GroupPath>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .revoke_grant(&administrator.user, &name, group.map(|group| group.0))
        .await
}

/// `GET /v1/resources/<name>/structure`, by anyone signed in.
pub(super) async fn structure<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(ResourcePath(name)): Named<ResourcePath>,
    request: RequestId,
) -> Result<Answer, ApiError> {
    host.api()
        .structure(&signed.user, request.as_str(), &name)
        .await
}

impl<'a> ResourceView<'a> {
    fn of(resource: &'a resources::Resource) -> Self {
        Self {
            name: Cow::Borrowed(resource.name.as_str()),
            kind: resource.kind,
            description: Cow::Owned(resource.description().to_string()),
            owner: Cow::Owned(resource.owner().to_string()),
            contact: Cow::Owned(resource.contact().to_string()),
            created_by: Cow::Borrowed(&resource.created_by),
            created_at: resource.created_at,
        }
    }
}

impl<'a> ResourceRead<'a> {
    /// `groups`: the reader's, as [`User::group_names`] gives them, once a request.
    /// `None` while memory does not know the Resource's Grants.
    fn of(
        resource: &'a resources::Resource,
        user: &str,
        groups: &[&str],
        membership: &crate::platform_groups::Membership,
    ) -> Option<Self> {
        let held = resource.with_grants(user, groups, membership, |grants, platform_groups| {
            authz::held(
                authz::Whom {
                    user,
                    groups,
                    platform_groups,
                },
                grants,
            )
            .map(|held| held.level)
        })?;
        Some(Self {
            face: ResourceView::of(resource),
            your_access: held,
        })
    }
}

/// What the decision of a pull came to: allowed or refused, the level the
/// asker holds, and the Grant that gives it.
struct PullDecided {
    allowed: Pulled,
    held: Option<AccessLevel>,
    through: Option<NamedView<'static>>,
}

/// Whether a pull was allowed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pulled {
    Allowed,
    Refused,
}

/// The Grants of a Resource cannot be told now; the Resource's name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct GrantsUnknown(pub(crate) ResourceName);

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

log::record_type! {
    /// The Operation log's entry of a structure pull could not be completed.
    OperationLogUnwritten<'a> = "operation-log-unwritten", Error {
        resource: &'a ResourceName,
        error: String,
    }
}

impl Api {
    /// The Resources, as the User may read them.
    async fn resources_list(&self, user: &User) -> Result<Answer, ApiError> {
        // Grants memory does not know now are read back, without
        // waiting; the User's access to a Resource is never guessed.
        let all = match self.known_resources().await {
            Ok(all) => all,
            Err(GrantsUnknown(name)) => return Err(ApiError::grants_unknown(&name)),
        };
        let groups = user.group_names();
        let membership = self.resources.membership();
        let mut resources = Vec::with_capacity(all.len());
        for resource in &all {
            match ResourceRead::of(resource, user.id.as_str(), &groups, &membership) {
                Some(read) => resources.push(read),
                None => return Err(ApiError::grants_unknown(&resource.name)),
            }
        }
        let resources = ResourcesView { resources };
        Ok(Answer::json(StatusCode::OK, &resources))
    }

    /// `POST /v1/resources`: the body read, the name checked, then the
    /// registration in the order the contract gives.
    async fn register_resource(&self, user: &User, body: RegisterIn) -> Result<Answer, ApiError> {
        let new = body.into_register().map_err(|problem| ApiError::Invalid {
            problem,
            form: RESOURCE_FORM,
        })?;
        // The name as the body sent it, made a `ResourceName` once, here:
        // after the body's own checks, so `invalid-name` comes in its place.
        let (ToRegister::Database { name, .. } | ToRegister::Storage { name, .. }) = &new;
        let Ok(name) = ResourceName::new(name) else {
            return Err(ApiError::InvalidResourceName);
        };
        let new = match new {
            ToRegister::Database {
                description,
                owner,
                contact,
                connection,
                ..
            } => {
                // A database Resource's logins are sealed under the
                // installation's key, which this program was started
                // without: nothing is registered (blackbox/CONTRACT.md,
                // "Resources and Grants in full: At start").
                if !self.resources.has_vault() {
                    return Err(ApiError::NoSecretKey(Sealing::Registration));
                }
                // Name taken and too many, from memory, before any check
                // (CONTRACT.md, "Registering a database, checked: Order of
                // refusals").
                if self.resources.get(name.as_str()).is_some() {
                    return Err(ApiError::NameTaken(Taken::Resource));
                }
                if self.resources.list().len() >= resources::MAX_RESOURCES {
                    return Err(ApiError::TooMany(Full::Resources));
                }
                NewResource {
                    name,
                    description,
                    owner,
                    contact,
                    reach: NewReach::Database(connection),
                }
            }
            ToRegister::Storage {
                description,
                owner,
                contact,
                directory,
                ..
            } => {
                return self
                    .register_storage(user, name, description, owner, contact, &directory)
                    .await;
            }
        };
        // Every login is connected before anything is stored, and no check
        // runs while another two do (CONTRACT.md, "Registering a database,
        // checked"; "Bounds").
        let Ok(_checking) = self.checks.try_acquire() else {
            return Err(ApiError::ChecksBusy);
        };
        let checked = match &new.reach {
            NewReach::Database(connection) => match tokio::time::timeout(
                CHECK_WHOLE,
                connection.check_logins(&connection.logins()),
            )
            .await
            {
                Ok(checked) => checked,
                Err(_) => resources::Checked {
                    failures: connection
                        .logins()
                        .into_iter()
                        .map(resources::Failure::timed_out)
                        .collect(),
                    warnings: Vec::new(),
                },
            },
            NewReach::Storage { .. } => resources::Checked::default(),
        };
        if !checked.failures.is_empty() {
            for failure in &checked.failures {
                log::report(&ResourceLoginFailed {
                    resource: &new.name,
                    login: failure.login,
                    why: failure.why,
                });
            }
            return Err(ApiError::LoginFailed(checked.failures));
        }
        Ok(
            match self.resources.register(new, user.id.as_str()).await? {
                Registered::Registered(resource) => {
                    log::report(&ResourceRegistered {
                        resource: &resource.name,
                        kind: resource.kind.word(),
                        by: user.id.as_str(),
                    });
                    for warning in &checked.warnings {
                        log::report(&ResourceLoginWarning {
                            resource: &resource.name,
                            login: warning.login,
                            reason: warning.reason,
                        });
                    }
                    Answer::json(
                        StatusCode::CREATED,
                        &RegisteredView {
                            resource: ResourceView::of(&resource),
                            warnings: Cow::Borrowed(&checked.warnings),
                        },
                    )
                }
                Registered::NameTaken => return Err(ApiError::NameTaken(Taken::Resource)),
                Registered::TooMany => return Err(ApiError::TooMany(Full::Resources)),
            },
        )
    }

    /// `POST /v1/resources` of a Storage Resource (blackbox/CONTRACT.md,
    /// "Registering a Storage Resource"): the name, then the directory's
    /// checks in the table's order (crate::storage::Root), its marker and
    /// `.vibe-staging/` written, then the Resource registered. Nothing of
    /// the directory is in any answer.
    async fn register_storage(
        &self,
        user: &User,
        name: ResourceName,
        description: String,
        owner: String,
        contact: String,
        directory: &str,
    ) -> Result<Answer, ApiError> {
        if self.resources.find(&name).await?.is_some() {
            return Err(ApiError::NameTaken(Taken::Resource));
        }
        if self.resources.list().len() >= resources::MAX_RESOURCES {
            return Err(ApiError::TooMany(Full::Resources));
        }
        let Some(root) = &self.storage.root else {
            return Err(ApiError::StorageRefused(
                storage::directory::Refused::NotConfigured,
            ));
        };
        // Read inside the checks, under the claims' lock: not a copy made
        // now, before another registration is in memory.
        let resources = Arc::clone(&self.resources);
        let prepared = match root
            .prepare(&self.storage.files, &name, directory, None, move || {
                resources.storage_taken()
            })
            .await
        {
            Ok(prepared) => prepared,
            Err(refused) => return Err(ApiError::StorageRefused(refused)),
        };
        // Given back when this function ends, or when the request is given
        // up while the insert is on its way: no claim is held for it.
        let _claim = root.claim_guard(prepared.claim());
        let backend = storage::Directory::registered(
            &name,
            &prepared.directory,
            Arc::clone(&prepared.opened),
            Some(Arc::clone(root)),
            &self.storage.files,
        );
        // Copied: the name moves into the new Resource, and the error path
        // reads the Resource back by it. A few bytes, once a registration.
        let kept_name = name.clone();
        let new = NewResource {
            name,
            description,
            owner,
            contact,
            reach: NewReach::Storage {
                location: storage::Location::Directory {
                    directory: prepared.directory.to_string_lossy().into_owned(),
                },
                backend,
            },
        };
        match self.resources.register(new, user.id.as_str()).await {
            Ok(Registered::Registered(resource)) => {
                root.release(prepared.claim());
                Ok(Answer::json(
                    StatusCode::CREATED,
                    &RegisteredView {
                        resource: ResourceView::of(&resource),
                        warnings: Cow::Borrowed(&[]),
                    },
                ))
            }
            Ok(Registered::NameTaken) => {
                root.undo(&self.storage.files, prepared).await;
                Err(ApiError::NameTaken(Taken::Resource))
            }
            Ok(Registered::TooMany) => {
                root.undo(&self.storage.files, prepared).await;
                Err(ApiError::TooMany(Full::Resources))
            }
            Err(error) => {
                // The insert may still land. Read it back: the claim is
                // given back once the Resource is in memory, what was made
                // is undone once it is known not to be registered, and the
                // claim is kept (with the marker) when even that cannot be
                // known, so that no other registration takes the directory.
                match self.resources.find(&kept_name).await {
                    Ok(Some(found))
                        if found
                            .storage()
                            .is_some_and(|d| d.path() == prepared.directory.as_path()) =>
                    {
                        root.release(prepared.claim());
                    }
                    Ok(_) => root.undo(&self.storage.files, prepared).await,
                    Err(_) => {}
                }
                Err(error.into())
            }
        }
    }

    /// The Resource `name`, or the refusal: `404` when it is not there.
    pub(super) async fn found(
        &self,
        name: &ResourceName,
    ) -> Result<Arc<resources::Resource>, ApiError> {
        self.resources.find(name).await?.ok_or(ApiError::NoResource)
    }

    /// `GET /v1/resources/<name>`.
    async fn resource(&self, user: &User, name: &ResourceName) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        match self
            .resources
            .read_back(&resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Err(ApiError::NoResource),
            resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(name)),
        }
        match ResourceRead::of(
            &resource,
            user.id.as_str(),
            &user.group_names(),
            &self.resources.membership(),
        ) {
            Some(read) => Ok(Answer::json(StatusCode::OK, &read)),
            None => Err(ApiError::grants_unknown(name)),
        }
    }

    /// `DELETE /v1/resources/<name>` (blackbox/CONTRACT.md, "Resources and
    /// Grants in full: Removing a Resource"): one transaction that takes
    /// the row's lock first, its Grants counted and removed with it; the
    /// Applications that declare it, from memory; then memory lets it go,
    /// its pools close as they finish, and a Storage directory's marker and
    /// empty staging are removed (never a file).
    async fn remove_resource(
        &self,
        user: &User,
        resource: &resources::Resource,
    ) -> Result<Answer, ApiError> {
        let mut declared: Vec<RemovedDeclaredBy> = Vec::new();
        let mut declaring: u64 = 0;
        for typed in self.registry.serving_names() {
            // A name that fails the shape is not served (as before the
            // names were typed: a kept row is read back unchecked).
            if crate::registry::ApplicationName::check_shaped(&typed).is_err() {
                continue;
            }
            if let crate::registry::Found::Known(kept) = self.registry.find(&typed)
                && let Some(serving) = kept.serving()
                && let Some(declaration) = serving.declared.resources.get(resource.name.as_str())
            {
                declaring = declaring.saturating_add(1);
                // Only the first 100 are copied; the rest are counted.
                if declared.len() < 100 {
                    declared.push(RemovedDeclaredBy {
                        // An `Arc`'s count raised, no copy.
                        application: crate::registry::ApplicationName::clone(&typed),
                        version: serving.version,
                        access: declaration.level,
                    });
                }
            }
        }
        let declared_by_more =
            declaring.saturating_sub(u64::try_from(declared.len()).unwrap_or(u64::MAX));
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Removing,
            )));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(resource, resources::read_back_deadline())
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Err(ApiError::NoResource),
                resources::ReadBack::Unknown => {
                    return Err(ApiError::grants_unknown(&resource.name));
                }
            }
        }
        // Recorded before the statement is sent: a request given up while
        // the removal is on its way owes the same record as one whose
        // answer is lost.
        resource.expect_removal(user.id.as_str());
        let mut unsettled = resources::Unsettled::new(&self.resources, resource);
        let removed = match tokio::time::timeout(
            WRITE_ROW_WAIT,
            self.resources.remove(resource.id(), &resource.name),
        )
        .await
        {
            Ok(removed) => removed,
            Err(_) => Err(DbError::timed_out(
                "the removal of the Resource",
                WRITE_ROW_WAIT,
            )),
        };
        let grants_removed = match removed {
            Ok(resources::Removed::Removed { grants }) => grants,
            Ok(resources::Removed::NoSuchResource) => {
                // Certain: no row. Memory lets it go; the guard is disarmed
                // and no record is owed.
                resource.clear_removal();
                self.resources.forget_removed(resource);
                unsettled.settled();
                return Err(ApiError::NoResource);
            }
            // The guard forgets what memory knows: the commit may land. If
            // it does, a reading finds no row and owes the record.
            Err(error) => return Err(error.into()),
        };
        resource.clear_removal();
        let held = self.resources.forget_removed(resource);
        unsettled.settled();
        // The record is written once the removal is in force, before the
        // cleaning: a request given up meanwhile still has it.
        // Written once for the removal: a reading that found the row gone
        // before `clear_removal` has written it already.
        resource.report_removal(user.id.as_str());
        let directory_cleaned = match resource.kind {
            // Cleaned only while the directory is held (`forget_removed`):
            // without the hold it is left, and the answer says so.
            ResourceKind::Storage => Some(match (resource.storage(), &held) {
                (Some(directory), Some(_held)) => {
                    directory.clean(std::time::Duration::from_secs(5)).await
                }
                _ => false,
            }),
            ResourceKind::Postgres => None,
        };
        drop(held);
        Ok(Answer::json(
            StatusCode::OK,
            &RemoveView {
                name: Cow::Borrowed(resource.name.as_str()),
                kind: resource.kind,
                grants_removed,
                declared_by: declared,
                declared_by_more,
                directory_cleaned,
            },
        ))
    }

    /// `PATCH /v1/resources/<name>` (blackbox/CONTRACT.md, "Resources and
    /// Grants in full: Changing a Resource's description, owner and
    /// contact"): at least one of the three, each as registration takes it,
    /// other members ignored; one transaction that takes the row's lock
    /// first; the answer is the administrators' view; the record
    /// `resource-changed`.
    async fn patch_resource(
        &self,
        user: &User,
        resource: &resources::Resource,
        body: ApiJson<PatchIn>,
    ) -> Result<Answer, ApiError> {
        let change = body
            .read()?
            .into_change()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: PATCH_FORM,
            })?;
        // One write of this Resource at a time, from before the row's
        // transaction to memory; a future given up here forgets what memory
        // knows (H1's guard). The check that the program knows it is made
        // under this turn.
        let Some(turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Changing,
            )));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(resource, resources::read_back_deadline())
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Err(ApiError::NoResource),
                resources::ReadBack::Unknown => {
                    return Err(ApiError::grants_unknown(&resource.name));
                }
            }
        }
        let mut unsettled = resources::Unsettled::new(&self.resources, resource);
        let written = match tokio::time::timeout(
            WRITE_ROW_WAIT,
            self.resources.change_texts(
                resource.id(),
                &resource.name,
                change.description.as_deref(),
                change.owner.as_deref(),
                change.contact.as_deref(),
            ),
        )
        .await
        {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out(
                "the change of the Resource's row",
                WRITE_ROW_WAIT,
            )),
        };
        let texts = match written {
            Ok(Some(texts)) => texts,
            Ok(None) => {
                // Certain: no row. Memory lets it go; the guard is disarmed.
                self.resources.forget_removed(resource);
                unsettled.settled();
                return Err(ApiError::NoResource);
            }
            // The guard forgets what memory knows: the commit may land
            // after this answer.
            Err(error) => return Err(error.into()),
        };
        resource.set_texts(texts);
        unsettled.settled();
        let fields: Vec<&str> = change.fields();
        log::report(&ResourceChanged {
            resource: &resource.name,
            fields,
            by: user.id.as_str(),
        });
        // The answer is the view, as it is now; the Grants, if memory did
        // not know them, are read back within the request's bound, under
        // the turn this write still holds.
        match self
            .resources
            .read_back_locked(resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Err(ApiError::NoResource),
            resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(&resource.name)),
        }
        match self.admin_resource_view_after_commit(resource, turn).await {
            Some(view) => Ok(Answer::json(StatusCode::OK, &view)),
            None => Err(ApiError::grants_unknown(&resource.name)),
        }
    }

    /// `PUT /v1/resources/<name>/connection`: the checks on the logins
    /// given (and on every login when the address changes), then one
    /// transaction that takes the row's lock first, seals the new
    /// connection for the row and swaps the pools (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: Replacing a Resource's logins").
    async fn replace_logins(
        &self,
        user: &User,
        resource: &resources::Resource,
        body: ApiJson<LoginsIn>,
    ) -> Result<Answer, ApiError> {
        let change = body
            .read()?
            .into_change()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: LOGINS_FORM,
            })?;
        if !self.resources.has_vault() {
            return Err(ApiError::NoSecretKey(Sealing::Replacement));
        }
        // A replacement of a Resource the program is still finding out reads
        // its row back first, within the contract's 1 second; when it still
        // does not know, nothing is written and it is asked again.
        if !resource.grants_known() {
            match self
                .resources
                .read_back(resource, resources::read_back_deadline())
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Err(ApiError::NoResource),
                resources::ReadBack::Unknown => {
                    return Err(ApiError::grants_unknown(&resource.name));
                }
            }
        }
        let snapshot = resource
            .connection_snapshot()
            .ok_or(ApiError::WrongKind(WrongKind::IsStorage))?;
        let current = snapshot.served();
        let new = match current {
            Some(current) => resources::Connection::new(
                match &change.host {
                    Some(host) => host.clone(),
                    None => resources::DatabaseHost::new(current.host())
                        .map_err(|_| ApiError::Internal)?,
                },
                change.port.unwrap_or_else(|| current.port()),
                change
                    .database
                    .clone()
                    .unwrap_or_else(|| current.database().to_owned()),
                change
                    .read
                    .clone()
                    .unwrap_or_else(|| current.read_login().clone()),
                match &change.write {
                    Some(write) => write.clone(),
                    None => current.write_login().cloned(),
                },
                match &change.structure {
                    Some(structure) => structure.clone(),
                    None => current.structure_login().cloned(),
                },
            ),
            None => {
                // Not served: a whole connection and nothing less.
                let mut missing: Vec<&str> = Vec::new();
                if change.host.is_none() {
                    missing.push("host");
                }
                if change.port.is_none() {
                    missing.push("port");
                }
                if change.database.is_none() {
                    missing.push("database");
                }
                if change.read.is_none() {
                    missing.push("read");
                }
                let Some(host) = change.host.clone().filter(|_| missing.is_empty()) else {
                    return Err(ApiError::ConnectionIncomplete(missing));
                };
                resources::Connection::new(
                    host,
                    change.port.unwrap_or_default(),
                    change.database.clone().unwrap_or_default(),
                    change
                        .read
                        .clone()
                        .unwrap_or_else(|| resources::Login::new(String::new(), String::new())),
                    change.write.clone().unwrap_or_default(),
                    change.structure.clone().unwrap_or_default(),
                )
            }
        };
        // The logins connected: the given ones, or every one when the
        // address changes (or when a whole connection is given).
        let address_changed =
            change.host.is_some() || change.port.is_some() || change.database.is_some();
        let only: Vec<AccessLevel> = if current.is_none() || address_changed {
            new.logins()
        } else {
            let mut only = Vec::new();
            if change.read.is_some() {
                only.push(AccessLevel::Read);
            }
            if change.write.is_some() && new.write_login().is_some() {
                only.push(AccessLevel::Write);
            }
            if change.structure.is_some() && new.structure_login().is_some() {
                only.push(AccessLevel::Structure);
            }
            only
        };
        let Ok(_checking) = self.checks.try_acquire() else {
            return Err(ApiError::ChecksBusy);
        };
        let checked = match tokio::time::timeout(CHECK_WHOLE, new.check_logins(&only)).await {
            Ok(checked) => checked,
            Err(_) => resources::Checked {
                failures: only
                    .iter()
                    .map(|login| resources::Failure::timed_out(*login))
                    .collect(),
                warnings: Vec::new(),
            },
        };
        if !checked.failures.is_empty() {
            for failure in &checked.failures {
                log::report(&ResourceLoginFailed {
                    resource: &resource.name,
                    login: failure.login,
                    why: failure.why,
                });
            }
            return Err(ApiError::LoginFailed(checked.failures));
        }
        // The check holds no lock; the turn is taken after it, before the
        // row's transaction, and held until memory is what was written. The
        // check that the program knows the Resource is repeated under it.
        let Some(turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Changing,
            )));
        };
        if !resource.grants_known() {
            // The logins were checked on what memory held before the
            // program found the Resource out: nothing is written, whichever
            // the reading found (a row gone is the write that finds no row).
            let reading = self
                .resources
                .read_back_locked(resource, resources::read_back_deadline())
                .await;
            if reading == resources::ReadBack::Removed {
                return Err(ApiError::NoResource);
            }
            return Err(ApiError::Unavailable(Unavailable::LoginsMovedWhileChecked));
        }
        let mut unsettled = resources::Unsettled::new(&self.resources, resource);
        let written = match tokio::time::timeout(
            WRITE_ROW_WAIT,
            self.resources.replace_connection(snapshot, &new),
        )
        .await
        {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out(
                "the replacement of the Resource's logins",
                WRITE_ROW_WAIT,
            )),
        };
        match written {
            Ok(resources::Replaced::Replaced) => {}
            Ok(resources::Replaced::NoSuchResource) => {
                self.resources.forget_removed(resource);
                unsettled.settled();
                return Err(ApiError::NoResource);
            }
            Ok(resources::Replaced::ChangedMeanwhile) => {
                // Certain: another write's logins are the ones the row has;
                // nothing of this one was written.
                unsettled.settled();
                return Err(ApiError::ChangedMeanwhile(Meanwhile::Logins));
            }
            // The guard forgets what memory knows: the commit may land
            // after this answer.
            Err(error) => return Err(error.into()),
        }
        self.resources.install_connection(resource, new);
        unsettled.settled();
        log::report(&ResourceLoginsReplaced {
            resource: &resource.name,
            members: &change.members,
            by: user.id.as_str(),
        });
        for warning in &checked.warnings {
            log::report(&ResourceLoginWarning {
                resource: &resource.name,
                login: warning.login,
                reason: warning.reason,
            });
        }
        match self
            .resources
            .read_back_locked(resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Err(ApiError::NoResource),
            resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(&resource.name)),
        }
        match self.admin_resource_view_after_commit(resource, turn).await {
            Some(view) => Ok(Answer::json(
                StatusCode::OK,
                &AdminChangedView {
                    resource: view,
                    warnings: checked.warnings,
                },
            )),
            None => Err(ApiError::grants_unknown(&resource.name)),
        }
    }

    /// `PUT /v1/resources/<name>/connection` (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: Replacing a Resource's logins").
    async fn connection(
        &self,
        user: &User,
        name: &ResourceName,
        body: ApiJson<LoginsIn>,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        if resource.kind == ResourceKind::Storage {
            return Err(ApiError::WrongKind(WrongKind::IsStorage));
        }
        self.replace_logins(user, &resource, body).await
    }

    /// `PUT /v1/resources/<name>/location` (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: A Storage Resource's location"): the
    /// registration's directory checks in the same order, save that the
    /// Resource's own directory is not another's; one transaction that
    /// takes the row's lock first; memory takes the new directory once the
    /// row is written; the old directory's marker and empty staging are
    /// removed, never a file.
    async fn location(
        &self,
        user: &User,
        name: &ResourceName,
        body: ApiJson<LocationIn>,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        if resource.kind != ResourceKind::Storage {
            return Err(ApiError::WrongKind(WrongKind::IsDatabase));
        }
        let directory = body.read()?.directory();
        let Some(root) = &self.storage.root else {
            return Err(ApiError::StorageRefused(
                storage::directory::Refused::NotConfigured,
            ));
        };
        // One write of this Resource at a time; the check that the program
        // knows it is made under that turn, in the reading this write is.
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Changing,
            )));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(&resource, resources::read_back_deadline())
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Err(ApiError::NoResource),
                resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(name)),
            }
        }
        let Some(current) = resource.storage() else {
            return Err(ApiError::NoResource);
        };
        let location_now = AdminLocation {
            backend: Backend::Directory,
            directory: current.path().to_string_lossy().into_owned(),
        };
        // The same directory again, as a registration takes it (one `/` at
        // its end dropped, and no more): nothing is written at all.
        let same = crate::storage::directory::segments_of(&directory).is_some_and(|asked| {
            crate::storage::directory::segments_of(&current.path().to_string_lossy())
                .is_some_and(|own| asked == own)
        });
        if same {
            if let Some(pending) = resource.take_location_change() {
                log::report(&resources::ResourceLocationChanged {
                    resource: name,
                    by: &pending.by,
                });
            }
            return Ok(Answer::json(
                StatusCode::OK,
                &LocationChangedView {
                    resource: Cow::Borrowed(name),
                    location: location_now,
                    changed: false,
                    files_moved: false,
                    message: Cow::Borrowed(
                        "the Resource is already on this directory: nothing was written; its files stay where they are",
                    ),
                },
            ));
        }
        let resources = Arc::clone(&self.resources);
        let own = current.path().to_path_buf();
        let prepared = match root
            .prepare(
                &self.storage.files,
                name,
                &directory,
                Some(current.path()),
                move || {
                    resources
                        .storage_taken()
                        .into_iter()
                        .filter(|taken| taken.path != own)
                        .collect()
                },
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(refused) => return Err(ApiError::StorageRefused(refused)),
        };
        let new = storage::Location::Directory {
            directory: prepared.directory.to_string_lossy().into_owned(),
        };
        let new_path = prepared.directory.clone();
        // Recorded before the statement is sent: a request its sender gives
        // up owes the same record and cleaning as one whose answer is lost.
        let ours = resource.expect_location_change_if_none_for(
            user.id.as_str(),
            new_path.clone(),
            prepared.made(),
        );
        // Given back when this function ends, or when the request is given
        // up while the write is on its way.
        let _claim = root.claim_guard(prepared.claim());
        let mut unsettled = resources::Unsettled::new(&self.resources, &resource);
        let written = match tokio::time::timeout(
            WRITE_ROW_WAIT,
            self.resources
                .change_location(resource.id(), &resource.name, current.path(), &new),
        )
        .await
        {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out(
                "the change of the Resource's location",
                WRITE_ROW_WAIT,
            )),
        };
        match written {
            Ok(resources::LocationChanged::Changed) => {
                unsettled.settled();
                resource.clear_location_change();
                let backend = storage::Directory::registered(
                    name,
                    &prepared.directory,
                    Arc::clone(&prepared.opened),
                    self.storage.root.clone(),
                    &self.storage.files,
                );
                resource.install_location(backend);
                // The record is written before the cleaning: a request given
                // up meanwhile still has the record of the change in force.
                log::report(&resources::ResourceLocationChanged {
                    resource: name,
                    by: user.id.as_str(),
                });
                current.clean(std::time::Duration::from_secs(5)).await;
                Ok(Answer::json(
                    StatusCode::OK,
                    &LocationChangedView {
                        resource: Cow::Borrowed(name),
                        location: AdminLocation {
                            backend: Backend::Directory,
                            directory: new_path.to_string_lossy().into_owned(),
                        },
                        changed: true,
                        files_moved: false,
                        message: Cow::Borrowed(
                            "the files of the old directory stay where they are, and the new directory must hold the files the Resource is to have; nothing was moved",
                        ),
                    },
                ))
            }
            Ok(resources::LocationChanged::Same) => {
                unsettled.settled();
                let backend = storage::Directory::registered(
                    name,
                    &prepared.directory,
                    Arc::clone(&prepared.opened),
                    self.storage.root.clone(),
                    &self.storage.files,
                );
                resource.install_location(backend);
                // Only a pending an earlier request left owes a record; this
                // request's own is cleared without one, as it wrote nothing.
                let pending = resource.take_location_change();
                if !ours && let Some(pending) = pending {
                    log::report(&resources::ResourceLocationChanged {
                        resource: name,
                        by: &pending.by,
                    });
                }
                current.clean(std::time::Duration::from_secs(5)).await;
                Ok(Answer::json(
                    StatusCode::OK,
                    &LocationChangedView {
                        resource: Cow::Borrowed(name),
                        location: AdminLocation {
                            backend: Backend::Directory,
                            directory: new_path.to_string_lossy().into_owned(),
                        },
                        changed: false,
                        files_moved: false,
                        message: Cow::Borrowed(
                            "the Resource is already on this directory: nothing was changed; its files stay where they are",
                        ),
                    },
                ))
            }
            Ok(resources::LocationChanged::ChangedMeanwhile) => {
                unsettled.settled();
                // Only this request's own: one an earlier request left is
                // settled by the reading that finds it out.
                if ours {
                    resource.clear_location_change();
                }
                root.undo(&self.storage.files, prepared).await;
                Err(ApiError::ChangedMeanwhile(Meanwhile::Location))
            }
            Ok(resources::LocationChanged::NoSuchResource) => {
                unsettled.settled();
                resource.clear_location_change();
                root.undo(&self.storage.files, prepared).await;
                self.resources.forget_removed(&resource);
                Err(ApiError::NoResource)
            }
            Err(error) => {
                // The answer is lost: memory forgets, and the row is read
                // back to know whether the change landed. What the change
                // made in the new directory is undone when it did not; the
                // record and the old directory's cleaning happen in that
                // reading, before this answer.
                unsettled.settled();
                self.resources.write_failed(&resource);
                let state = self
                    .resources
                    .read_back_locked(&resource, resources::read_back_deadline())
                    .await;
                if state == resources::ReadBack::Removed {
                    // The row is gone: the new directory is not the
                    // Resource's; what the change made there goes.
                    root.undo(&self.storage.files, prepared).await;
                }
                Err(error.into())
            }
        }
    }

    /// `GET /v1/resources/<name>/grants`.
    async fn grants_listed(&self, name: &ResourceName) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        match self
            .resources
            .read_back(&resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Err(ApiError::NoResource),
            resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(name)),
        }
        let Some(GrantsPage {
            entries: grants,
            more: grants_more,
        }) = resource.grants_page(MAX_GRANTS_LISTED)
        else {
            return Err(ApiError::grants_unknown(name));
        };
        let people = self
            .resources
            .people(grants.iter().map(|entry| &entry.holder))
            .await?;
        let view = GrantsView {
            grants: grants
                .iter()
                .map(|entry| GrantView {
                    holder: HolderView::of(&entry.holder, people.shown(&entry.holder)),
                    access: entry.level,
                    granted_by: entry.granted_by.as_deref().map(Cow::Borrowed),
                    granted_at: entry.granted_at,
                })
                .collect(),
            grants_more,
        };
        Ok(Answer::json(StatusCode::OK, &view))
    }

    /// The page of the Dashboard that asks a person to confirm `write` to
    /// everyone on `name`, whole.
    fn everyone_write_page(&self, name: &ResourceName) -> String {
        let host = format!("{}.{}", crate::origin::DASHBOARD_NAME, self.domain);
        let mut page = self.signing.public.origin(&host, None);
        page.push_str(&(self.signing.everyone_write_page)(name.as_str()));
        page
    }

    /// `POST /v1/resources/<name>/grants`: the Resource found first, then
    /// the body read; `write` to everyone without the Resource's name typed
    /// again is `confirmation-needed` before anything is read or written.
    async fn grant_given(
        &self,
        user: &User,
        name: &ResourceName,
        body: ApiJson<GrantIn>,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        let GrantAsked {
            holder,
            level,
            confirm,
        } = body
            .read()?
            .into_grant()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: GRANT_FORM,
            })?;
        if !resources::level_allowed(resource.kind, level) {
            return Err(ApiError::Invalid {
                problem: FormProblem::Fixed(
                    "access is not read or write: a Storage Resource has two levels, read and write",
                ),
                form: GRANT_FORM,
            });
        }
        let confirmed =
            match resources::confirmation(&holder, level, &resource.name, confirm.as_deref()) {
                resources::Confirmation::NotNeeded(confirmed)
                | resources::Confirmation::Confirmed(confirmed) => confirmed,
                resources::Confirmation::Needed | resources::Confirmation::Wrong => {
                    return Err(ApiError::ConfirmationNeeded {
                        resource: resource.name.clone(),
                        page: self.everyone_write_page(&resource.name),
                    });
                }
            };
        let granted = self
            .resources
            .write_grant(
                &resource,
                holder,
                resources::GrantWrite::Set(confirmed),
                user.id.as_str(),
            )
            .await?;
        match granted {
            GrantWritten::Written(change) => {
                // The Grant has committed: a failed read of the holder's
                // name answers it null, not a `503` for a change made.
                let people = self
                    .resources
                    .people_after_commit(std::iter::once(&change.holder))
                    .await;
                Ok(Answer::json(
                    StatusCode::OK,
                    &GrantSet {
                        resource: Cow::Borrowed(&resource.name),
                        holder: HolderView::of(&change.holder, people.shown(&change.holder)),
                        access: level,
                        changed: change.changed,
                        was: change.was,
                    },
                ))
            }
            GrantWritten::TooMany => Err(ApiError::TooMany(Full::Grants)),
            GrantWritten::AmbiguousEmail(email) => Err(ApiError::AmbiguousEmail(email)),
            GrantWritten::UnknownGroup(named) => Err(ApiError::UnknownGroup(named)),
            GrantWritten::NoSuchResource => Err(ApiError::NoResource),
            GrantWritten::Unknown => Err(ApiError::grants_unknown(&resource.name)),
            GrantWritten::Busy => Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Changing,
            ))),
        }
    }

    /// `DELETE /v1/resources/<name>/grants/<group>`
    /// (blackbox/CONTRACT.md, "Resources and Grants in full: Revoking a
    /// Grant"): the Group decoded after the path is split (so a `%2F` is
    /// one segment), `404` before it is looked at, then one transaction
    /// under the Resource's write turn that answers what it held.
    async fn revoke_grant(
        &self,
        user: &User,
        name: &ResourceName,
        group: Result<GroupPath, ApiError>,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        let GroupPath(group) = group?;
        self.revoked(
            user,
            &resource,
            Asked::Entry(crate::who::Named::Group(group)),
        )
        .await
    }

    /// `DELETE /v1/resources/<name>/grants?<who>` (blackbox/CONTRACT.md,
    /// "A Grant is given to a person, a Group or everyone: Revoking"):
    /// `404` first, then the query, then the revoke as by the path.
    async fn revoke_holder(
        &self,
        user: &User,
        name: &ResourceName,
        query: Result<HolderQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;
        let holder = query?
            .holder()
            .map_err(|problem| ApiError::BadQuery(problem.0.to_owned()))?;
        self.revoked(user, &resource, holder).await
    }

    /// One revoke of the Grant `holder` names on `resource`, answered.
    async fn revoked(
        &self,
        user: &User,
        resource: &resources::Resource,
        holder: Asked,
    ) -> Result<Answer, ApiError> {
        let revoked = self
            .resources
            .write_grant(
                resource,
                holder,
                resources::GrantWrite::Revoke,
                user.id.as_str(),
            )
            .await?;
        match revoked {
            // The holder as it was named: no person's `name` or `email`
            // (contract: `{ "resource", <holder>, "changed", "was" }`).
            GrantWritten::Written(change) => {
                // The revoke has committed. A person's details are not in
                // this answer, so none is read; a directory Group's name is,
                // and a failed read answers it null, not a `503`.
                let people = if change.holder.is_person() {
                    crate::who::People::default()
                } else {
                    self.resources
                        .people_after_commit(std::iter::once(&change.holder))
                        .await
                };
                Ok(Answer::json(
                    StatusCode::OK,
                    &GrantRevoked {
                        resource: Cow::Borrowed(&resource.name),
                        holder: HolderView::bare_named(
                            &change.holder,
                            people.shown(&change.holder),
                        ),
                        changed: change.changed,
                        was: change.was,
                    },
                ))
            }
            GrantWritten::TooMany => Err(ApiError::TooMany(Full::Grants)),
            GrantWritten::AmbiguousEmail(email) => Err(ApiError::AmbiguousEmail(email)),
            GrantWritten::UnknownGroup(named) => Err(ApiError::UnknownGroup(named)),
            GrantWritten::NoSuchResource => Err(ApiError::NoResource),
            GrantWritten::Unknown => Err(ApiError::grants_unknown(&resource.name)),
            GrantWritten::Busy => Err(ApiError::Unavailable(Unavailable::ResourceBusy(
                Stopped::Changing,
            ))),
        }
    }

    /// `GET /v1/resources/<name>/structure` (blackbox/CONTRACT.md, "Pulling
    /// a Resource's structure", "Pulling a Storage Resource, checking and
    /// deploying"): the Authorization decision with `structure` needed; the
    /// Operation log entry written before anything is sent to the shared
    /// database, and completed after; the pull (crate::structure) within its
    /// time and bytes. A Storage Resource answers what a pull needs of it:
    /// its name, kind, the User's Grant and whom to ask, and no structure.
    async fn structure(
        &self,
        user: &User,
        request: &str,
        name: &ResourceName,
    ) -> Result<Answer, ApiError> {
        let resource = self.found(name).await?;

        match self
            .resources
            .read_back(&resource, resources::read_back_deadline())
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Err(ApiError::NoResource),
            resources::ReadBack::Unknown => return Err(ApiError::grants_unknown(name)),
        }
        let groups = user.group_names();
        // The decision, the level held and the Grant that decided, owned:
        // the entry is written after the lock on the Grants is let go (one
        // copy of an id or a Group).
        let membership = self.resources.membership();
        let decided = resource.with_grants(
            user.id.as_str(),
            &groups,
            &membership,
            |grants, platform_groups| {
                let decision = authz::decide(&authz::Question {
                    request_in_flight: true,
                    actor: authz::Actor::User,
                    user: user.id.as_str(),
                    own_database: false,
                    groups: &groups,
                    platform_groups,
                    // No Application declares a pull: the Builder asks for the
                    // structure, which is what the pull needs.
                    declared: Some(authz::AccessLevel::Structure),
                    registered: true,
                    grants,
                    needed: authz::AccessLevel::Structure,
                });
                let held = authz::held(
                    authz::Whom {
                        user: user.id.as_str(),
                        groups: &groups,
                        platform_groups,
                    },
                    grants,
                );
                PullDecided {
                    allowed: match decision {
                        authz::Decision::Allow { .. } => Pulled::Allowed,
                        authz::Decision::Refuse(_) => Pulled::Refused,
                    },
                    held: held.map(|held| held.level),
                    through: held.map(|held| NamedView::of_holder(held.through).into_owned()),
                }
            },
        );
        let Some(PullDecided {
            allowed,
            held,
            through,
        }) = decided
        else {
            return Err(ApiError::grants_unknown(name));
        };
        let pull = Pull {
            request,
            user: &user.id,
            resource: name,
            through: through.as_ref(),
        };
        if allowed == Pulled::Refused {
            if let Err(error) = self.log.refused_structure(&pull).await {
                return Err(error.into());
            }
            return Err(ApiError::NoGrant {
                resource: name.clone(),
                contact: resource.contact().as_ref().to_owned(),
            });
        }
        // A Storage Resource has no structure to pull: the answer is the
        // Resource and the User's Grant, and nothing of a database
        // (blackbox/CONTRACT.md, "Pulling a Storage Resource, checking and
        // deploying"). Its entry is the pull's.
        if resource.kind == ResourceKind::Storage {
            let id = match self.log.begin_structure(&pull).await {
                Ok(id) => id,
                Err(error) => return Err(error.into()),
            };
            // From the entry written to the answer, as a database's pull is
            // measured; there is no file work in it.
            let started = tokio::time::Instant::now();
            let answer = Answer::json(
                StatusCode::OK,
                &StorageStructureView {
                    resource: Cow::Borrowed(name),
                    kind: ResourceKind::Storage,
                    your_access: held,
                    contact: Cow::Owned(resource.contact().to_string()),
                },
            );
            let took = started.elapsed();
            let ending = Ending {
                outcome: Outcome::Allowed,
                error: None,
                rows: None,
                duration: Some(took),
                began_nothing: false,
            };
            if let Err(error) = self.log.finish(id, &ending).await {
                log::report(&OperationLogUnwritten {
                    resource: name,
                    error: error.to_string(),
                });
            }
            return Ok(answer);
        }
        // Taken before the entry is written and anything is sent; held to the
        // end of this function, or given back as its future is dropped.
        let pulling = resource.pulling();
        let id = match self.log.begin_structure(&pull).await {
            Ok(id) => id,
            Err(error) => return Err(error.into()),
        };
        let Some(_pulling) = pulling else {
            let ending = Ending {
                outcome: Outcome::Failed,
                error: Some(structure::BUSY),
                rows: None,
                duration: None,
                began_nothing: false,
            };
            if let Err(error) = self.log.finish(id, &ending).await {
                log::report(&OperationLogUnwritten {
                    resource: name,
                    error: error.to_string(),
                });
            }
            return Err(ApiError::PullFailed(PullFailed::Busy(name.clone())));
        };
        let started = tokio::time::Instant::now();
        let pulled = match resource.structure_and_roles() {
            Some(target) => {
                structure::pull(
                    &target.pool,
                    name,
                    &target.read_role,
                    target.write_role.as_deref(),
                )
                .await
            }
            // Not reached: every served database has both, and a Storage
            // Resource was answered above.
            None => Err(structure::Failed::Unavailable),
        };
        let took = started.elapsed();
        let answer = pulled.and_then(|pulled| {
            let answer = Answer::json(
                StatusCode::OK,
                &StructureView {
                    resource: Cow::Borrowed(name),
                    kind: ResourceKind::Postgres,
                    fingerprint: Cow::Borrowed(pulled.fingerprint.as_str()),
                    your_access: held,
                    schema_ts: Cow::Borrowed(&pulled.schema_ts),
                    unsupported: Cow::Borrowed(&pulled.unsupported),
                    standin_sql: Cow::Borrowed(&pulled.standin_sql),
                    contact: Cow::Owned(resource.contact().to_string()),
                    hidden: pulled.hidden,
                },
            );
            if answer.body.len() > structure::MAX_BYTES {
                Err(structure::Failed::TooLarge)
            } else {
                Ok(answer)
            }
        });
        let ending = match &answer {
            Ok(_) => Ending {
                outcome: Outcome::Allowed,
                error: None,
                rows: None,
                duration: Some(took),
                began_nothing: false,
            },
            Err(failed) => Ending {
                outcome: Outcome::Failed,
                error: Some(failed.word()),
                rows: None,
                duration: (*failed != structure::Failed::Unavailable).then_some(took),
                began_nothing: false,
            },
        };
        if let Err(error) = self.log.finish(id, &ending).await {
            log::report(&OperationLogUnwritten {
                resource: name,
                error: error.to_string(),
            });
        }
        answer.map_err(|failed| {
            let name = name.clone();
            ApiError::PullFailed(match failed {
                structure::Failed::TooLarge => PullFailed::TooLarge(name),
                structure::Failed::Time => PullFailed::Time(name),
                structure::Failed::Unavailable => PullFailed::Unreachable(name),
            })
        })
    }

    /// Every Resource, by name, as `GET /v1/resources` reads them: the
    /// Grants memory does not know now read back first, all within one
    /// limit; `Err` with the name of the first Resource whose Grants still
    /// cannot be told (nothing is said of them on a guess).
    pub(crate) async fn known_resources(
        &self,
    ) -> Result<Vec<Arc<resources::Resource>>, GrantsUnknown> {
        let all = self.resources.list();
        let deadline = resources::read_back_deadline();
        let mut known = Vec::with_capacity(all.len());
        for resource in all {
            match self.resources.read_back(&resource, deadline).await {
                resources::ReadBack::Known => known.push(resource),
                resources::ReadBack::Removed => {}
                resources::ReadBack::Unknown => return Err(GrantsUnknown(resource.name.clone())),
            }
        }
        Ok(known)
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};
    use crate::resources::{ResourceLocationChanged, ResourceRemoved, WarningReason};

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        pin(
            &ResourceLoginFailed {
                resource: &"db".into(),
                login: AccessLevel::Read,
                why: ProbeWhy::TimedOut,
            },
            Severity::Warn,
            r#"{"event":"resource-login-failed","login":"read","resource":"db","time_ms":0,"why":"timed-out"}"#,
        );
        pin(
            &ResourceLoginWarning {
                resource: &"db".into(),
                login: AccessLevel::Structure,
                reason: WarningReason::StructureLoginCanRead,
            },
            Severity::Warn,
            r#"{"event":"resource-login-warning","login":"structure","reason":"structure-login-can-read","resource":"db","time_ms":0}"#,
        );
        pin(
            &ResourceRegistered {
                resource: &"db".into(),
                kind: "postgres",
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"resource-registered","kind":"postgres","resource":"db","time_ms":0}"#,
        );
        pin(
            &ResourceChanged {
                resource: &"db".into(),
                fields: vec!["description", "owner"],
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"resource-changed","fields":["description","owner"],"resource":"db","time_ms":0}"#,
        );
        pin(
            &ResourceLoginsReplaced {
                resource: &"db".into(),
                members: &["host", "read"],
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"resource-logins-replaced","members":["host","read"],"resource":"db","time_ms":0}"#,
        );
        pin(
            &OperationLogUnwritten {
                resource: &"db".into(),
                error: "e".into(),
            },
            Severity::Error,
            r#"{"error":"e","event":"operation-log-unwritten","resource":"db","time_ms":0}"#,
        );
        pin(
            &ResourceRemoved {
                resource: &"db".into(),
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"resource-removed","resource":"db","time_ms":0}"#,
        );
        pin(
            &ResourceLocationChanged {
                resource: &"files".into(),
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"resource-location-changed","resource":"files","time_ms":0}"#,
        );
    }
}
