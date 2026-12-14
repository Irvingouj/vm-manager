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
    LocationChangedView, RegisteredView, RemoveView, ResourceRead, ResourceView, ResourcesView,
    StorageStructureView, StructureView,
};
use super::{Api, ApiHost, MAX_GRANTS_LISTED};
use crate::answer::Answer;
use crate::log;
use crate::oplog::{Ending, Outcome, Pull};
use crate::resource_changes::{Cleanup, Refused, Registration, Relocated, RemovedResource, Source};
use crate::resource_name::ResourceName;
use crate::resources::{self, GrantWritten, GrantsPage, ResourceKind};
use crate::structure;
use crate::user::User;
use crate::who::{Asked, HolderView, NamedView};

impl From<Refused> for ApiError {
    fn from(refusal: Refused) -> Self {
        match refusal {
            Refused::Database(error) => Self::from(error),
            Refused::RegistrationNeedsKey => Self::NoSecretKey(Sealing::Registration),
            Refused::ReplacementNeedsKey => Self::NoSecretKey(Sealing::Replacement),
            Refused::Taken => Self::NameTaken(Taken::Resource),
            Refused::Full => Self::TooMany(Full::Resources),
            Refused::ChecksBusy => Self::ChecksBusy,
            Refused::LoginFailed(failures) => Self::LoginFailed(failures),
            Refused::Storage(reason) => Self::StorageRefused(reason),
            Refused::Missing => Self::NoResource,
            Refused::IsStorage => Self::WrongKind(WrongKind::IsStorage),
            Refused::IsDatabase => Self::WrongKind(WrongKind::IsDatabase),
            Refused::Unknown(name) => Self::Unavailable(Unavailable::GrantsUnknown(name)),
            Refused::Changing => Self::Unavailable(Unavailable::ResourceBusy(Stopped::Changing)),
            Refused::Removing => Self::Unavailable(Unavailable::ResourceBusy(Stopped::Removing)),
            Refused::Incomplete(fields) => Self::ConnectionIncomplete(fields),
            Refused::LoginsMovedWhileChecked => {
                Self::Unavailable(Unavailable::LoginsMovedWhileChecked)
            }
            Refused::LoginsChanged => Self::ChangedMeanwhile(Meanwhile::Logins),
            Refused::LocationChanged => Self::ChangedMeanwhile(Meanwhile::Location),
        }
    }
}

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
    let commands = host.api().changes.by(administrator.approval()?);
    let new = body.into_register().map_err(|problem| ApiError::Invalid {
        problem,
        form: RESOURCE_FORM,
    })?;
    // The form's refusals precede invalid-name.
    let (ToRegister::Database { name, .. } | ToRegister::Storage { name, .. }) = &new;
    let name = ResourceName::new(name).map_err(|_| ApiError::InvalidResourceName)?;
    let (registration, source) = match new {
        ToRegister::Database {
            description,
            owner,
            contact,
            connection,
            ..
        } => (
            Registration {
                name,
                description,
                owner,
                contact,
            },
            Source::Database(connection),
        ),
        ToRegister::Storage {
            description,
            owner,
            contact,
            directory,
            ..
        } => (
            Registration {
                name,
                description,
                owner,
                contact,
            },
            Source::Directory(directory),
        ),
    };
    let added = commands.register(registration, source).await?;
    Ok(Answer::json(
        StatusCode::CREATED,
        &RegisteredView {
            resource: ResourceView::of(&added.resource),
            warnings: Cow::Borrowed(&added.warnings),
        },
    ))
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
    let commands = api.changes.by(administrator.approval()?);
    let resource = api.found(&name).await?;
    let change = body
        .read()?
        .into_change()
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: PATCH_FORM,
        })?;
    let after = commands.patch(&resource, change).await?;
    Ok(Answer::json(
        StatusCode::OK,
        &api.admin_resource_view_after_commit(&resource, &after),
    ))
}

/// `DELETE /v1/resources/<name>`, by a Platform administrator.
pub(super) async fn remove<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let commands = api.changes.by(administrator.approval()?);
    let resource = api.found(&name).await?;
    let removal = commands.remove(&resource, &api.registry).await?;
    let (kind, directory_cleaned) = match removal.removed {
        RemovedResource::Database => (ResourceKind::Postgres, None),
        RemovedResource::Storage(Cleanup::Cleaned) => (ResourceKind::Storage, Some(true)),
        RemovedResource::Storage(Cleanup::Left) => (ResourceKind::Storage, Some(false)),
    };
    Ok(Answer::json(
        StatusCode::OK,
        &RemoveView {
            name: Cow::Borrowed(resource.name.as_str()),
            kind,
            grants_removed: removal.grants_removed,
            declared_by: removal.declared_by,
            declared_by_more: removal.declared_by_more,
            directory_cleaned,
        },
    ))
}

/// `PUT /v1/resources/<name>/connection`, by a Platform administrator.
pub(super) async fn connection<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<LoginsIn>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let commands = api.changes.by(administrator.approval()?);
    let resource = api.found(&name).await?;
    if resource.kind == ResourceKind::Storage {
        return Err(ApiError::WrongKind(WrongKind::IsStorage));
    }
    let change = body
        .read()?
        .into_change()
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: LOGINS_FORM,
        })?;
    let replaced = commands.replace(&resource, change).await?;
    Ok(Answer::json(
        StatusCode::OK,
        &AdminChangedView {
            resource: api.admin_resource_view_after_commit(&resource, &replaced.view),
            warnings: replaced.warnings,
        },
    ))
}

/// `PUT /v1/resources/<name>/location`, by a Platform administrator.
pub(super) async fn location<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(ResourcePath(name)): Named<ResourcePath>,
    body: ApiJson<LocationIn>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let commands = api.changes.by(administrator.approval()?);
    let resource = api.found(&name).await?;
    if resource.kind != ResourceKind::Storage {
        return Err(ApiError::WrongKind(WrongKind::IsDatabase));
    }
    let result = commands
        .relocate(&resource, body.read()?.directory())
        .await?;
    let changed = matches!(result, Relocated::Changed(_));
    let (directory, message) = match result {
        Relocated::AlreadyThere(directory) => (
            directory,
            "the Resource is already on this directory: nothing was written; its files stay where they are",
        ),
        Relocated::Changed(directory) => (
            directory,
            "the files of the old directory stay where they are, and the new directory must hold the files the Resource is to have; nothing was moved",
        ),
        Relocated::Recovered(directory) => (
            directory,
            "the Resource is already on this directory: nothing was changed; its files stay where they are",
        ),
    };
    Ok(Answer::json(
        StatusCode::OK,
        &LocationChangedView {
            resource: Cow::Borrowed(&name),
            location: AdminLocation {
                backend: Backend::Directory,
                directory,
            },
            changed,
            files_moved: false,
            message: Cow::Borrowed(message),
        },
    ))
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
    use crate::executor::ProbeWhy;
    use crate::log::{Severity, pin};
    use crate::resource_changes::{
        ResourceChanged, ResourceLoginFailed, ResourceLoginWarning, ResourceLoginsReplaced,
        ResourceRegistered,
    };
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
