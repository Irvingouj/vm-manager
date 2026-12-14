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

use super::error::{ApiError, Contributing, Taken, Unavailable};
use super::extract::{
    Administrator, ApiJson, ApiJsonOrEmpty, NoMembers, Sends, Signed, WrongMethod,
};
use super::forms::{
    ChangeIn, CreateIn, FormProblem, GoBackIn, NewApplication, OfContributors, OfSharing,
    VersionIn, list_form,
};
use super::inputs::{ApiQuery, AppName, Named, VersionPath};
use super::queries::{LogsQuery, VersionsQuery};
use super::wire::{
    ApplicationView, ChangedView, DisabledView, EntryView, GoneBackView, ListedApplicationView,
    ListedApplicationsView, SwitchedView, VersionView, VersionsView,
};
use super::{ADMIN_READ_TIME, Api, ApiHost};
use crate::administrators::Standing as AdminStanding;
use crate::answer::Answer;
use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::DbError;
use crate::platform_groups::Reach;
use crate::registry::{
    ApplicationName, ApplicationRecord, Change, Changed, Created, Entry, List, Listing, Sent,
    Standing, Switch, SwitchChange, Switched, WentBack,
};
use crate::user::User;
use crate::version_number::{GoBack, VersionNumber};
use crate::who::HolderView;

/// What a change of a list came to, for the API and the Dashboard alike.
pub(crate) enum ListChanged {
    NoSuchApplication,
    NotAContributor,
    /// Whether they are a Contributor names a Group of the platform whose
    /// members memory does not know now.
    GroupsUnknown,
    /// The change could not be read: what was wrong.
    Malformed(FormProblem),
    /// Asked of the registry: made, or refused by its rules.
    Made(Changed),
}

/// An entry as kept, for the program's log: what it names, who added it
/// and when; nothing of the person's record.
///
/// The members are declared in byte order of their names: the record's keys
/// were sorted when it was built from a `serde_json::Value`, and an object
/// inside it is written as its type writes it.
#[derive(Serialize)]
struct KeptView<'a> {
    added_at: Timestamp,
    added_by: &'a str,
    /// Who it names, by the one writer of a holder; a pending address as
    /// `email` with `pending`.
    #[serde(flatten)]
    holder: HolderView<'a>,
}

impl<'a> KeptView<'a> {
    fn of(entry: &'a Entry) -> Self {
        Self {
            added_at: entry.added_at,
            added_by: &entry.added_by,
            holder: HolderView::bare(&entry.named),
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
    number: Result<Named<VersionPath>, ApiError>,
    wrong: WrongMethod,
) -> ApiError {
    let api = host.api();
    let Some(standing) = (match api.standing(&name, &signed.user).await {
        Ok(found) => found,
        Err(error) => return error.into(),
    }) else {
        return ApiError::NoApplication;
    };
    match api.may_read(standing, &signed.user) {
        Ok(true) => {}
        Ok(false) => return wrong.error(),
        Err(error) => return error,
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
        .switched(&administrator.user, &name, Switch::Disable, body)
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
        .switched(&administrator.user, &name, Switch::Enable, body)
        .await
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

/// What a change of a list of an Application says in the program's log.
#[derive(Serialize)]
pub(crate) struct ListChange<'a> {
    application: &'a ApplicationName,
    by: &'a str,
    added: Vec<KeptView<'a>>,
    removed: Vec<KeptView<'a>>,
}

log::record_type! {
    /// A Contributor changed the Application's Contributors.
    ContributorsChanged<'a> = "contributors-changed", Info {
        #[serde(flatten)]
        what: ListChange<'a>
    }
}

log::record_type! {
    /// A Contributor changed whom the Application is shared with.
    SharingChanged<'a> = "sharing-changed", Info {
        #[serde(flatten)]
        what: ListChange<'a>
    }
}

log::record_type! {
    /// The own database could not take a Version.
    OwnDatabaseFailed<'a> = "own-database-failed", Error {
        application: &'a str,
        step: &'a str,
        code: Option<&'a str>,
    }
}

log::record_type! {
    /// An earlier Version serves again.
    VersionWentBack<'a> = "went-back", Info {
        application: &'a str,
        user: &'a str,
        from: u64,
        to: u64,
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
                &self.view(&application, user)?,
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
        // Never refused on a guess: an entry naming a Group of the platform
        // whose members memory does not know leaves it unknown, and so
        // does an administrators' list memory does not know.
        let opens = application.opens_to(user, &self.registry.membership());
        match (opens, self.administrator_standing(user)) {
            (Reach::In, _) | (_, AdminStanding::Administrator) => {}
            (Reach::Unknown, _) => return Err(ApiError::Unavailable(Unavailable::GroupsUnknown)),
            (Reach::Out, AdminStanding::NotKnown) => {
                return Err(ApiError::Unavailable(Unavailable::AdministratorsUnknown));
            }
            (Reach::Out, AdminStanding::NotAnAdministrator) => return Err(ApiError::NotShared),
        }
        Ok(Answer::json(
            StatusCode::OK,
            &self.view(&application, user)?,
        ))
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
        if self.is_administrator(user) {
            return Ok(true);
        }
        Ok(standing.is_contributor()?)
    }

    /// `POST /v1/applications/<name>/contributors` and `.../sharing`
    /// (blackbox/CONTRACT.md, "Contributors and sharing: On the platform's
    /// API"): by a Contributor. Refused, in order: `not-found`,
    /// `method-not-allowed` (the route's), `not-a-contributor`, `malformed`;
    /// then the change's own refusals ([`Api::make_change`], which the
    /// Dashboard's changes go through too).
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
        let standing = self.standing_of(name, user).await?;
        if !standing.is_contributor()? {
            return Err(ApiError::NotAContributor(Contributing::Lists));
        }
        let change = body
            .read()?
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
                    application: self.view(&application, user)?,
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
        name: &ApplicationName,
        change: Result<Change, FormProblem>,
    ) -> Result<ListChanged, DbError> {
        let Some(standing) = self.standing(name, user).await? else {
            return Ok(ListChanged::NoSuchApplication);
        };
        match standing.is_contributor() {
            Ok(true) => {}
            Ok(false) => return Ok(ListChanged::NotAContributor),
            Err(_) => return Ok(ListChanged::GroupsUnknown),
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
        name: &ApplicationName,
        change: Change,
    ) -> Result<Changed, DbError> {
        let list = change.list;
        let made = self.registry.change(name, user, change).await?;
        if let Changed::Changed { added, removed, .. } = &made
            && (!added.is_empty() || !removed.is_empty())
        {
            let what = ListChange {
                application: name,
                by: user.id.as_str(),
                added: added.iter().map(KeptView::of).collect(),
                removed: removed.iter().map(KeptView::of).collect(),
            };
            match list {
                List::Contributors => log::report(&ContributorsChanged { what }),
                List::SharedWith => log::report(&SharingChanged { what }),
            }
        }
        Ok(made)
    }

    pub(super) async fn versions(
        &self,
        user: &User,
        name: &ApplicationName,
        query: Result<VersionsQuery, ApiError>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user)? {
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
        name: &ApplicationName,
        body: ApiJson<VersionIn>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !standing.is_contributor()? {
            return Err(ApiError::NotAContributor(Contributing::SendVersion));
        }
        let version = body
            .read()?
            .into_new()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: super::forms::VERSION_FORM,
            })?;
        match self.registry.send_version(name, version, user).await? {
            Sent::Sent(version) => Ok(Answer::json(
                StatusCode::CREATED,
                &VersionView::of(&version),
            )),
            Sent::OwnDatabaseUnavailable { step, cause } => {
                log::report(&OwnDatabaseFailed {
                    application: name.as_str(),
                    step: step.words,
                    code: cause.sqlstate(),
                });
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
        name: &ApplicationName,
        number: Result<VersionNumber, ApiError>,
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
        name: &ApplicationName,
        number: Result<VersionNumber, ApiError>,
    ) -> Result<crate::registry::VersionRecord, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !self.may_read(standing, user)? {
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
        name: &ApplicationName,
        body: ApiJson<GoBackIn>,
    ) -> Result<Answer, ApiError> {
        let standing = self.standing_of(name, user).await?;
        if !standing.is_contributor()? {
            return Err(ApiError::NotAContributor(Contributing::GoBack));
        }
        let back = body
            .read()?
            .into_versions()
            .map_err(|problem| ApiError::Invalid {
                problem,
                form: super::forms::GO_BACK_FORM,
            })?;
        let GoBack { from, to } = back;
        match self.registry.go_back(name, user, back).await? {
            WentBack::NoSuchApplication => Err(ApiError::NoApplication),
            WentBack::NotAContributor => Err(ApiError::NotAContributor(Contributing::GoBack)),
            WentBack::GroupsUnknown => Err(ApiError::Unavailable(Unavailable::GroupsUnknown)),
            WentBack::WentBack {
                migrations_not_undone,
            } => {
                log::report(&VersionWentBack {
                    application: name.as_str(),
                    user: user.id.as_str(),
                    from: from.get(),
                    to: to.map_or(0, VersionNumber::get),
                });
                Ok(Answer::json(
                    StatusCode::OK,
                    &GoneBackView {
                        application: Cow::Borrowed(name),
                        serving_version: to.map_or(0, VersionNumber::get),
                        was: from.get(),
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
        user: &User,
        name: &ApplicationName,
        switch: Switch,
        body: ApiJsonOrEmpty<NoMembers>,
    ) -> Result<Answer, ApiError> {
        self.existing(name).await?;
        body.read()?;
        match self.switch(user, name, switch).await? {
            Some(switched) => Ok(Answer::json(
                StatusCode::OK,
                &SwitchedView {
                    application: self.view(&switched.application, user)?,
                    changed: switched.change == SwitchChange::Made,
                },
            )),
            // Gone meanwhile.
            None => Err(ApiError::NoApplication),
        }
    }

    /// Disables ([`Switch::Disable`]) or enables the Application `name` by `user`,
    /// a Platform administrator, as `POST /v1/applications/<name>/disable`
    /// and `/enable` do and the Dashboard's forms do: within
    /// [`ADMIN_READ_TIME`]; `None` for no such Application (also, without
    /// asking the database, for a name none could have); else the
    /// Application as it is after and whether this changed it.
    pub(crate) async fn switch(
        &self,
        user: &User,
        name: &ApplicationName,
        switch: Switch,
    ) -> Result<Option<Switched>, DbError> {
        self.registry
            .set_disabled(name, switch, user.id.as_str(), ADMIN_READ_TIME)
            .await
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
    fn view<'a>(
        &self,
        application: &'a ApplicationRecord,
        asker: &User,
    ) -> Result<ApplicationView<'a>, ApiError> {
        let contributor = match application.contributes(asker, &self.registry.membership()) {
            Reach::In => true,
            Reach::Out => false,
            Reach::Unknown => return Err(ApiError::Unavailable(Unavailable::GroupsUnknown)),
        };
        let sees_sharing = contributor || self.is_administrator(asker);
        Ok(ApplicationView {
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
            created_at: application.created_at,
            disabled: application.disabled.as_ref().map(DisabledView::of),
        })
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};
    use crate::registry::Named as Kept;

    fn entry(named: Kept, name: Option<&str>) -> Entry {
        Entry {
            named,
            name: name.map(str::to_owned),
            email: Some("e@x".into()),
            group_name: None,
            added_by: "u1".into(),
            added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
        }
    }

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        let added = [
            entry(Kept::User("u2".into()), Some("Ann")),
            entry(Kept::Group("g".into()), None),
        ];
        let removed = [entry(Kept::Everyone, None)];
        let notes = crate::registry::ApplicationName::from("notes");
        let what = || ListChange {
            application: &notes,
            by: "u1",
            added: added.iter().map(KeptView::of).collect(),
            removed: removed.iter().map(KeptView::of).collect(),
        };
        let body = r#""added":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","user":"u2"},{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","group":"g","source":"directory"}],"application":"notes","by":"u1""#;
        let tail = r#""removed":[{"added_at":"2026-01-01T00:00:00.000000Z","added_by":"u1","everyone":true}],"time_ms":0}"#;
        pin(
            &ContributorsChanged { what: what() },
            Severity::Info,
            &format!(r#"{{{body},"event":"contributors-changed",{tail}"#),
        );
        pin(
            &SharingChanged { what: what() },
            Severity::Info,
            &format!(r#"{{{body},"event":"sharing-changed",{tail}"#),
        );
        pin(
            &OwnDatabaseFailed {
                application: "notes",
                step: "creating",
                code: None,
            },
            Severity::Error,
            r#"{"application":"notes","code":null,"event":"own-database-failed","step":"creating","time_ms":0}"#,
        );
        pin(
            &OwnDatabaseFailed {
                application: "notes",
                step: "creating",
                code: Some("42501"),
            },
            Severity::Error,
            r#"{"application":"notes","code":"42501","event":"own-database-failed","step":"creating","time_ms":0}"#,
        );
        pin(
            &VersionWentBack {
                application: "notes",
                user: "u1",
                from: 3,
                to: 2,
            },
            Severity::Info,
            r#"{"application":"notes","event":"went-back","from":3,"time_ms":0,"to":2,"user":"u1"}"#,
        );
    }
}
