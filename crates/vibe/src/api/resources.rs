use std::sync::Arc;

use hyper::{Method, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use super::admin::{AdminLocation, AdminResourceView};
use super::forms::{
    GRANT_FORM, LOCATION_FORM, LOGINS_FORM, PATCH_FORM, RESOURCE_FORM, ToRegister, read_grant,
    read_location, read_logins_change, read_resource, read_text_change,
};
use super::wire::{Extras, LoginFailed, LoginFailure, NoGrant};
use super::{Api, MAX_GRANTS_LISTED, no_resource};
use crate::answer::Answer;
use crate::log;
use crate::oplog::Ending;
use crate::platform_db::DbError;
use crate::resources::{
    self, GrantWritten, NewReach, NewResource, Registered, ResourceKind, WRITE_ROW_WAIT,
    is_resource_name,
};
use crate::storage::{self};
use crate::structure;
use crate::user::User;

/// The whole check of a registration's or a replacement's logins: 10
/// seconds (blackbox/CONTRACT.md, "Resources and Grants in full: Bounds").
const CHECK_WHOLE: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest a write waits for the Resource's turn: the bound of a write
/// to the platform database.
const WRITE_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// `409 too-many`: a 1,001st Resource.
fn too_many() -> Answer {
    Answer::error(
        StatusCode::CONFLICT,
        "too-many",
        "the installation holds the 1,000 Resources it may hold: remove one before registering another",
    )
}

/// `503 busy`: two checks are running already.
fn checks_busy() -> Answer {
    Answer::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "busy",
        "two checks of a Resource's logins are running now: nothing was connected or stored; try again shortly",
    )
}

/// `422 login-failed`: every login that failed, in the order read, write,
/// structure, and nothing of what it holds.
fn login_failed(failures: &[resources::Failure]) -> Answer {
    let failed: Vec<LoginFailure> = failures
        .iter()
        .map(|failure| LoginFailure {
            login: failure.login.word().to_owned(),
            why: failure.why.to_owned(),
        })
        .collect();
    let named: Vec<&str> = failures.iter().map(|f| f.login.word()).collect();
    let message = format!(
        "the {} login of the Resource cannot be used: nothing was stored. Look at the role and its password at the shared database, and at the host and port; then register the Resource again",
        named.join(", ")
    );
    Answer::refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        "login-failed",
        &message,
        Extras::LoginFailed(LoginFailed { failed }),
    )
}

/// The answer of a registration: the Resource, and the warnings of its
/// check (always there).
#[derive(Serialize)]
struct RegisteredView<'a> {
    #[serde(flatten)]
    resource: ResourceView<'a>,
    warnings: &'a [Value],
}

/// `503 unavailable`: another change of the Resource holds its turn; nothing
/// was sent.
fn busy_resource() -> Answer {
    Answer::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "another change of this Resource is running now: nothing was changed; try again shortly",
    )
}

/// `409 too-many`: a 1,001st Grant for a Group that held none.
fn too_many_grants() -> Answer {
    Answer::error(
        StatusCode::CONFLICT,
        "too-many",
        "the Resource holds the 1,000 Grants it may hold: revoke one that is no longer needed before giving another",
    )
}

#[derive(Serialize)]
struct RemovedDeclaredBy {
    application: String,
    version: u64,
    access: &'static str,
}

#[derive(Serialize)]
struct LocationChangedView<'a> {
    resource: &'a str,
    location: AdminLocation,
    changed: bool,
    files_moved: bool,
    message: &'a str,
}

#[derive(Serialize)]
struct RemoveView<'a> {
    name: &'a str,
    kind: &'static str,
    grants_removed: u64,
    declared_by: Vec<RemovedDeclaredBy>,
    declared_by_more: u64,
    directory_cleaned: Option<bool>,
}

/// The answer of a replacement: the administrators' view and the warnings
/// of the check.
#[derive(Serialize)]
struct AdminChangedView {
    #[serde(flatten)]
    resource: AdminResourceView,
    warnings: Vec<Value>,
}

/// A Resource as every signed-in User sees it.
#[derive(Serialize)]
struct ResourceView<'a> {
    name: &'a str,
    kind: &'static str,
    // Copied once per answer a request makes: a few bytes on the API's
    // path, which reads no database for it.
    description: String,
    owner: String,
    contact: String,
    created_by: &'a str,
    created_at: &'a str,
}

impl<'a> ResourceView<'a> {
    fn of(resource: &'a resources::Resource) -> Self {
        Self {
            name: &resource.name,
            kind: resource.kind.name(),
            description: resource.description().to_string(),
            owner: resource.owner().to_string(),
            contact: resource.contact().to_string(),
            created_by: &resource.created_by,
            created_at: &resource.created_at,
        }
    }
}

/// A Resource as a signed-in User reads it: its public face and the
/// highest Access level they hold on it through their Groups.
#[derive(Serialize)]
struct ResourceRead<'a> {
    #[serde(flatten)]
    face: ResourceView<'a>,
    your_access: Option<&'static str>,
}

impl<'a> ResourceRead<'a> {
    /// `groups`: the reader's, as [`User::group_names`] gives them, once a request.
    /// `None` while memory does not know the Resource's Grants.
    fn of(resource: &'a resources::Resource, groups: &[&str]) -> Option<Self> {
        let held = resource.with_grants(|grants| authz::held(groups, grants))?;
        Some(Self {
            face: ResourceView::of(resource),
            your_access: held.map(resources::level_name),
        })
    }
}

/// `409` `name-taken`.
fn name_taken() -> Answer {
    Answer::error(
        StatusCode::CONFLICT,
        "name-taken",
        "a Resource with this name is registered: choose another name",
    )
}

/// A Storage registration refused by its directory's checks.
fn storage_refused(refused: storage::directory::Refused) -> Answer {
    use storage::directory::Refused;
    let status = match refused {
        Refused::InUse => StatusCode::CONFLICT,
        Refused::Busy => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    Answer::error(status, refused.reason(), refused.message())
}

/// The Grants of a Resource cannot be told now; the Resource's name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct GrantsUnknown(pub(crate) String);

/// `503` `unavailable`: the Grants on the Resource `name` are not known now
/// (crate::resources), and nothing is said on a guess.
pub(super) fn grants_unknown(name: &str) -> Answer {
    Answer::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        &format!(
            "the platform is finding out the Grants on the Resource {name} after a change of them whose answer was lost: try again shortly"
        ),
    )
}

#[derive(Serialize)]
struct ResourcesView<'a> {
    resources: Vec<ResourceRead<'a>>,
}

#[derive(Serialize)]
struct GrantView<'a> {
    group: &'a str,
    access: &'static str,
    granted_by: Option<&'a str>,
    granted_at: Option<&'a str>,
}

#[derive(Serialize)]
struct GrantsView<'a> {
    grants: Vec<GrantView<'a>>,
    grants_more: usize,
}

#[derive(Serialize)]
struct GrantSet<'a> {
    resource: &'a str,
    group: &'a str,
    access: &'static str,
    changed: bool,
    was: Option<&'static str>,
}

#[derive(Serialize)]
struct GrantRevoked<'a> {
    resource: &'a str,
    group: &'a str,
    changed: bool,
    was: Option<&'static str>,
}

/// `GET /v1/resources/<name>/structure`.
#[derive(Serialize)]
struct StructureView<'a> {
    resource: &'a str,
    kind: &'static str,
    fingerprint: &'a str,
    your_access: Option<&'static str>,
    schema_ts: &'a str,
    unsupported: &'a [structure::Unsupported],
    standin_sql: &'a [String],
    contact: &'a str,
    hidden: u64,
}

impl Api {
    pub(super) async fn resources_route(
        &self,
        user: &User,
        method: &Method,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        if method == Method::GET {
            // Grants memory does not know now are read back, without
            // waiting; the User's access to a Resource is never guessed.
            let all = match self.known_resources().await {
                Ok(all) => all,
                Err(GrantsUnknown(name)) => return Ok(grants_unknown(&name)),
            };
            let groups = user.group_names();
            let mut resources = Vec::with_capacity(all.len());
            for resource in &all {
                match ResourceRead::of(resource, &groups) {
                    Some(read) => resources.push(read),
                    None => return Ok(grants_unknown(&resource.name)),
                }
            }
            let resources = ResourcesView { resources };
            return Ok(Answer::json(StatusCode::OK, &resources));
        }
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "GET or POST"));
        }
        let new = match read_resource(body) {
            Ok(new) => new,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), RESOURCE_FORM)),
        };
        let name = match &new {
            ToRegister::Database(new) => &new.name,
            ToRegister::Storage { name, .. } => name,
        };
        if !is_resource_name(name) {
            return Ok(Answer::error(
                StatusCode::BAD_REQUEST,
                "invalid-name",
                "a Resource's name is 1 to 63 lower-case letters, digits and underscores, starting with a letter",
            ));
        }
        let new = match new {
            ToRegister::Database(new) => {
                // A database Resource's logins are sealed under the
                // installation's key, which this program was started
                // without: nothing is registered (blackbox/CONTRACT.md,
                // "Resources and Grants in full: At start").
                if !self.resources.has_vault() {
                    return Ok(Answer::error(
                        StatusCode::CONFLICT,
                        "no-secret-key",
                        "a database Resource's logins are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY (32 random bytes in base64, as `openssl rand -base64 32` makes them), then register the Resource again",
                    ));
                }
                // Name taken and too many, from memory, before any check
                // (CONTRACT.md, "Registering a database, checked: Order of
                // refusals").
                if self.resources.get(&new.name).is_some() {
                    return Ok(name_taken());
                }
                if self.resources.list().len() >= resources::MAX_RESOURCES {
                    return Ok(too_many());
                }
                new
            }
            ToRegister::Storage {
                name,
                description,
                owner,
                contact,
                directory,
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
            return Ok(checks_busy());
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
                        .map(|login| resources::Failure {
                            login,
                            why: "timed-out",
                        })
                        .collect(),
                    warnings: Vec::new(),
                },
            },
            NewReach::Storage { .. } => resources::Checked::default(),
        };
        if !checked.failures.is_empty() {
            for failure in &checked.failures {
                log::record(
                    "resource-login-failed",
                    json!({
                        "resource": &new.name,
                        "login": failure.login.word(),
                        "why": failure.why,
                    }),
                );
            }
            return Ok(login_failed(&checked.failures));
        }
        let warnings: Vec<Value> = checked
            .warnings
            .iter()
            .map(resources::Warning::json)
            .collect();
        Ok(match self.resources.register(new, &user.id).await? {
            Registered::Registered(resource) => {
                log::record(
                    "resource-registered",
                    json!({
                        "resource": &resource.name,
                        "kind": resource.kind.name(),
                        "by": &user.id,
                    }),
                );
                for warning in &checked.warnings {
                    log::record(
                        "resource-login-warning",
                        json!({
                            "resource": &resource.name,
                            "login": warning.login.word(),
                            "reason": warning.reason,
                        }),
                    );
                }
                Answer::json(
                    StatusCode::CREATED,
                    &RegisteredView {
                        resource: ResourceView::of(&resource),
                        warnings: &warnings,
                    },
                )
            }
            Registered::NameTaken => name_taken(),
            Registered::TooMany => too_many(),
        })
    }

    /// `POST /v1/resources` of a Storage Resource (blackbox/CONTRACT.md,
    /// "Registering a Storage Resource"): the name, then the directory's
    /// checks in the table's order (crate::storage::Root), its marker and
    /// `.vibe-staging/` written, then the Resource registered. Nothing of
    /// the directory is in any answer.
    async fn register_storage(
        &self,
        user: &User,
        name: String,
        description: String,
        owner: String,
        contact: String,
        directory: &str,
    ) -> Result<Answer, DbError> {
        if self.resources.find(&name).await?.is_some() {
            return Ok(name_taken());
        }
        if self.resources.list().len() >= resources::MAX_RESOURCES {
            return Ok(too_many());
        }
        let Some(root) = &self.storage.root else {
            return Ok(storage_refused(storage::directory::Refused::NotConfigured));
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
            Err(refused) => return Ok(storage_refused(refused)),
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
        match self.resources.register(new, &user.id).await {
            Ok(Registered::Registered(resource)) => {
                root.release(prepared.claim());
                Ok(Answer::json(
                    StatusCode::CREATED,
                    &RegisteredView {
                        resource: ResourceView::of(&resource),
                        warnings: &[],
                    },
                ))
            }
            Ok(Registered::NameTaken) => {
                root.undo(&self.storage.files, prepared).await;
                Ok(name_taken())
            }
            Ok(Registered::TooMany) => {
                root.undo(&self.storage.files, prepared).await;
                Ok(too_many())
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
                Err(error)
            }
        }
    }

    pub(super) async fn resource(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let Some(resource) = self.resources.find(name).await? else {
            return Ok(no_resource());
        };
        match *method {
            Method::GET => {}
            Method::PATCH => return self.patch_resource(user, &resource, body).await,
            Method::DELETE => return self.remove_resource(user, &resource).await,
            _ => return Ok(Answer::method_not_allowed(method, "GET, PATCH or DELETE")),
        }
        match self
            .resources
            .read_back(
                &resource,
                tokio::time::Instant::now() + resources::READ_BACK_WAIT,
            )
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Ok(no_resource()),
            resources::ReadBack::Unknown => return Ok(grants_unknown(name)),
        }
        Ok(match ResourceRead::of(&resource, &user.group_names()) {
            Some(read) => Answer::json(StatusCode::OK, &read),
            None => grants_unknown(name),
        })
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
    ) -> Result<Answer, DbError> {
        let mut declared: Vec<RemovedDeclaredBy> = Vec::new();
        let mut declaring: u64 = 0;
        for name in self.registry.serving_names() {
            if let crate::registry::Found::Known(kept) = self.registry.find(&name)
                && let Some(serving) = kept.serving()
                && let Some(declaration) = serving.declared.get(&resource.name)
            {
                declaring = declaring.saturating_add(1);
                // Only the first 100 are copied; the rest are counted.
                if declared.len() < 100 {
                    declared.push(RemovedDeclaredBy {
                        application: name.to_string(),
                        version: serving.version,
                        access: resources::level_name(declaration.level),
                    });
                }
            }
        }
        let declared_by_more =
            declaring.saturating_sub(u64::try_from(declared.len()).unwrap_or(u64::MAX));
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "another change of this Resource is running now: nothing was removed; try again shortly",
            ));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(
                    resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Ok(no_resource()),
                resources::ReadBack::Unknown => return Ok(grants_unknown(&resource.name)),
            }
        }
        // Recorded before the statement is sent: a request given up while
        // the removal is on its way owes the same record as one whose
        // answer is lost.
        resource.expect_removal(&user.id);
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
                return Ok(no_resource());
            }
            // The guard forgets what memory knows: the commit may land. If
            // it does, a reading finds no row and owes the record.
            Err(error) => return Ok(Answer::unavailable(&error)),
        };
        resource.clear_removal();
        let held = self.resources.forget_removed(resource);
        unsettled.settled();
        // The record is written once the removal is in force, before the
        // cleaning: a request given up meanwhile still has it.
        log::record(
            "resource-removed",
            json!({ "resource": &resource.name, "by": &user.id }),
        );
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
                name: &resource.name,
                kind: resource.kind.name(),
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
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let change = match read_text_change(body) {
            Ok(change) => change,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), PATCH_FORM)),
        };
        // One write of this Resource at a time, from before the row's
        // transaction to memory; a future given up here forgets what memory
        // knows (H1's guard). The check that the program knows it is made
        // under this turn.
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "another change of this Resource is running now: nothing was changed; try again shortly",
            ));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(
                    resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Ok(no_resource()),
                resources::ReadBack::Unknown => return Ok(grants_unknown(&resource.name)),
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
        let (description, owner, contact) = match written {
            Ok(Some(texts)) => texts,
            Ok(None) => {
                // Certain: no row. Memory lets it go; the guard is disarmed.
                self.resources.forget_removed(resource);
                unsettled.settled();
                return Ok(no_resource());
            }
            // The guard forgets what memory knows: the commit may land
            // after this answer.
            Err(error) => return Ok(Answer::unavailable(&error)),
        };
        resource.set_texts(
            std::sync::Arc::from(description),
            std::sync::Arc::from(owner),
            std::sync::Arc::from(contact),
        );
        unsettled.settled();
        let fields: Vec<&str> = change.fields();
        log::record(
            "resource-changed",
            json!({ "resource": &resource.name, "fields": fields, "by": &user.id }),
        );
        // The answer is the view, as it is now; the Grants, if memory did
        // not know them, are read back within the request's bound, under
        // the turn this write still holds.
        match self
            .resources
            .read_back_locked(
                resource,
                tokio::time::Instant::now() + resources::READ_BACK_WAIT,
            )
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Ok(no_resource()),
            resources::ReadBack::Unknown => return Ok(grants_unknown(&resource.name)),
        }
        Ok(match self.admin_resource_view(resource) {
            Some(view) => Answer::json(StatusCode::OK, &view),
            None => grants_unknown(&resource.name),
        })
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
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let change = match read_logins_change(body) {
            Ok(change) => change,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), LOGINS_FORM)),
        };
        if !self.resources.has_vault() {
            return Ok(Answer::error(
                StatusCode::CONFLICT,
                "no-secret-key",
                "a database Resource's logins are sealed under the installation's key, and this program was started without it: start the program with VIBE_SECRET_KEY, then replace its logins",
            ));
        }
        // A replacement of a Resource the program is still finding out reads
        // its row back first, within the contract's 1 second; when it still
        // does not know, nothing is written and it is asked again.
        if !resource.grants_known() {
            match self
                .resources
                .read_back(
                    resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Ok(no_resource()),
                resources::ReadBack::Unknown => return Ok(grants_unknown(&resource.name)),
            }
        }
        let current = resource.connection();
        let new = match &current {
            Some(current) => resources::Connection::new(
                change
                    .host
                    .clone()
                    .unwrap_or_else(|| current.host().to_owned()),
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
                if !missing.is_empty() {
                    return Ok(Answer::error(
                        StatusCode::CONFLICT,
                        "connection-incomplete",
                        &format!(
                            "the Resource is not served, so a whole connection is needed: {} {} missing. Give the host, the port, the database and the read login, and the write and structure logins it should have",
                            missing.join(", "),
                            if missing.len() == 1 { "is" } else { "are" },
                        ),
                    ));
                }
                resources::Connection::new(
                    change.host.clone().unwrap_or_default(),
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
        let only: Vec<resources::Which> = if current.is_none() || address_changed {
            new.logins()
        } else {
            let mut only = Vec::new();
            if change.read.is_some() {
                only.push(resources::Which::Read);
            }
            if change.write.is_some() && new.write_login().is_some() {
                only.push(resources::Which::Write);
            }
            if change.structure.is_some() && new.structure_login().is_some() {
                only.push(resources::Which::Structure);
            }
            only
        };
        let Ok(_checking) = self.checks.try_acquire() else {
            return Ok(checks_busy());
        };
        let checked = match tokio::time::timeout(CHECK_WHOLE, new.check_logins(&only)).await {
            Ok(checked) => checked,
            Err(_) => resources::Checked {
                failures: only
                    .iter()
                    .map(|login| resources::Failure {
                        login: *login,
                        why: "timed-out",
                    })
                    .collect(),
                warnings: Vec::new(),
            },
        };
        if !checked.failures.is_empty() {
            for failure in &checked.failures {
                log::record(
                    "resource-login-failed",
                    json!({
                        "resource": &resource.name,
                        "login": failure.login.word(),
                        "why": failure.why,
                    }),
                );
            }
            return Ok(login_failed(&checked.failures));
        }
        // The check holds no lock; the turn is taken after it, before the
        // row's transaction, and held until memory is what was written. The
        // check that the program knows the Resource is repeated under it.
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "another change of this Resource is running now: nothing was changed; try again shortly",
            ));
        };
        if !resource.grants_known() {
            // The logins were checked on what memory held before the
            // program found the Resource out: nothing is written, whichever
            // the reading found (a row gone is the write that finds no row).
            let reading = self
                .resources
                .read_back_locked(
                    resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await;
            if reading == resources::ReadBack::Removed {
                return Ok(no_resource());
            }
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the Resource's logins changed while they were being checked: nothing was changed; ask again",
            ));
        }
        let mut unsettled = resources::Unsettled::new(&self.resources, resource);
        let written = match tokio::time::timeout(
            WRITE_ROW_WAIT,
            self.resources.replace_connection(
                resource.id(),
                &resource.name,
                current.as_ref(),
                &new,
            ),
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
                return Ok(no_resource());
            }
            Ok(resources::Replaced::ChangedMeanwhile) => {
                // Certain: another write's logins are the ones the row has;
                // nothing of this one was written.
                unsettled.settled();
                return Ok(Answer::error(
                    StatusCode::CONFLICT,
                    "changed-meanwhile",
                    "the Resource's logins changed between this replacement's check and its write: nothing was changed; ask again",
                ));
            }
            // The guard forgets what memory knows: the commit may land
            // after this answer.
            Err(error) => return Ok(Answer::unavailable(&error)),
        }
        self.resources.install_connection(resource, new);
        unsettled.settled();
        log::record(
            "resource-logins-replaced",
            json!({
                "resource": &resource.name,
                "members": change.members,
                "by": &user.id,
            }),
        );
        for warning in &checked.warnings {
            log::record(
                "resource-login-warning",
                json!({
                    "resource": &resource.name,
                    "login": warning.login.word(),
                    "reason": warning.reason,
                }),
            );
        }
        let warnings: Vec<Value> = checked
            .warnings
            .iter()
            .map(resources::Warning::json)
            .collect();
        match self
            .resources
            .read_back_locked(
                resource,
                tokio::time::Instant::now() + resources::READ_BACK_WAIT,
            )
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return Ok(no_resource()),
            resources::ReadBack::Unknown => return Ok(grants_unknown(&resource.name)),
        }
        Ok(match self.admin_resource_view(resource) {
            Some(view) => Answer::json(
                StatusCode::OK,
                &AdminChangedView {
                    resource: view,
                    warnings,
                },
            ),
            None => grants_unknown(&resource.name),
        })
    }

    /// `PUT /v1/resources/<name>/connection` (blackbox/CONTRACT.md,
    /// "Resources and Grants in full: Replacing a Resource's logins").
    pub(super) async fn connection(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        if *method != Method::PUT {
            return Ok(Answer::method_not_allowed(method, "PUT"));
        }
        let Some(resource) = self.resources.find(name).await? else {
            return Ok(no_resource());
        };
        if resource.kind == ResourceKind::Storage {
            return Ok(Answer::error(
                StatusCode::CONFLICT,
                "wrong-kind",
                "this is a Storage Resource: its place is changed with `vibe admin resource location`",
            ));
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
    pub(super) async fn location(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        if *method != Method::PUT {
            return Ok(Answer::method_not_allowed(method, "PUT"));
        }
        let Some(resource) = self.resources.find(name).await? else {
            return Ok(no_resource());
        };
        if resource.kind != ResourceKind::Storage {
            return Ok(Answer::error(
                StatusCode::CONFLICT,
                "wrong-kind",
                "this is a database Resource, which has no location: its logins are replaced with PUT /v1/resources/<name>/connection",
            ));
        }
        let directory = match read_location(body) {
            Ok(directory) => directory,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), LOCATION_FORM)),
        };
        let Some(root) = &self.storage.root else {
            return Ok(storage_refused(storage::directory::Refused::NotConfigured));
        };
        // One write of this Resource at a time; the check that the program
        // knows it is made under that turn, in the reading this write is.
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "another change of this Resource is running now: nothing was changed; try again shortly",
            ));
        };
        if !resource.grants_known() {
            match self
                .resources
                .read_back_locked(
                    &resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Ok(no_resource()),
                resources::ReadBack::Unknown => return Ok(grants_unknown(name)),
            }
        }
        let Some(current) = resource.storage() else {
            return Ok(no_resource());
        };
        let location_now = AdminLocation {
            backend: "directory",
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
                log::record(
                    "resource-location-changed",
                    json!({ "resource": name, "by": pending.by }),
                );
            }
            return Ok(Answer::json(
                StatusCode::OK,
                &LocationChangedView {
                    resource: name,
                    location: location_now,
                    changed: false,
                    files_moved: false,
                    message: "the Resource is already on this directory: nothing was written; its files stay where they are",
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
            Err(refused) => return Ok(storage_refused(refused)),
        };
        let new = storage::Location::Directory {
            directory: prepared.directory.to_string_lossy().into_owned(),
        };
        let new_path = prepared.directory.clone();
        let (made_marker, made_staging) = prepared.made();
        // Recorded before the statement is sent: a request its sender gives
        // up owes the same record and cleaning as one whose answer is lost.
        let ours = resource.expect_location_change_if_none_for(
            &user.id,
            new_path.clone(),
            made_marker,
            made_staging,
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
                log::record(
                    "resource-location-changed",
                    json!({ "resource": name, "by": &user.id }),
                );
                current.clean(std::time::Duration::from_secs(5)).await;
                Ok(Answer::json(
                    StatusCode::OK,
                    &LocationChangedView {
                        resource: name,
                        location: AdminLocation {
                            backend: "directory",
                            directory: new_path.to_string_lossy().into_owned(),
                        },
                        changed: true,
                        files_moved: false,
                        message: "the files of the old directory stay where they are, and the new directory must hold the files the Resource is to have; nothing was moved",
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
                    log::record(
                        "resource-location-changed",
                        json!({ "resource": name, "by": pending.by }),
                    );
                }
                current.clean(std::time::Duration::from_secs(5)).await;
                Ok(Answer::json(
                    StatusCode::OK,
                    &LocationChangedView {
                        resource: name,
                        location: AdminLocation {
                            backend: "directory",
                            directory: new_path.to_string_lossy().into_owned(),
                        },
                        changed: false,
                        files_moved: false,
                        message: "the Resource is already on this directory: nothing was changed; its files stay where they are",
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
                Ok(Answer::error(
                    StatusCode::CONFLICT,
                    "changed-meanwhile",
                    "the Resource's location changed between this change's finding and its write: nothing was changed; ask again",
                ))
            }
            Ok(resources::LocationChanged::NoSuchResource) => {
                unsettled.settled();
                resource.clear_location_change();
                root.undo(&self.storage.files, prepared).await;
                self.resources.forget_removed(&resource);
                Ok(no_resource())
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
                    .read_back_locked(
                        &resource,
                        tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                    )
                    .await;
                if state == resources::ReadBack::Removed {
                    // The row is gone: the new directory is not the
                    // Resource's; what the change made there goes.
                    root.undo(&self.storage.files, prepared).await;
                }
                Ok(Answer::unavailable(&error))
            }
        }
    }

    pub(super) async fn grants(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        let Some(resource) = self.resources.find(name).await? else {
            return Ok(no_resource());
        };
        if method == Method::GET {
            match self
                .resources
                .read_back(
                    &resource,
                    tokio::time::Instant::now() + resources::READ_BACK_WAIT,
                )
                .await
            {
                resources::ReadBack::Known => {}
                resources::ReadBack::Removed => return Ok(no_resource()),
                resources::ReadBack::Unknown => return Ok(grants_unknown(name)),
            }
            let Some((grants, grants_more)) = resource.grants_page(MAX_GRANTS_LISTED) else {
                return Ok(grants_unknown(name));
            };
            let view = GrantsView {
                grants: grants
                    .iter()
                    .map(|entry| GrantView {
                        group: &entry.group,
                        access: resources::level_name(entry.level),
                        granted_by: entry.granted_by.as_deref(),
                        granted_at: entry.granted_at.as_deref(),
                    })
                    .collect(),
                grants_more,
            };
            return Ok(Answer::json(StatusCode::OK, &view));
        }
        if method != Method::POST {
            return Ok(Answer::method_not_allowed(method, "GET or POST"));
        }
        let (group, level) = match read_grant(body) {
            Ok(grant) => grant,
            Err(problem) => return Ok(Answer::malformed(&problem.message(), GRANT_FORM)),
        };
        if !resources::level_allowed(resource.kind, level) {
            return Ok(Answer::malformed(
                "access is not read or write: a Storage Resource has two levels, read and write",
                GRANT_FORM,
            ));
        }
        let granted = self
            .resources
            .write_grant(&resource, &group, Some(level), &user.id)
            .await?;
        Ok(match granted {
            GrantWritten::Written(change) => Answer::json(
                StatusCode::OK,
                &GrantSet {
                    resource: &resource.name,
                    group: &group,
                    access: resources::level_name(level),
                    changed: change.changed,
                    was: change.was.map(resources::level_name),
                },
            ),
            GrantWritten::TooMany => too_many_grants(),
            GrantWritten::NoSuchResource => no_resource(),
            GrantWritten::Unknown => grants_unknown(&resource.name),
            GrantWritten::Busy => busy_resource(),
        })
    }

    /// `DELETE /v1/resources/<name>/grants/<group>`
    /// (blackbox/CONTRACT.md, "Resources and Grants in full: Revoking a
    /// Grant"): the Group decoded after the path is split (so a `%2F` is
    /// one segment), `404` before it is looked at, then one transaction
    /// under the Resource's write turn that answers what it held.
    pub(super) async fn revoke_grant(
        &self,
        user: &User,
        method: &Method,
        name: &str,
        written: &str,
        _body: &[u8],
    ) -> Answer {
        if *method != Method::DELETE {
            return Answer::method_not_allowed(method, "DELETE");
        }
        let Some(resource) = (match self.resources.find(name).await {
            Ok(found) => found,
            Err(error) => return Answer::unavailable(&error),
        }) else {
            return no_resource();
        };
        let group = match crate::percent::decode(written, false) {
            Some(group) if resources::is_group(&group) => group,
            Some(_) => {
                return Answer::error(
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    "the Group in the path is not 1 to 256 bytes of UTF-8 without a control character: send the Group percent-encoded as one path segment",
                );
            }
            None => {
                return Answer::error(
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    "the Group in the path is not percent-encoded UTF-8: send it percent-encoded as one path segment",
                );
            }
        };
        let revoked = match self
            .resources
            .write_grant(&resource, &group, None, &user.id)
            .await
        {
            Ok(revoked) => revoked,
            Err(error) => return Answer::unavailable(&error),
        };
        match revoked {
            GrantWritten::Written(change) => Answer::json(
                StatusCode::OK,
                &GrantRevoked {
                    resource: &resource.name,
                    group: &group,
                    changed: change.changed,
                    was: change.was.map(resources::level_name),
                },
            ),
            GrantWritten::TooMany => too_many_grants(),
            GrantWritten::NoSuchResource => no_resource(),
            GrantWritten::Unknown => grants_unknown(&resource.name),
            GrantWritten::Busy => busy_resource(),
        }
    }

    /// `GET /v1/resources/<name>/structure` (blackbox/CONTRACT.md, "Pulling
    /// a Resource's structure", "Pulling a Storage Resource, checking and
    /// deploying"): the Authorization decision with `structure` needed; the
    /// Operation log entry written before anything is sent to the shared
    /// database, and completed after; the pull (crate::structure) within its
    /// time and bytes. A Storage Resource answers what a pull needs of it:
    /// its name, kind, the User's Grant and whom to ask, and no structure.
    pub(super) async fn structure(
        &self,
        user: &User,
        request: &str,
        method: &Method,
        name: &str,
    ) -> Answer {
        let resource = match self.resources.find(name).await {
            Ok(Some(resource)) => resource,
            Ok(None) => return no_resource(),
            Err(error) => return Answer::unavailable(&error),
        };
        if method != Method::GET {
            return Answer::method_not_allowed(method, "GET");
        }
        match self
            .resources
            .read_back(
                &resource,
                tokio::time::Instant::now() + resources::READ_BACK_WAIT,
            )
            .await
        {
            resources::ReadBack::Known => {}
            resources::ReadBack::Removed => return no_resource(),
            resources::ReadBack::Unknown => return grants_unknown(name),
        }
        let groups = user.group_names();
        let decided = resource.with_grants(|grants| {
            let decision = authz::decide(&authz::Question {
                request_in_flight: true,
                actor: authz::Actor::User,
                own_database: false,
                groups: &groups,
                // No Application declares a pull: the Builder asks for the
                // structure, which is what the pull needs.
                declared: Some(authz::AccessLevel::Structure),
                registered: true,
                grants,
                needed: authz::AccessLevel::Structure,
            });
            (decision, authz::held(&groups, grants))
        });
        let Some((decision, held)) = decided else {
            return grants_unknown(name);
        };
        if let authz::Decision::Refuse(_) = decision {
            if let Err(error) = self
                .log
                .refused_structure(request, &user.id, name, "no-grant")
                .await
            {
                return Answer::unavailable(&error);
            }
            let contact = resource.contact();
            return Answer::refusal(
                StatusCode::FORBIDDEN,
                "no-grant",
                &format!(
                    "you hold no Grant on the Resource {name}: ask {contact} for one, and do not build against {name} until you have it"
                ),
                Extras::NoGrant(NoGrant {
                    resource: name.to_owned(),
                    contact: contact.as_ref().to_owned(),
                }),
            );
        }
        // A Storage Resource has no structure to pull: the answer is the
        // Resource and the User's Grant, and nothing of a database
        // (blackbox/CONTRACT.md, "Pulling a Storage Resource, checking and
        // deploying"). Its entry is the pull's.
        if resource.kind == ResourceKind::Storage {
            let id = match self.log.begin_structure(request, &user.id, name).await {
                Ok(id) => id,
                Err(error) => return Answer::unavailable(&error),
            };
            // From the entry written to the answer, as a database's pull is
            // measured; there is no file work in it.
            let started = tokio::time::Instant::now();
            let answer = Answer::json(
                StatusCode::OK,
                &json!({
                    "resource": name,
                    "kind": "storage",
                    "your_access": held.map(resources::level_name),
                    "contact": resource.contact().as_ref(),
                }),
            );
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let ending = Ending {
                outcome: "allowed",
                error: None,
                rows: None,
                duration_ms: Some(duration_ms),
                began_nothing: false,
            };
            if let Err(error) = self.log.finish(id, &ending).await {
                log::record(
                    "operation-log-unwritten",
                    json!({ "resource": name, "error": error.to_string() }),
                );
            }
            return answer;
        }
        // Taken before the entry is written and anything is sent; held to the
        // end of this function, or given back as its future is dropped.
        let pulling = resource.pulling();
        let id = match self.log.begin_structure(request, &user.id, name).await {
            Ok(id) => id,
            Err(error) => return Answer::unavailable(&error),
        };
        let Some(_pulling) = pulling else {
            let ending = Ending {
                outcome: "failed",
                error: Some("busy"),
                rows: None,
                duration_ms: None,
                began_nothing: false,
            };
            if let Err(error) = self.log.finish(id, &ending).await {
                log::record(
                    "operation-log-unwritten",
                    json!({ "resource": name, "error": error.to_string() }),
                );
            }
            return Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "structure-unavailable",
                &format!(
                    "{} pulls of the structure of {name} are running now: try again shortly",
                    resources::PULLS_AT_ONCE
                ),
            );
        };
        let started = tokio::time::Instant::now();
        let pulled = match resource.structure_and_roles() {
            Some((pool, read_role, write_role)) => {
                structure::pull(&pool, name, &read_role, write_role.as_deref()).await
            }
            // Not reached: every served database has both, and a Storage
            // Resource was answered above.
            None => Err(structure::Failed::Unavailable),
        };
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let answer = pulled.and_then(|pulled| {
            let answer = Answer::json(
                StatusCode::OK,
                &StructureView {
                    resource: name,
                    kind: "postgres",
                    fingerprint: &pulled.fingerprint,
                    your_access: held.map(resources::level_name),
                    schema_ts: &pulled.schema_ts,
                    unsupported: &pulled.unsupported,
                    standin_sql: &pulled.standin_sql,
                    contact: &resource.contact(),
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
                outcome: "allowed",
                error: None,
                rows: None,
                duration_ms: Some(duration_ms),
                began_nothing: false,
            },
            Err(failed) => Ending {
                outcome: "failed",
                error: Some(failed.error()),
                rows: None,
                duration_ms: (*failed != structure::Failed::Unavailable).then_some(duration_ms),
                began_nothing: false,
            },
        };
        if let Err(error) = self.log.finish(id, &ending).await {
            log::record(
                "operation-log-unwritten",
                json!({ "resource": name, "error": error.to_string() }),
            );
        }
        answer.unwrap_or_else(|failed| match failed {
            structure::Failed::TooLarge => Answer::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "structure-too-large",
                &format!(
                    "the structure of {name} is larger than the 4 MiB a pull answers: ask its owner whether part of it can be kept in another database, or another Resource registered for the part you build against"
                ),
            ),
            structure::Failed::Time => Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "structure-unavailable",
                &format!(
                    "reading the structure of {name} took longer than the 10 seconds a pull has: try again shortly; if it goes on, tell its owner"
                ),
            ),
            structure::Failed::Unavailable => Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "structure-unavailable",
                &format!(
                    "the shared database of {name} cannot be reached or does not take the platform's login now: try again shortly; if it goes on, tell its owner"
                ),
            ),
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
        let deadline = tokio::time::Instant::now() + resources::READ_BACK_WAIT;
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
