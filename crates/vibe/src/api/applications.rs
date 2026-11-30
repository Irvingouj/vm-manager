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
use serde::Serialize;
use serde_json::json;

use super::error::{ApiError, Contributing, Taken};
use super::extract::{Administrator, ApiJson, ApiJsonOrEmpty, NoMembers, Signed, WrongMethod};
use super::forms::{ChangeIn, CreateIn, FormProblem, GoBackIn, VersionIn, list_form};
use super::inputs::{ApiQuery, AppName, Named, VersionNumber};
use super::queries::{LogsQuery, VersionsQuery};
use super::wire::{
    ApplicationView, ChangedView, DisabledView, EntryView, GoneBackView, ListedApplicationView,
    ListedApplicationsView, NamedView, SwitchedView, VersionView, VersionsView,
};
use super::{ADMIN_READ_TIME, Api, ApiHost};
use crate::answer::Answer;
use crate::log;
use crate::platform_db::DbError;
use crate::registry::{
    ApplicationRecord, Change, Changed, Created, Entry, List, Listing, NameProblem, Sent, Standing,
    WentBack, check_name,
};
use crate::user::User;

/// What a change of a list came to, for the API and the Dashboard alike.
pub(crate) enum ListChanged {
    NoSuchApplication,
    NotAContributor,
    /// The change could not be read: what was wrong.
    Malformed(FormProblem),
    /// Asked of the registry: made, or refused by its rules.
    Made(Changed),
}

/// An entry as kept, for the program's log: what it names, who added it
/// and when; nothing of the person's record.
#[derive(Serialize)]
struct KeptView<'a> {
    #[serde(flatten)]
    named: NamedView<'a>,
    added_by: &'a str,
    added_at: &'a str,
}

impl<'a> KeptView<'a> {
    fn of(entry: &'a Entry) -> Self {
        Self {
            named: NamedView::of(&entry.named),
            added_by: &entry.added_by,
            added_at: &entry.added_at,
        }
    }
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
    ApiJson(request): ApiJson<CreateIn>,
) -> Result<Answer, ApiError> {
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
    body: Result<ApiJson<ChangeIn<false>>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .changed_list(
            &signed.user,
            &name,
            List::Contributors,
            body.map(|body| body.0),
        )
        .await
}

/// `POST /v1/applications/<name>/sharing`.
pub(super) async fn sharing<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: Result<ApiJson<ChangeIn<true>>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .changed_list(
            &signed.user,
            &name,
            List::SharedWith,
            body.map(|body| body.0),
        )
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
    body: Result<ApiJson<VersionIn>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .send_version(&signed.user, &name, body.map(|body| body.0))
        .await
}

/// `GET /v1/applications/<name>/versions/<number>`. A number that cannot
/// name a Version is `404` when the asker may read.
pub(super) async fn version<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    number: Result<Named<VersionNumber>, ApiError>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    let version = api
        .readable_version(&signed.user, &name, number.map(|number| number.0.0))
        .await?;
    Ok(Answer::json(StatusCode::OK, &VersionView::of(&version)))
}

/// A method a Version's path does not take. Who may read is decided before
/// anything is said of a Version, so that its `not-found` tells nobody else
/// how many there are: to them `405`. To a reader, `404` for a Version that
/// is not there comes first, as for any path.
pub(super) async fn version_then_405<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    number: Result<Named<VersionNumber>, ApiError>,
    wrong: WrongMethod,
) -> ApiError {
    let api = host.api();
    let Some(standing) = (match api.standing(&name, &signed.user).await {
        Ok(found) => found,
        Err(error) => return error.into(),
    }) else {
        return ApiError::NoApplication;
    };
    if !api.may_read(standing, &signed.user) {
        return wrong.error();
    }
    match api.version_of(&name, number.map(|number| number.0.0)).await {
        Ok(_) => wrong.error(),
        Err(error) => error,
    }
}

/// `POST /v1/applications/<name>/go-back`.
pub(super) async fn go_back<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: Result<ApiJson<GoBackIn>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .go_back(&signed.user, &name, body.map(|body| body.0))
        .await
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
    State(host): State<Arc<H>>,
    administrator: Administrator,
    Named(AppName(name)): Named<AppName>,
    body: Result<ApiJsonOrEmpty<NoMembers>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .switched(&administrator.user, &name, true, body)
        .await
}

/// `POST /v1/applications/<name>/enable`, by a Platform administrator.
pub(super) async fn enable<H: ApiHost>(
    State(host): State<Arc<H>>,
    administrator: Administrator,
    Named(AppName(name)): Named<AppName>,
    body: Result<ApiJsonOrEmpty<NoMembers>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .switched(&administrator.user, &name, false, body)
        .await
}

/// A method `disable` and `enable` do not take: `403` for who is not a
/// Platform administrator, `404` for an Application that is not there, then
/// `405`.
pub(super) async fn switch_then_405<H: ApiHost>(
    State(host): State<Arc<H>>,
    _administrator: Administrator,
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
        let listed = self.registry.listed_for(user, Listing::All).await?;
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
        match check_name(&request.name) {
            Ok(()) => {}
            Err(NameProblem::Invalid) => return Err(ApiError::InvalidName),
            Err(NameProblem::Reserved) => return Err(ApiError::ReservedName),
        }
        let created = self
            .registry
            .create_application(&request.name, request.description.as_deref(), &user.id)
            .await?;
        match created {
            Created::Created(application) => Ok(Answer::json(
                StatusCode::CREATED,
                &self.view(&application, user),
            )),
            Created::NameTaken => Err(ApiError::NameTaken(Taken::Application)),
        }
    }

    /// `GET /v1/applications/<name>`: by whoever can open it, and by a
    /// Platform administrator (blackbox/CONTRACT.md, "Contributors and
    /// sharing: On the platform's API").
    pub(super) async fn application(&self, user: &User, name: &str) -> Result<Answer, ApiError> {
        let Some(application) = self.find(name).await? else {
            return Err(ApiError::NoApplication);
        };
        if !application.can_open(user) && !self.is_administrator(user) {
            return Err(ApiError::NotShared);
        }
        Ok(Answer::json(StatusCode::OK, &self.view(&application, user)))
    }

    /// What `user` may do with `name`; `None` for no such Application,
    /// also for a name no Application can have, without asking the
    /// database.
    pub(super) async fn standing(
        &self,
        name: &str,
        user: &User,
    ) -> Result<Option<Standing>, DbError> {
        if check_name(name).is_err() {
            return Ok(None);
        }
        self.registry.standing(name, user).await
    }

    /// `standing`, or `404`.
    async fn standing_of(&self, name: &str, user: &User) -> Result<Standing, ApiError> {
        self.standing(name, user)
            .await?
            .ok_or(ApiError::NoApplication)
    }

    /// Whether `user` may read the Application's Versions and its logs: a
    /// Contributor, and a Platform administrator. Someone it is only
    /// shared with uses it and does not read how it is made.
    pub(super) fn may_read(&self, standing: Standing, user: &User) -> bool {
        standing.contributor || self.is_administrator(user)
    }

    /// `POST /v1/applications/<name>/contributors` and `.../sharing`
    /// (blackbox/CONTRACT.md, "Contributors and sharing: On the platform's
    /// API"): by a Contributor. Refused, in order: `not-found`,
    /// `method-not-allowed` (the route's), `not-a-contributor`, `malformed`;
    /// then the change's own refusals ([`Api::make_change`], which the
    /// Dashboard's changes go through too).
    pub(super) async fn changed_list<const SHARING: bool>(
        &self,
        user: &User,
        name: &str,
        list: List,
        body: Result<ChangeIn<SHARING>, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !standing.contributor {
            return Err(ApiError::NotAContributor(Contributing::Lists));
        }
        let change = body?
            .into_change(list)
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: list_form(list),
            })?;
        match self.make_change(user, name, change).await? {
            Changed::Changed {
                application,
                added,
                removed,
            } => Ok(Answer::json(
                StatusCode::OK,
                &ChangedView {
                    application: self.view(&application, user),
                    added: added.iter().map(EntryView::of).collect(),
                    removed: removed.iter().map(EntryView::of).collect(),
                },
            )),
            refused => Err(ApiError::of_change(refused, list)),
        }
    }

    /// A change of whom `name` is shared with, asked from the Dashboard
    /// (crate::dashboard): the API's own rules and refusals, in its order
    /// (`not-found`, `not-a-contributor`, `malformed`, then the change's).
    pub(crate) async fn change_sharing(
        &self,
        user: &User,
        name: &str,
        change: Result<Change, FormProblem>,
    ) -> Result<ListChanged, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(ListChanged::NoSuchApplication);
        };
        if !standing.contributor {
            return Ok(ListChanged::NotAContributor);
        }
        match change {
            Ok(change) => Ok(ListChanged::Made(
                self.make_change(user, name, change).await?,
            )),
            Err(problem) => Ok(ListChanged::Malformed(problem)),
        }
    }

    /// A change of a list by a Contributor, of a change that could be read:
    /// made by the registry ([`Registry::change`]), and recorded in the
    /// program's log when it changed something.
    async fn make_change(
        &self,
        user: &User,
        name: &str,
        change: Change,
    ) -> Result<Changed, DbError> {
        let list = change.list;
        let made = self.registry.change(name, user, change).await?;
        if let Changed::Changed { added, removed, .. } = &made
            && (!added.is_empty() || !removed.is_empty())
        {
            let event = match list {
                List::Contributors => "contributors-changed",
                List::SharedWith => "sharing-changed",
            };
            log::record(
                event,
                json!({
                    "application": name,
                    "by": &user.id,
                    "added": added.iter().map(KeptView::of).collect::<Vec<_>>(),
                    "removed": removed.iter().map(KeptView::of).collect::<Vec<_>>(),
                }),
            );
        }
        Ok(made)
    }

    pub(super) async fn versions(
        &self,
        user: &User,
        name: &str,
        query: Result<VersionsQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user) {
            return Err(ApiError::NotAContributor(Contributing::ReadVersions));
        }
        let limit = query?.limit();
        let Some(versions) = self.registry.versions(name, limit).await? else {
            return Err(ApiError::NoApplication);
        };
        let versions = VersionsView {
            versions: versions.iter().map(VersionView::of).collect(),
        };
        Ok(Answer::json(StatusCode::OK, &versions))
    }

    pub(super) async fn send_version(
        &self,
        user: &User,
        name: &str,
        body: Result<VersionIn, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !standing.contributor {
            return Err(ApiError::NotAContributor(Contributing::SendVersion));
        }
        let version = body?.into_new().map_err(|problem| ApiError::Invalid {
            problem,
            form: super::forms::VERSION_FORM,
        })?;
        match self.registry.send_version(name, version, user).await? {
            Sent::Sent(version) => Ok(Answer::json(
                StatusCode::CREATED,
                &VersionView::of(&version),
            )),
            Sent::OwnDatabaseUnavailable { step, cause } => {
                log::record(
                    "own-database-failed",
                    json!({ "application": name, "step": step.words, "code": cause.sqlstate() }),
                );
                Err(ApiError::of_unsent(Sent::OwnDatabaseUnavailable {
                    step,
                    cause,
                }))
            }
            refused => Err(ApiError::of_unsent(refused)),
        }
    }

    /// The Version `number` of `name`, for one who may read: `404` for a
    /// number that cannot name one and for one that is not there.
    pub(super) async fn version_of(
        &self,
        name: &str,
        number: Result<u64, ApiError>,
    ) -> Result<crate::registry::VersionRecord, ApiError> {
        let number = number?;
        self.registry
            .version(name, number)
            .await?
            .ok_or(ApiError::NoVersion)
    }

    /// `GET /v1/applications/<name>/versions/<number>`: who may read is
    /// decided before anything is said of a Version, so that its `not-found`
    /// tells nobody else how many there are.
    pub(super) async fn readable_version(
        &self,
        user: &User,
        name: &str,
        number: Result<u64, ApiError>,
    ) -> Result<crate::registry::VersionRecord, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user) {
            return Err(ApiError::NotAContributor(Contributing::ReadVersions));
        }
        self.version_of(name, number).await
    }

    /// `POST /v1/applications/<name>/go-back` (blackbox/CONTRACT.md,
    /// "Going back, on the platform's API"): by a Contributor only; a
    /// Platform administrator who is not one is refused as anyone else.
    pub(super) async fn go_back(
        &self,
        user: &User,
        name: &str,
        body: Result<GoBackIn, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !standing.contributor {
            return Err(ApiError::NotAContributor(Contributing::GoBack));
        }
        let (from, to) = body?.into_versions().map_err(|problem| ApiError::Invalid {
            problem,
            form: super::forms::GO_BACK_FORM,
        })?;
        match self.registry.go_back(name, from, to).await? {
            WentBack::WentBack {
                migrations_not_undone,
            } => {
                log::record(
                    "went-back",
                    json!({ "application": name, "user": &user.id, "from": from, "to": to }),
                );
                Ok(Answer::json(
                    StatusCode::OK,
                    &GoneBackView {
                        application: Cow::Borrowed(name),
                        serving_version: to,
                        was: from,
                        migrations_not_undone: migrations_not_undone
                            .iter()
                            .map(|migration| Cow::Borrowed(migration.as_str()))
                            .collect(),
                    },
                ))
            }
            WentBack::ServingChanged(serving) => Err(ApiError::ServingChanged { from, serving }),
            WentBack::NoPreviousVersion => Err(ApiError::NoPreviousVersion { from }),
        }
    }

    /// `GET /v1/applications/<name>/logs` (blackbox/CONTRACT.md, "Logs, on
    /// the platform's API"): by a Contributor or a Platform administrator.
    pub(super) async fn logs(
        &self,
        user: &User,
        name: &str,
        query: Result<LogsQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user) {
            return Err(ApiError::NotAContributor(Contributing::ReadLogs));
        }
        let query = query?.into_query();
        let page = self.logs.read(name, &query).await?;
        Ok(Answer::json(StatusCode::OK, &page))
    }

    /// The Application `name` exists: `404` when it does not, also for a
    /// name none can have. Within [`ADMIN_READ_TIME`].
    pub(super) async fn existing(&self, name: &str) -> Result<(), ApiError> {
        if check_name(name).is_err() {
            return Err(ApiError::NoApplication);
        }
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

    /// `POST /v1/applications/<name>/disable` (`disable`) and `/enable`, by
    /// a Platform administrator (blackbox/CONTRACT.md, "Disabling and
    /// enabling, on the platform's API"). Each read and the write within
    /// [`ADMIN_READ_TIME`].
    pub(super) async fn switched(
        &self,
        user: &User,
        name: &str,
        disable: bool,
        body: Result<ApiJsonOrEmpty<NoMembers>, ApiError>,
    ) -> Result<Answer, ApiError> {
        self.existing(name).await?;
        body?;
        match self.switch(user, name, disable).await? {
            Some((application, changed)) => Ok(Answer::json(
                StatusCode::OK,
                &SwitchedView {
                    application: self.view(&application, user),
                    changed,
                },
            )),
            // Gone meanwhile.
            None => Err(ApiError::NoApplication),
        }
    }

    /// Disables (`disable`) or enables the Application `name` by `user`,
    /// a Platform administrator, as `POST /v1/applications/<name>/disable`
    /// and `/enable` do and the Dashboard's forms do: within
    /// [`ADMIN_READ_TIME`]; `None` for no such Application (also, without
    /// asking the database, for a name none could have); else the
    /// Application as it is after and whether this changed it.
    pub(crate) async fn switch(
        &self,
        user: &User,
        name: &str,
        disable: bool,
    ) -> Result<Option<(ApplicationRecord, bool)>, DbError> {
        if check_name(name).is_err() {
            return Ok(None);
        }
        self.registry
            .set_disabled(name, disable, &user.id, ADMIN_READ_TIME)
            .await
    }

    /// The Application `name`; `None` also for a name no Application can
    /// have, without asking the database.
    async fn find(&self, name: &str) -> Result<Option<ApplicationRecord>, DbError> {
        if check_name(name).is_err() {
            return Ok(None);
        }
        self.registry.application(name).await
    }

    /// The Application as `asker` is answered it: whom it is shared with
    /// only to a Contributor or a Platform administrator.
    fn view<'a>(&self, application: &'a ApplicationRecord, asker: &User) -> ApplicationView<'a> {
        let contributor = application.is_contributor(asker);
        let sees_sharing = contributor || self.is_administrator(asker);
        ApplicationView {
            name: Cow::Borrowed(&application.name),
            description: application.description.as_deref().map(Cow::Borrowed),
            address: Cow::Owned(format!("{}.{}", application.name, self.domain)),
            contributors: application.contributors.iter().map(EntryView::of).collect(),
            shared_with: sees_sharing
                .then(|| application.shared_with.iter().map(EntryView::of).collect()),
            contributor,
            serving_version: application.serving_version,
            latest_version: application.latest_version,
            created_by: Cow::Borrowed(&application.created_by),
            created_at: Cow::Borrowed(&application.created_at),
            disabled: application.disabled.as_ref().map(DisabledView::of),
        }
    }
}
