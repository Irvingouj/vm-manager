//! The Applications' paths of the API (blackbox/CONTRACT.md, "The
//! platform's API"): a handler for each method of each path, registered in
//! [`super::routes`], and what each does on the [`Api`].
//!
//! Where the contract orders a refusal of the Application first (`404` for
//! one that is not there, then `405`), the path's wrong-method handler
//! ([`standing_then_405`] and the like) looks it up before it answers `405`.

use std::borrow::Cow;
use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::error::{ApiError, Contributing, Taken, Unavailable};
use super::extract::{
    Administrator, ApiJson, ApiJsonOrEmpty, NoMembers, Sends, Signed, WrongMethod,
};
use super::forms::{
    ChangeIn, CreateIn, GoBackIn, NewApplication, OfContributors, OfSharing, VersionIn, list_form,
};
use super::inputs::{ApiQuery, AppName, Named, VersionPath};
use super::queries::{LogsQuery, VersionsQuery};
use super::wire::{
    ApplicationView, ChangedView, DisabledView, EntryView, GoneBackView, HistoryKeysRotatedView,
    ListedApplicationView, ListedApplicationsView, SwitchedView, VersionHistory, VersionWithSource,
};
use super::{ADMIN_READ_TIME, Api, ApiHost};
use crate::answer::Answer;
use crate::platform_db::DbError;
use crate::registry::{
    ApplicationName, ApplicationRecord, Changed, Created, Decision, Editor, List, Listing, Sent,
    Standing, Summary, Switch, SwitchChange, Viewing, WentBack,
};
use crate::user::User;
use crate::version_number::VersionNumber;

impl Sends for super::wire::DeleteBody {
    const FORM: &'static str = r#"{ "confirm": "application name" }"#;
}

pub(super) async fn delete<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<super::wire::DeleteBody>,
) -> Result<Answer, ApiError> {
    let editor = host
        .api()
        .editor(&name, &signed.user, Contributing::Delete)
        .await?;
    if body.read()?.confirm.as_deref() != Some(name.as_str()) {
        return Err(ApiError::ConfirmationRequired(name));
    }
    match editor.delete().await? {
        Decision::Allowed(expires_at) => Ok(Answer::json(
            StatusCode::OK,
            &super::wire::Deleted {
                application: name,
                expires_at,
            },
        )),
        Decision::Refused(why) => Err(ApiError::denied_edit(why, Contributing::Delete)),
    }
}

pub(super) async fn restore<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<NoMembers>,
) -> Result<Answer, ApiError> {
    body.read()?;
    if !host
        .api()
        .registry
        .restore(administrator.authority()?, &name)
        .await?
    {
        return Err(ApiError::NoApplication);
    }
    Ok(Answer::json(
        StatusCode::OK,
        &super::wire::Restored { application: name },
    ))
}

/// `GET /v1/applications`.
pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
) -> Result<Answer, ApiError> {
    host.api().applications(&signed.user).await
}

/// `POST /v1/applications`.
pub(super) async fn create<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    request: ApiJson<CreateIn>,
) -> Result<Answer, ApiError> {
    let request = request.read()?;
    host.api().create_application(&signed.user, request).await
}

/// `GET /v1/applications/<name>`.
pub(super) async fn show<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
) -> Result<Answer, ApiError> {
    host.api().application(&signed.user, &name).await
}

/// A method a path of an Application does not take: `404` first for an
/// Application that is not there.
pub(super) async fn standing_then_405<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    wrong: WrongMethod,
) -> ApiError {
    match host.api().standing(&name, &signed.user).await {
        Ok(Some(_)) => wrong.error(),
        Ok(None) => ApiError::NoApplication,
        Err(error) => error.into(),
    }
}

/// `POST /v1/applications/<name>/contributors`.
pub(super) async fn contributors<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<ChangeIn<OfContributors>>,
) -> Result<Answer, ApiError> {
    host.api()
        .changed_list(&signed.user, &name, List::Contributors, body)
        .await
}

/// `POST /v1/applications/<name>/sharing`.
pub(super) async fn sharing<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<ChangeIn<OfSharing>>,
) -> Result<Answer, ApiError> {
    host.api()
        .changed_list(&signed.user, &name, List::SharedWith, body)
        .await
}

/// `GET /v1/applications/<name>/versions`.
pub(super) async fn versions<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    query: Result<ApiQuery<VersionsQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .versions(&signed.user, &name, query.map(|query| query.0))
        .await
}

/// `POST /v1/applications/<name>/versions`.
pub(super) async fn send_version<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<VersionIn>,
) -> Result<Answer, ApiError> {
    host.api().send_version(&signed.user, &name, body).await
}

/// `GET /v1/applications/<name>/versions/<number>`. A number that cannot
/// name a Version is `404` when the asker may read.
pub(super) async fn version<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    number: Result<Named<VersionPath>, ApiError>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let version = api
        .readable_version(&signed.user, &name, number.map(|number| number.0.0))
        .await?;
    Ok(Answer::json(
        StatusCode::OK,
        &VersionWithSource::of(&version),
    ))
}

/// A method a Version's path does not take. Who may read is decided before
/// anything is said of a Version, so that its `not-found` tells nobody else
/// how many there are: to them `405`. To a reader, `404` for a Version that
/// is not there comes first, as for any path.
pub(super) async fn version_then_405<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    number: Result<Named<VersionPath>, ApiError>,
    wrong: WrongMethod,
) -> ApiError {
    let api = host.api();
    let found = match api.registry.admission(&name, &signed.user).await {
        Ok(Some(found)) => found,
        Ok(None) => return ApiError::NoApplication,
        Err(error) => return error.into(),
    };
    match api.may_read(found.standing, &signed.user) {
        Ok(true) => {}
        Ok(false) => return wrong.error(),
        Err(error) => return error,
    }
    match api
        .version_of(found.id, &name, number.map(|number| number.0.0))
        .await
    {
        Ok(_) => wrong.error(),
        Err(error) => error,
    }
}

/// `POST /v1/applications/<name>/go-back`.
pub(super) async fn go_back<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<GoBackIn>,
) -> Result<Answer, ApiError> {
    host.api().go_back(&signed.user, &name, body).await
}

/// `GET /v1/applications/<name>/logs`.
pub(super) async fn logs<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    query: Result<ApiQuery<LogsQuery>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .logs(&signed.user, &name, query.map(|query| query.0))
        .await
}

/// `POST /v1/applications/<name>/disable`, by a Platform administrator.
pub(super) async fn disable<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    body: ApiJsonOrEmpty<NoMembers>,
) -> Result<Answer, ApiError> {
    host.api()
        .switched(&administrator, &name, Switch::Disable, body)
        .await
}

/// `POST /v1/applications/<name>/enable`, by a Platform administrator.
pub(super) async fn enable<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    body: ApiJsonOrEmpty<NoMembers>,
) -> Result<Answer, ApiError> {
    host.api()
        .switched(&administrator, &name, Switch::Enable, body)
        .await
}

/// `POST /v1/applications/<name>/history-keys/rotate`, by a Platform
/// administrator: rotates the Application's own database's Change history
/// identity keys (blackbox/CONTRACT.md, "Rotating the Change history identity
/// keys").
pub(super) async fn rotate_history_keys<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    body: ApiJsonOrEmpty<NoMembers>,
) -> Result<Answer, ApiError> {
    host.api()
        .rotate_history_keys(&administrator, &name, body)
        .await
}

/// A method the history-keys rotation does not take: `403` for who is not a
/// Platform administrator, `404` for an Application or its own database that
/// is not there, then `405`.
pub(super) async fn history_keys_then_405<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    wrong: WrongMethod,
) -> ApiError {
    let api = host.api();
    if let Err(error) = api.existing(&name).await {
        return error;
    }
    if !api.has_own_database(&name) {
        return ApiError::NoOwnDatabase;
    }
    wrong.error()
}

/// A method `disable` and `enable` do not take: `403` for who is not a
/// Platform administrator, `404` for an Application that is not there, then
/// `405`.
pub(super) async fn switch_then_405<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(AppName(name)): Named<AppName>,
    wrong: WrongMethod,
) -> ApiError {
    match host.api().existing(&name).await {
        Ok(()) => wrong.error(),
        Err(error) => error,
    }
}

impl Api {
    pub(super) async fn applications(&self, user: &User) -> Result<Answer, ApiError> {
        let listed = self.registry.listed_for(user, Listing::All).await??;
        let view = ListedApplicationsView {
            applications: listed
                .iter()
                .map(|a| ListedApplicationView {
                    name: Cow::Borrowed(&a.name),
                    description: a.description.as_deref().map(Cow::Borrowed),
                    address: Cow::Owned(format!("{}.{}", a.name, self.domain)),
                    contributor: a.contributor,
                    serving_version: a.serving_version,
                    disabled: a.disabled_since.is_some(),
                })
                .collect(),
        };
        Ok(Answer::json(StatusCode::OK, &view))
    }

    pub(super) async fn create_application(
        &self,
        user: &User,
        request: CreateIn,
    ) -> Result<Answer, ApiError> {
        let NewApplication { name, description } = request.into_name()?;
        let created = self
            .registry
            .create_application(&name, description.as_deref(), user.id.as_str())
            .await?;
        match created {
            Created::Created(application) => Ok(Answer::json(
                StatusCode::CREATED,
                &super::wire::IdentifiedApplication {
                    application_id: Some(application.id),
                    application: self.after_change(&application, user)?,
                },
            )),
            Created::NameTaken => Err(ApiError::NameTaken(Taken::Application)),
        }
    }

    /// `GET /v1/applications/<name>`: by whoever can open it, and by a
    /// Platform administrator (blackbox/CONTRACT.md, "Contributors and
    /// sharing: On the platform's API").
    pub(super) async fn application(
        &self,
        user: &User,
        name: &ApplicationName,
    ) -> Result<Answer, ApiError> {
        let Some(application) = self.find(name).await? else {
            return Err(ApiError::NoApplication);
        };
        match application.viewing(
            user,
            &self.registry.membership(),
            self.administrator_standing(user),
        ) {
            Viewing::Visible { summary, .. } => {
                let view = self.view(&summary);
                if view.contributor {
                    Ok(Answer::json(
                        StatusCode::OK,
                        &super::wire::IdentifiedApplication {
                            application_id: Some(application.id),
                            application: view,
                        },
                    ))
                } else {
                    Ok(Answer::json(StatusCode::OK, &view))
                }
            }
            Viewing::GroupsUnknown => Err(ApiError::Unavailable(Unavailable::GroupsUnknown)),
            Viewing::AdministratorsUnknown => {
                Err(ApiError::Unavailable(Unavailable::AdministratorsUnknown))
            }
            Viewing::NotShared => Err(ApiError::NotShared),
        }
    }

    /// What `user` may do with `name`; `None` for no such Application,
    /// also for a name no Application can have, without asking the
    /// database.
    pub(super) async fn standing(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<Option<Standing>, DbError> {
        self.registry.standing(name, user).await
    }

    /// `standing`, or `404`.
    async fn standing_of(&self, name: &ApplicationName, user: &User) -> Result<Standing, ApiError> {
        self.standing(name, user)
            .await?
            .ok_or(ApiError::NoApplication)
    }

    /// Whether `user` may read the Application's Versions and its logs: a
    /// Contributor, and a Platform administrator. Someone it is only
    /// shared with uses it and does not read how it is made. `503` while
    /// that is not decided (a Group of the platform whose members memory
    /// does not know), unless they are a Platform administrator.
    pub(super) fn may_read(&self, standing: Standing, user: &User) -> Result<bool, ApiError> {
        Ok(standing.may_read(self.administrator_standing(user))?)
    }

    pub(super) async fn check_versions_reader(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<i64, ApiError> {
        self.check_versions_reader_at(name, user, None).await
    }

    /// Check reading `name` as `user`, and when `expected` is given require
    /// that it is still the same Application.
    pub(super) async fn check_versions_reader_at(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: Option<i64>,
    ) -> Result<i64, ApiError> {
        let Some(found) = self.registry.admission(name, user).await? else {
            return Err(ApiError::NoApplication);
        };
        if expected.is_some_and(|id| found.id != id) {
            return Err(ApiError::NoApplication);
        }
        if !self.may_read(found.standing, user)? {
            return Err(ApiError::NotAContributor(Contributing::ReadVersions));
        }
        Ok(found.id)
    }

    pub(super) async fn editor<'a>(
        &'a self,
        name: &'a ApplicationName,
        user: &'a User,
        action: Contributing,
    ) -> Result<Editor<'a>, ApiError> {
        match self.registry.edit(name, user).await? {
            Decision::Allowed(editor) => Ok(editor),
            Decision::Refused(why) => Err(ApiError::denied_edit(why, action)),
        }
    }

    /// `POST /v1/applications/<name>/contributors` and `.../sharing`
    /// (blackbox/CONTRACT.md, "Contributors and sharing: On the platform's
    /// API"): by a Contributor. Refused, in order: `not-found`,
    /// `method-not-allowed` (the route's), `not-a-contributor`, `malformed`;
    /// then the shared command's refusals.
    pub(super) async fn changed_list<W>(
        &self,
        user: &User,
        name: &ApplicationName,
        list: List,
        body: ApiJson<ChangeIn<W>>,
    ) -> Result<Answer, ApiError>
    where
        ChangeIn<W>: Sends + serde::de::DeserializeOwned,
    {
        let editor = self.editor(name, user, Contributing::Lists).await?;
        let change = body
            .read()?
            .into_change(list)
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: list_form(list),
            })?;
        match editor.change(change).await? {
            Changed::Changed {
                application,
                added,
                removed,
            } => {
                let view = self.after_change(&application, user)?;
                let application_id = view.contributor.then_some(application.id);
                Ok(Answer::json(
                    StatusCode::OK,
                    &ChangedView {
                        application: view,
                        application_id,
                        added: added.iter().map(EntryView::of).collect(),
                        removed: removed.iter().map(EntryView::of).collect(),
                    },
                ))
            }
            refused => Err(ApiError::of_change(refused, list)),
        }
    }

    pub(super) async fn versions(
        &self,
        user: &User,
        name: &ApplicationName,
        query: Result<VersionsQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let id = self.check_versions_reader(name, user).await?;
        let limit = query?.limit();
        let Some(versions) = self.registry.versions(id, name, limit).await? else {
            return Err(ApiError::NoApplication);
        };
        let versions = VersionHistory {
            versions: versions.iter().map(VersionWithSource::of).collect(),
        };
        Ok(Answer::json(StatusCode::OK, &versions))
    }

    pub(super) async fn send_version(
        &self,
        user: &User,
        name: &ApplicationName,
        body: ApiJson<VersionIn>,
    ) -> Result<Answer, ApiError> {
        let editor = self.editor(name, user, Contributing::SendVersion).await?;
        let input = body.read()?;
        let version = input.into_new().map_err(|problem| ApiError::Invalid {
            problem,
            form: super::forms::VERSION_FORM,
        })?;
        if let crate::registry::VersionSource::Hosted { application_id, .. } = &version.source
            && *application_id != editor.id()
        {
            return Err(ApiError::NoApplication);
        }
        match editor.send(version).await? {
            Sent::Sent(version) => Ok(Answer::json(
                StatusCode::CREATED,
                &VersionWithSource::of(&version),
            )),
            refused => Err(ApiError::of_unsent(refused)),
        }
    }

    /// The Version `number` of `name`, for one who may read: `404` for a
    /// number that cannot name one and for one that is not there.
    pub(super) async fn version_of(
        &self,
        id: i64,
        name: &ApplicationName,
        number: Result<VersionNumber, ApiError>,
    ) -> Result<crate::registry::VersionRecord, ApiError> {
        let number = number?;
        self.registry
            .version_for(id, name, number)
            .await?
            .ok_or(ApiError::NoVersion)
    }

    /// `GET /v1/applications/<name>/versions/<number>`: who may read is
    /// decided before anything is said of a Version, so that its `not-found`
    /// tells nobody else how many there are.
    pub(super) async fn readable_version(
        &self,
        user: &User,
        name: &ApplicationName,
        number: Result<VersionNumber, ApiError>,
    ) -> Result<crate::registry::VersionRecord, ApiError> {
        let id = self.check_versions_reader(name, user).await?;
        self.version_of(id, name, number).await
    }

    /// `POST /v1/applications/<name>/go-back` (blackbox/CONTRACT.md,
    /// "Going back, on the platform's API"): by a Contributor only; a
    /// Platform administrator who is not one is refused as anyone else.
    pub(super) async fn go_back(
        &self,
        user: &User,
        name: &ApplicationName,
        body: ApiJson<GoBackIn>,
    ) -> Result<Answer, ApiError> {
        let editor = self.editor(name, user, Contributing::GoBack).await?;
        let back = body
            .read()?
            .into_versions()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: super::forms::GO_BACK_FORM,
            })?;
        let from = back.from();
        match editor.go_back(back).await? {
            WentBack::Denied(why) => Err(ApiError::denied_edit(why, Contributing::GoBack)),
            WentBack::WentBack {
                to,
                migrations_not_undone,
            } => Ok(Answer::json(
                StatusCode::OK,
                &GoneBackView {
                    application: Cow::Borrowed(name),
                    serving_version: to.get(),
                    was: from.get(),
                    migrations_not_undone: migrations_not_undone
                        .iter()
                        .map(|migration| Cow::Borrowed(migration.as_str()))
                        .collect(),
                },
            )),
            WentBack::ServingChanged(serving) => Err(ApiError::ServingChanged { from, serving }),
            WentBack::NoPreviousVersion => Err(ApiError::NoPreviousVersion { from }),
        }
    }

    /// `GET /v1/applications/<name>/logs` (blackbox/CONTRACT.md, "Logs, on
    /// the platform's API"): by a Contributor or a Platform administrator.
    pub(super) async fn logs(
        &self,
        user: &User,
        name: &ApplicationName,
        query: Result<LogsQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user)? {
            return Err(ApiError::NotAContributor(Contributing::ReadLogs));
        }
        let query = query?.into_query();
        let page = self.logs.read(name, &query).await?;
        Ok(Answer::json(StatusCode::OK, &page))
    }

    /// Whether the Application `name` has a ready own database known to
    /// this program.
    pub(super) fn has_own_database(&self, name: &ApplicationName) -> bool {
        self.own.has_own_database(name)
    }

    /// The Application `name` exists: `404` when it does not, also for a
    /// name none can have. Within [`ADMIN_READ_TIME`].
    pub(super) async fn existing(&self, name: &ApplicationName) -> Result<(), ApiError> {
        let found = match tokio::time::timeout(ADMIN_READ_TIME, self.registry.application(name))
            .await
        {
            Ok(found) => found?,
            Err(_) => {
                return Err(DbError::timed_out("reading the Application", ADMIN_READ_TIME).into());
            }
        };
        found.map(|_| ()).ok_or(ApiError::NoApplication)
    }

    /// `POST /v1/applications/<name>/disable` ([`Switch::Disable`]) and `/enable`, by
    /// a Platform administrator (blackbox/CONTRACT.md, "Disabling and
    /// enabling, on the platform's API"). Each read and the write within
    /// [`ADMIN_READ_TIME`].
    pub(super) async fn switched(
        &self,
        administrator: &Administrator,
        name: &ApplicationName,
        switch: Switch,
        body: ApiJsonOrEmpty<NoMembers>,
    ) -> Result<Answer, ApiError> {
        self.existing(name).await?;
        body.read()?;
        match self
            .registry
            .switch(administrator.authority()?, name, switch)
            .await?
        {
            Some(switched) => Ok(Answer::json(
                StatusCode::OK,
                &SwitchedView {
                    application: self.after_change(&switched.application, &administrator.user)?,
                    changed: switched.change == SwitchChange::Made,
                },
            )),
            // Gone meanwhile.
            None => Err(ApiError::NoApplication),
        }
    }

    /// `POST /v1/applications/<name>/history-keys/rotate`: rotates the
    /// Application's own database's Change history identity keys and answers
    /// the new generation (blackbox/CONTRACT.md, "Rotating the Change history
    /// identity keys"). The Application and its own database are looked up
    /// before the body is read; a failed rotation is `503 unavailable` and
    /// logs nothing.
    pub(super) async fn rotate_history_keys(
        &self,
        administrator: &Administrator,
        name: &ApplicationName,
        body: ApiJsonOrEmpty<NoMembers>,
    ) -> Result<Answer, ApiError> {
        self.existing(name).await?;
        if !self.has_own_database(name) {
            return Err(ApiError::NoOwnDatabase);
        }
        body.read()?;
        let generation = match self
            .own
            .rotate_keys(name, administrator.user.id.as_str())
            .await
        {
            Ok(Some(generation)) => generation,
            Ok(None) => return Err(ApiError::NoOwnDatabase),
            Err(_) => return Err(ApiError::Unavailable(Unavailable::HistoryKeys)),
        };
        Ok(Answer::json(
            StatusCode::OK,
            &HistoryKeysRotatedView {
                application: Cow::Borrowed(name),
                generation,
            },
        ))
    }

    /// The Application `name`; `None` also for a name no Application can
    /// have, without asking the database.
    async fn find(&self, name: &ApplicationName) -> Result<Option<ApplicationRecord>, DbError> {
        self.registry.application(name).await
    }

    /// The Application as `asker` is answered it: whom it is shared with
    /// only to a Contributor or a Platform administrator. Whether the asker
    /// is a Contributor is never said on a guess: `503` while it hangs on a
    /// Group of the platform whose members memory does not know.
    fn after_change<'a>(
        &self,
        application: &'a ApplicationRecord,
        asker: &User,
    ) -> Result<ApplicationView<'a>, ApiError> {
        let summary = application.summary(
            asker,
            &self.registry.membership(),
            self.administrator_standing(asker),
        )?;
        Ok(self.view(&summary))
    }

    fn view<'a>(&self, summary: &Summary<'a>) -> ApplicationView<'a> {
        let application = summary.application();
        ApplicationView {
            name: Cow::Borrowed(&application.name),
            description: application.description.as_deref().map(Cow::Borrowed),
            address: Cow::Owned(format!("{}.{}", application.name, self.domain)),
            contributors: application.contributors.iter().map(EntryView::of).collect(),
            shared_with: summary
                .sharing()
                .map(|entries| entries.iter().map(EntryView::of).collect()),
            contributor: summary.contributor(),
            serving_version: application.serving_version,
            latest_version: application.latest_version,
            created_by: Cow::Borrowed(&application.created_by),
            created_at: application.created_at,
            disabled: application.disabled.as_ref().map(DisabledView::of),
        }
    }
}
